// SPDX-License-Identifier: BSD-2-Clause

//! Stable root scatter over independently owned block shards.

use super::*;
use rayon::prelude::*;

/// Publishes a nonempty bucket's index, parent-relative range and exclusive
/// final band. Ranges do not depend on callback order; empty buckets are absent.
pub(super) type BucketVisit<'callback, 'records, T> =
    &'callback (dyn Fn(usize, Range<usize>, &'records mut [T]) + Sync);

/// Partitions the root into the `2^radix` buckets `classifier` assigns and
/// completes it through the shared source ledger.
pub(crate) fn partition_parallel<'r, T: Send, C: Classify<T> + Clone + Send>(
    records: &'r mut [T],
    radix: usize,
    classifier: C,
    buffers: &mut Buffers<T>,
    shards: usize,
    visit: BucketVisit<'_, 'r, T>,
) -> Vec<usize> {
    assert!((1..=MAX_RADIX_BITS).contains(&radix) && size_of::<T>() != 0 && records.len() >= 2);
    let shards = shards.clamp(1, records.len());
    let local_buckets = 1 << radix;
    let chunk_cap = max_pass_records(size_of::<T>(), local_buckets, shards);
    if records.len() > chunk_cap {
        return partition_parallel_chunks(
            records, radix, chunk_cap, classifier, buffers, shards, visit,
        );
    }
    let size = block_size_capped(
        records.len(),
        size_of::<T>(),
        shards * local_buckets,
        local_buckets,
        finish::parallel_descriptor_bytes(),
    );
    if shards.min((records.len() / size).max(1)) == 1 {
        return partition(records, radix, classifier, buffers, &mut |b, r, c, _| {
            visit(b, r, c)
        });
    }
    partition_sharded::<true, _, _>(
        records,
        radix,
        classifier,
        buffers,
        shards,
        size,
        Some(visit),
    )
}

#[cold]
#[inline(never)]
fn partition_parallel_chunks<'r, T: Send, C: Classify<T> + Clone + Send>(
    records: &'r mut [T],
    radix: usize,
    chunk_cap: usize,
    classifier: C,
    buffers: &mut Buffers<T>,
    shards: usize,
    visit: BucketVisit<'_, 'r, T>,
) -> Vec<usize> {
    let local_buckets = 1 << radix;
    let record_bytes = size_of::<T>();
    let mut tail_classifier = classifier.clone();
    let (ends, bands) = collect_chunk_bands(records, chunk_cap, local_buckets, |chunk| {
        if chunk.len() < 2 {
            let b = tail_classifier.bucket(&chunk[0]) & (local_buckets - 1);
            return (0..local_buckets).map(|i| usize::from(i >= b)).collect();
        }
        let size = block_size_capped(
            chunk.len(),
            record_bytes,
            shards * local_buckets,
            local_buckets,
            finish::parallel_descriptor_bytes(),
        );
        if shards.min((chunk.len() / size).max(1)) == 1 {
            let mut sorter = Partition::new(chunk, local_buckets, size, buffers);
            let _ = sorter.step(classifier.clone());
            finish::complete_serial(&mut sorter, None)
        } else {
            partition_sharded::<true, _, _>(
                chunk,
                radix,
                classifier.clone(),
                buffers,
                shards,
                size,
                None,
            )
        }
    });
    bands
        .into_par_iter()
        .for_each(|(bucket, range, band)| visit(bucket, range, band));
    ends
}

/// Scatters `records` across `shards` of `size`-record blocks from one raw
/// ancestor and completes through the parallel source ledger, running in
/// parallel when `PARALLEL` is true or sequentially for Miri tests.
#[inline]
pub(crate) fn partition_sharded<'r, const PARALLEL: bool, T, C>(
    records: &'r mut [T],
    radix: usize,
    classifier: C,
    buffers: &mut Buffers<T>,
    shards: usize,
    size: usize,
    visit: Option<BucketVisit<'_, 'r, T>>,
) -> Vec<usize>
where
    T: Send,
    C: Classify<T> + Clone + Send,
{
    assert!((1..=MAX_RADIX_BITS).contains(&radix) && size_of::<T>() != 0 && records.len() >= 2);
    let (input, input_len, full_blocks) =
        (records.as_mut_ptr(), records.len(), records.len() / size);
    let shards = shards.clamp(1, input_len).min(full_blocks.max(1));
    // The first shard reuses the caller's buffers, which keep its scratch.
    let mut local_buffers: Vec<_> = (1..shards).map(|_| Buffers::new()).collect();
    let (mut tasks, mut first_block) = (Vec::with_capacity(shards), 0);
    for (index, local) in core::iter::once(buffers)
        .chain(&mut local_buffers)
        .enumerate()
    {
        let blocks = full_blocks / shards + usize::from(index < full_blocks % shards);
        let len = if index + 1 == shards {
            input_len - first_block * size
        } else {
            blocks * size
        };
        // SAFETY: cumulative full-block quotas cover disjoint consecutive
        // ranges of `records`, with only the final shard including the input
        // tail. Deriving every borrow from `input` preserves the raw ancestor.
        let part = unsafe { core::slice::from_raw_parts_mut(input.add(first_block * size), len) };
        tasks.push((
            Partition::new(part, 1 << radix, size, local),
            classifier.clone(),
        ));
        first_block += blocks;
    }
    fn scatter<'a, 'w, T, C: Classify<T>>(
        (mut p, c): (Partition<'a, 'w, T>, C),
    ) -> Partition<'a, 'w, T> {
        // Each guard restores its shard on unwind; Rayon joins before buffers drop.
        let _ = p.step(c);
        p
    }
    let mut partitions: Vec<_> = if PARALLEL {
        tasks.into_par_iter().map(scatter).collect()
    } else {
        tasks.into_iter().map(scatter).collect()
    };
    // SAFETY: these completed guards cover consecutive disjoint block-aligned
    // ranges from the same ancestor. Only the final partition has a tail.
    unsafe { finish::complete::<PARALLEL, _>(input, input_len, &mut partitions, visit) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::key::{ByKey, KeyDigit};
    use crate::engine::unwind::{Drops, Tracked};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn deferred_owned_and_callback_panic_preserve_records() {
        for panic in [false, true] {
            let mut rows: Vec<_> = (0..293u64)
                .map(|i| ((i * 73) % 64, alloc::format!("row {i}")))
                .collect();
            let mut expected = rows.clone();
            let result = unwind::catch(|| {
                let pending = std::sync::Mutex::new(None::<&mut [(u64, String)]>);
                partition_sharded::<{ !cfg!(miri) }, _, _>(
                    &mut rows,
                    2,
                    KeyDigit::new(ByKey(|row: &(u64, alloc::string::String)| row.0), 4),
                    &mut Buffers::new(),
                    3,
                    7,
                    Some(&|_, _, child| {
                        assert!(!panic, "callback panic");
                        let mut pending = pending.lock().unwrap();
                        if let Some(previous) = pending.take() {
                            previous.sort_by_key(|row| row.0);
                        }
                        *pending = Some(child);
                    }),
                );
                if let Some(previous) = pending.into_inner().unwrap() {
                    previous.sort_by_key(|row| row.0);
                }
            });
            assert_eq!(result.is_err(), panic);
            if panic {
                expected.sort();
                rows.sort();
            } else {
                expected.sort_by_key(|row| row.0);
            }
            assert_eq!(rows, expected);
        }
    }

    #[test]
    fn owned_shard_panic_restores() {
        let len = if cfg!(miri) { 19 } else { 97 };
        for fail in (0..len).chain([usize::MAX]) {
            let (drops, mut rows) = Drops::records(len, |id| ((id * 37 + 11) % 16) as u64);
            let result = unwind::catch(|| {
                partition_sharded::<{ !cfg!(miri) }, _, _>(
                    &mut rows,
                    3,
                    KeyDigit::new(
                        ByKey(|row: &Tracked<u64>| {
                            assert_ne!(row.id, fail, "injected key panic");
                            row.value
                        }),
                        0,
                    ),
                    &mut Buffers::new(),
                    4,
                    5,
                    None,
                );
            });
            assert_eq!(result.is_err(), fail != usize::MAX);
            drops.assert_live(&rows);
            drops.assert_dropped(rows);
        }
    }

    #[test]
    fn exclusive_shards_preserve_records() {
        let len = if cfg!(miri) { 23 } else { 113 };
        for inconsistent in [false, true] {
            let mut backing: Vec<_> = (0..len).collect();
            let mut records: Vec<_> = backing.iter_mut().enumerate().collect();
            let calls = AtomicUsize::new(0);
            partition_sharded::<{ !cfg!(miri) }, _, _>(
                &mut records,
                3,
                KeyDigit::new(
                    ByKey(|row: &(usize, &mut usize)| {
                        let call = calls.fetch_add(1, Ordering::Relaxed);
                        (if inconsistent {
                            call ^ row.0
                        } else {
                            row.0 * 37
                        }) as u64
                    }),
                    0,
                ),
                &mut Buffers::new(),
                4,
                5,
                None,
            );
            let mut ids = Vec::new();
            for (id, record) in records {
                assert_eq!(id, *record);
                *record += 1;
                ids.push(id);
            }
            ids.sort_unstable();
            assert_eq!(ids, (0..len).collect::<Vec<_>>());
            assert_eq!(backing, (1..=len).collect::<Vec<_>>());
        }
    }

    #[test]
    fn deferred_exclusive_is_stable() {
        let len = if cfg!(miri) { 53 } else { 293 };
        let mut backing: Vec<_> = (0..len).collect();
        let mut rows: Vec<_> = backing
            .iter_mut()
            .enumerate()
            .map(|(id, r)| (((id * 73) % 64) as u64, id, r))
            .collect();
        let mut expected: Vec<_> = rows.iter().map(|r| (r.0, r.1)).collect();
        expected.sort_by_key(|r| r.0);
        let pending = std::sync::Mutex::new(None::<&mut [(u64, usize, &mut usize)]>);
        let callbacks = AtomicUsize::new(0);
        partition_sharded::<{ !cfg!(miri) }, _, _>(
            &mut rows,
            2,
            KeyDigit::new(ByKey(|r: &(u64, usize, &mut usize)| r.0), 4),
            &mut Buffers::new(),
            3,
            7,
            Some(&|_, _, child| {
                callbacks.fetch_add(1, Ordering::Relaxed);
                let mut pending = pending.lock().unwrap();
                if let Some(previous) = pending.take() {
                    previous.sort_by_key(|r| r.0);
                }
                *pending = Some(child);
            }),
        );
        if let Some(previous) = pending.into_inner().unwrap() {
            previous.sort_by_key(|r| r.0);
        }
        assert!(callbacks.load(Ordering::Relaxed) >= 2);
        assert_eq!(
            rows.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(),
            expected
        );
        for (_, id, r) in rows {
            assert_eq!(*r, id);
            *r += 1;
        }
        assert_eq!(backing, (1..=len).collect::<Vec<_>>());
    }

    #[test]
    fn callback_panic_restores_exclusive() {
        for consume_saved in [false, true] {
            let len = if cfg!(miri) { 53 } else { 293 };
            let mut backing: Vec<_> = (0..len).collect();
            let mut rows: Vec<_> = backing
                .iter_mut()
                .enumerate()
                .map(|(id, r)| (((id * 73) % 64) as u64, id, r))
                .collect();
            let callbacks = AtomicUsize::new(0);
            let consumed = AtomicUsize::new(0);
            let result = catch_unwind(AssertUnwindSafe(|| {
                let pending = std::sync::Mutex::new(None::<&mut [(u64, usize, &mut usize)]>);
                partition_sharded::<{ !cfg!(miri) }, _, _>(
                    &mut rows,
                    2,
                    KeyDigit::new(ByKey(|r: &(u64, usize, &mut usize)| r.0), 4),
                    &mut Buffers::new(),
                    3,
                    7,
                    Some(&|_, _, child| {
                        let mut pending = pending
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let position = callbacks.fetch_add(1, Ordering::Relaxed);
                        if position == 1 {
                            if consume_saved && let Some(previous) = pending.take() {
                                previous.sort_by_key(|r| r.0);
                                consumed.fetch_add(previous.len(), Ordering::Relaxed);
                            }
                            assert_eq!(pending.is_none(), consume_saved);
                            drop(pending);
                            panic!("second callback with saved or consumed exclusive bucket");
                        }
                        if position == 0 {
                            *pending = Some(child);
                        }
                    }),
                );
            }));
            assert!(result.is_err());
            assert!(callbacks.load(Ordering::Relaxed) >= 2);
            assert_eq!(consumed.load(Ordering::Relaxed) > 0, consume_saved);
            let mut ids = Vec::new();
            for (_, id, r) in rows {
                assert_eq!(*r, id);
                *r += 1;
                ids.push(id);
            }
            ids.sort_unstable();
            assert_eq!(ids, (0..len).collect::<Vec<_>>());
            assert_eq!(backing, (1..=len).collect::<Vec<_>>());
        }
    }
}
