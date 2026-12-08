// SPDX-License-Identifier: BSD-2-Clause

use super::*;
use crate::engine::key::{ByKey, Extract, Unsigned};
fn lock_any<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn key_digit<T, E: Extract<T> + Clone + Send>(
    mut e: E,
    sh: usize,
) -> impl FnMut(&T) -> usize + Clone + Send {
    let s = E::Value::from_usize(sh);
    move |r| (e.key(r) >> s).to_usize()
}
use crate::engine::unwind::{Drops, Tracked};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

#[test]
fn transfers_recycle_only_sources_outside_the_final_range() {
    for (physical, start, len, expected_owner) in [(2usize, 0, 4, FREE), (1, 1, 3, FINAL)] {
        let mut input = [10u32, 11, 12, 13, 20, 21, 22, 23];
        let mut scratch = [0u32; 4];
        let input_ptr = input.as_mut_ptr();
        let expected = input[(physical - 1) * 4..(physical - 1) * 4 + len].to_vec();
        let mut owners = Vec::from([FREE, FREE, FREE].map(AtomicU32::new));
        *owners[physical].get_mut() = 0;
        let storage = Storage::<_, true> {
            scratch_bases: vec![scratch.as_mut_ptr()],
            local_scratch_shift: 0,
            input: input_ptr,
            scratch_blocks: 1,
            block_size: 4,
            owners,
            sources: vec![Source {
                location: AtomicU32::new(physical as u32),
                len: len as u32,
            }],
            free: vec![Mutex::new(Vec::new()), Mutex::new(vec![0])],
        };
        let mut free = Vec::new();
        assert_eq!(storage.transfer(0, start, &mut free, 0), len);
        assert_eq!(&input[start..start + len], expected);
        assert_eq!(
            storage.owners[physical].load(Ordering::Relaxed),
            expected_owner
        );
        assert_eq!(free.contains(&(physical as u32)), expected_owner == FREE);
    }
}

fn finish_records<T: Send, E: Extract<T> + Clone + Send>(
    records: &mut [T],
    key: E,
    block_size: usize,
    shards: usize,
    finish: &(dyn Fn(&mut [T]) + Sync),
) {
    partition_sharded::<{ !cfg!(miri) }, _>(
        records,
        3,
        key_digit(key, 5),
        &mut Buffers::new(),
        shards,
        block_size,
        Some(&|_, _, band| finish(band)),
    );
}

#[test]
fn sparse_buckets_keep_directory_ends() {
    for shards in [1, 2, 5] {
        let mut records: Vec<_> = (0..97u32)
            .map(|id| (32 + (id % 2) * 128 + id % 16, id.to_string()))
            .collect();
        let mut expected = records.clone();
        expected.sort_by_key(|record| record.0);
        let mut ends = Vec::new();
        let mut end = 0;
        for bucket in 0..8 {
            end += records
                .iter()
                .filter(|record| record.0 >> 5 == bucket)
                .count();
            ends.push(end);
        }
        let seen = Mutex::new([false; 8]);
        let actual_ends = partition_sharded::<{ !cfg!(miri) }, _>(
            &mut records,
            3,
            key_digit(ByKey(|record: &(u32, String)| record.0), 5),
            &mut Buffers::new(),
            shards,
            5,
            Some(&|bucket, range, band| {
                let start = if bucket == 0 { 0 } else { ends[bucket - 1] };
                assert_eq!(range, start..ends[bucket]);
                assert_eq!(range.len(), band.len());
                assert!(!band.is_empty());
                assert!(!core::mem::replace(&mut lock_any(&seen)[bucket], true));
                band.sort_by_key(|record| record.0);
                assert_eq!(band, &expected[range]);
            }),
        );
        assert_eq!(actual_ends, ends);
        assert_eq!(
            *lock_any(&seen),
            [false, true, false, false, false, true, false, false]
        );
        assert_eq!(records, expected);
    }
}

#[test]
fn callback_panic_keeps_owners() {
    for fail in [None, Some(0), Some(31), Some(96)] {
        let len = 97;
        let (drops, mut records) = Drops::records(len, |id| ((id * 7919 + 73) % 256) as u32);
        let mut expected: Vec<_> = records
            .iter()
            .map(|record| (record.value, record.id))
            .collect();
        expected.sort_by_key(|record| record.0);
        let result = unwind::catch(|| {
            finish_records(
                &mut records,
                ByKey(|record: &Tracked<u32>| record.value),
                5,
                3,
                &|records| {
                    records.sort_by_key(|record| {
                        assert_ne!(Some(record.id), fail, "injected finishing panic");
                        record.value
                    })
                },
            )
        });
        assert_eq!(result.is_err(), fail.is_some());
        if fail.is_none() {
            assert_eq!(
                records
                    .iter()
                    .map(|record| (record.value, record.id))
                    .collect::<Vec<_>>(),
                expected
            );
        }
        drops.assert_live(&records);
        drops.assert_dropped(records);
    }
}

#[test]
fn changing_keys_keep_borrows() {
    let mut values: Vec<_> = (0..97).collect();
    let mut records: Vec<_> = values.iter_mut().enumerate().collect();
    let calls = AtomicUsize::new(0);
    finish_records(
        &mut records,
        ByKey(|record: &(usize, &mut usize)| ((record.0 * 7919 + 73) % 256) as u32),
        5,
        3,
        &|records| {
            crate::sort_by_key(records, |record| {
                (calls.fetch_add(1, Ordering::Relaxed) ^ record.0) as u32
            });
        },
    );
    let mut ids = Vec::new();
    for (id, value) in records {
        assert_eq!(id, *value);
        *value += 1;
        ids.push(id);
    }
    ids.sort_unstable();
    assert_eq!(ids, (0..97).collect::<Vec<_>>());
    assert_eq!(values, (1..=97).collect::<Vec<_>>());
}

#[test]
fn concurrent_borrows_keep_records() {
    let mut first = core::cell::Cell::new(10usize);
    let mut second = core::cell::Cell::new(20usize);
    let mut records = vec![(1u32, &mut first), (0u32, &mut second)];
    let input = records.as_mut_ptr();
    type BorrowedRecord<'a> = (u32, &'a mut core::cell::Cell<usize>);
    let mut scratch: Vec<MaybeUninit<BorrowedRecord<'_>>> = Vec::with_capacity(2);
    scratch.resize_with(2, MaybeUninit::uninit);
    let scratch_pointer = scratch.as_mut_ptr().cast::<BorrowedRecord<'_>>();
    let storage = Storage::<_, true> {
        scratch_bases: vec![scratch_pointer.cast()],
        local_scratch_shift: 1,
        input,
        scratch_blocks: 2,
        block_size: 1,
        owners: [FREE, FREE, 0, 1].into_iter().map(AtomicU32::new).collect(),
        sources: [2u32, 3]
            .into_iter()
            .map(|physical| Source {
                location: AtomicU32::new(physical),
                len: 1,
            })
            .collect(),
        free: vec![
            Mutex::new(Vec::with_capacity(2)),
            Mutex::new(Vec::with_capacity(2)),
            Mutex::new(vec![0, 1]),
        ],
    };
    let mut buckets = [0, 1].map(|bucket| Bucket {
        pending_sources: bucket..bucket + 1,
        band: 1 - bucket..2 - bucket,
        cache: bucket,
    });
    std::thread::scope(|scope| {
        for bucket in &mut buckets {
            let storage = &storage;
            scope.spawn(move || {
                bucket.finish(
                    storage,
                    None,
                    Some(
                        |bucket, range: Range<usize>, band: &mut [BorrowedRecord<'_>]| {
                            assert_eq!(range, 1 - bucket..2 - bucket);
                            assert_eq!(band.len(), range.len());
                        },
                    ),
                );
            });
        }
    });
    drop(storage);
    drop(scratch);
    assert_eq!(
        records.iter().map(|record| record.0).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(records[0].1.get(), 20);
    assert_eq!(records[1].1.get(), 10);
    for (_, value) in records {
        value.set(value.get() + 1);
    }
    assert_eq!((first.get(), second.get()), (11, 21));
}

#[test]
fn suspended_caches_keep_progress() {
    const SHARDS: usize = 8;
    const BUCKETS: usize = 16;
    const BLOCK: usize = 2;
    const SHARD_LEN: usize = 256;
    const BUCKET_LEN: usize = 128;
    let mut records = Vec::new();
    for shard in 0..SHARDS {
        let (first, second) = if shard < 4 {
            (8 + 2 * shard, 1 + 2 * shard)
        } else {
            (9 + 2 * (shard - 4), 2 * (shard - 4))
        };
        for bucket in [first, second] {
            for _ in 0..121 {
                records.push((bucket as u32, records.len()));
            }
        }
        for bucket in 0..BUCKETS {
            if bucket != first && bucket != second {
                records.push((bucket as u32, records.len()));
            }
        }
    }
    let mut expected = records.clone();
    expected.sort_by_key(|record| record.0);
    let input = records.as_mut_ptr();
    let mut buffers: Vec<_> = (0..SHARDS).map(|_| Buffers::new()).collect();
    let mut shards = Vec::new();
    for (shard, buffers) in buffers.iter_mut().enumerate() {
        // SAFETY: these disjoint shard borrows share one retained ancestor.
        let records =
            unsafe { core::slice::from_raw_parts_mut(input.add(shard * SHARD_LEN), SHARD_LEN) };
        let mut sorter = Partition::new(records, BUCKETS, BLOCK, buffers);
        sorter.step(|record: &(u32, usize)| record.0 as usize);
        shards.push(sorter);
    }
    // SAFETY: these partitions cover the records in order from their ancestor.
    let mut completion =
        unsafe { build_completion::<true, _>(input, SHARDS * SHARD_LEN, &mut shards) };
    let storage = &completion.storage;
    let buckets = &mut completion.buckets;
    assert!(
        buckets
            .iter()
            .all(|bucket| bucket.pending_sources.len() == 68 && bucket.band.len() == BUCKET_LEN)
    );
    assert_eq!(lock_vec(&storage.free[BUCKETS]).len(), 192);
    for helper in [0, 2, 4, 6] {
        buckets[helper].finish(storage, None, None::<fn(usize, Range<usize>, &mut [_])>);
    }
    for cache in 1..storage.free.len() {
        let mut free = lock_any(&storage.free[cache]);
        lock_any(&storage.free[0]).append(&mut free);
    }
    let held = lock_any(&storage.free[0]).len();
    let result = unwind::catch(|| {
        for victim in [8, 10, 12, 14] {
            buckets[victim].finish(storage, None, None::<fn(usize, Range<usize>, &mut [_])>);
        }
    });
    assert!(
        lock_any(&storage.free[0]).len() < held,
        "victims must steal a helper block"
    );
    for bucket in buckets {
        bucket.finish(storage, None, None::<fn(usize, Range<usize>, &mut [_])>);
    }
    drop(completion);
    drop(shards);
    assert_eq!(records, expected);
    assert!(
        result.is_ok(),
        "free blocks retained by suspended helpers must remain available"
    );
}

#[test]
fn streamed_borrows_reenter_and_recover() {
    use core::cell::Cell;
    for (shards, block_size) in [(2, 1), (2, 3), (2, 8), (3, 1), (3, 3), (3, 8)] {
        for fail in [None, Some(0usize), Some(31)] {
            let len = if cfg!(miri) { 37 } else { 97 };
            let mut backing: Vec<_> = (0..len).map(Cell::new).collect();
            let mut records: Vec<_> = backing
                .iter_mut()
                .enumerate()
                .map(|(id, value)| (((id * 7919 + 73) % 256) as u32, id, value))
                .collect();
            let result = unwind::catch(|| {
                partition_sharded::<{ !cfg!(miri) }, _>(
                    &mut records,
                    3,
                    key_digit(ByKey(|record: &(u32, usize, &mut Cell<usize>)| record.0), 5),
                    &mut Buffers::new(),
                    shards,
                    block_size,
                    Some(&|_, _, band| {
                        if !cfg!(miri) {
                            let (a, b) = rayon::join(|| 13 * 7, || 13 * 7);
                            assert_eq!(a, b);
                        }
                        crate::sort_by_key(band, |record| {
                            assert_ne!(Some(record.1), fail, "streamed callback panic");
                            record.0
                        });
                    }),
                )
            });
            assert_eq!(result.is_err(), fail.is_some());
            if fail.is_none() {
                assert!(
                    records
                        .windows(2)
                        .all(|pair| (pair[0].0, pair[0].1) <= (pair[1].0, pair[1].1))
                );
            }
            let mut ids = Vec::new();
            for (_, id, value) in records {
                assert_eq!(id, value.get());
                value.set(id + 1);
                ids.push(id);
            }
            ids.sort_unstable();
            assert_eq!(ids, (0..len).collect::<Vec<_>>());
            assert_eq!(
                backing.iter().map(Cell::get).collect::<Vec<_>>(),
                (1..=len).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn scheduler_panic_restores_owners() {
    use rayon::prelude::*;
    let len = if cfg!(miri) { 23 } else { 113 };
    for parallel in [false, !cfg!(miri)] {
        let (drops, mut records) = Drops::records(len, |_| ());
        let result = unwind::catch(|| {
            let mut buffers = Buffers::new();
            let input = records.as_mut_ptr();
            // SAFETY: the shard borrows all records from their ancestor.
            let records = unsafe { core::slice::from_raw_parts_mut(input, len) };
            let mut sorter = Partition::new(records, 4, 3, &mut buffers);
            sorter.step(|record: &Tracked| record.id * 37 % 4);
            let mut shards = [sorter];
            // SAFETY: one shard covers all records from their ancestor.
            let mut completion = unsafe { build_completion::<true, _>(input, len, &mut shards) };
            let completed = AtomicUsize::new(0);
            let run = |bucket: &mut Bucket| {
                bucket.finish(
                    &completion.storage,
                    None,
                    None::<fn(usize, Range<usize>, &mut [Tracked])>,
                );
                assert_ne!(
                    completed.fetch_add(1, Ordering::Relaxed),
                    0,
                    "injected scheduler panic between bucket tasks"
                );
            };
            if parallel {
                completion.buckets.par_iter_mut().for_each(run);
            } else {
                completion.buckets.iter_mut().for_each(run);
            }
        });
        assert!(result.is_err());
        drops.assert_live(&records);
        drops.assert_dropped(records);
    }
}
