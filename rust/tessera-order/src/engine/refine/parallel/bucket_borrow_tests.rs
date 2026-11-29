// SPDX-License-Identifier: BSD-2-Clause

//! Exercise scoped bucket handoff through the real partition callback.

use super::*;
use crate::engine::key::ByKey;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn sort_group<T: Send, E: Extract<T> + Clone + Send>(records: &mut [T], extractor: E) {
    let mut scratch = Workspace::new();
    let mut child_scratch = Workspace::new();
    let mut visit = |_: usize,
                     _: core::ops::Range<usize>,
                     bucket: &mut [T],
                     digit: &mut KeyDigit<E, E::Value>| {
        let required = Requirement::All;
        Sorter::<T, E> {
            scratch: &mut child_scratch,
            extractor: &mut digit.extractor,
            tile_len: tile_capacity::<T>(TILE_BYTES),
        }
        .sort_child(bucket, 3, required);
    };
    let digit = KeyDigit::new(extractor, 2);
    block::partition(records, 1, digit, &mut scratch.block, &mut visit);
}

#[test]
#[cfg(not(miri))]
fn streamed_child_can_reenter_and_panic() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    // Cross the production shard-byte quota even though sort_root bypasses
    // the public entry point cutoff. A one-shard partition would fall back to
    // serial compaction and never exercise the streamed callback.
    let record_bytes = core::mem::size_of::<(u64, usize, &mut Cell<usize>)>();
    let len = (2 * MIN_TASK_BYTES).div_ceil(record_bytes) + 37;
    assert!(len * record_bytes / MIN_TASK_BYTES >= 2);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    for fail in [false, true] {
        let mut backing: Vec<_> = (0..len).map(Cell::new).collect();
        let mut records: Vec<_> = backing
            .iter_mut()
            .enumerate()
            .map(|(id, value)| ((id as u64).wrapping_mul(0x9e3779b97f4a7c15), id, value))
            .collect();
        let calls = AtomicUsize::new(0);
        let entered = std::sync::atomic::AtomicBool::new(false);
        let result = catch_unwind(AssertUnwindSafe(|| {
            pool.install(|| {
                let mut extractor = ByKey(|row: &(u64, usize, &mut Cell<usize>)| {
                    // sort_root skips preparation. For this input the bounded
                    // sample, early rejected two-run probe and root scatter
                    // together make fewer than 2 * len calls. Later calls are
                    // from a completed bucket's finisher, not root movement.
                    if calls.fetch_add(1, Ordering::Relaxed) > 2 * len
                        && !entered.swap(true, Ordering::Relaxed)
                    {
                        let (left, right) = rayon::join(|| 91, || 91);
                        assert_eq!(left, right);
                        assert!(!fail, "panic in streamed child after reentry");
                    }
                    row.0
                });
                // Finish a digit root through the direct final-band callback.
                Sorter {
                    scratch: &mut Workspace::new(),
                    extractor: &mut extractor,
                    tile_len: 8,
                }
                .sort_root(&mut records, u128::from(u64::MAX), Requirement::All);
            });
        }));
        assert!(entered.load(Ordering::Relaxed));
        assert_eq!(result.is_err(), fail);
        if !fail {
            assert!(records.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        }
        let mut ids = Vec::new();
        for (_, id, value) in records {
            assert_eq!(value.get(), id);
            value.set(id + 1);
            ids.push(id);
        }
        ids.sort_unstable();
        assert_eq!(ids, (0..len).collect::<Vec<_>>());
        assert!(
            backing
                .iter()
                .enumerate()
                .all(|(id, value)| value.get() == id + 1)
        );
    }
}

#[test]
#[cfg(not(miri))]
fn equality_roots_match_serial_policy() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    for equal in [0, 7, 1u128 << 64, u128::MAX] {
        let mut records: Vec<_> = (0..129)
            .map(|id| {
                let key = if id % 4 == 0 {
                    (id as u128).wrapping_mul(u128::MAX / 127)
                } else {
                    equal
                };
                (Cell::new(key), Box::new(id))
            })
            .collect();
        let mut serial = records.clone();
        let mut expected = records.clone();
        expected.sort_by_key(|row| row.0.get());
        let required = Requirement::All;
        let mut extractor = ByKey(|row: &(Cell<u128>, Box<usize>)| row.0.get());
        assert!(
            matches!(plan_node(&records, u128::MAX, 1, &mut extractor), NodePlan::Equal(pivot) if pivot == equal)
        );
        Sorter::<_, _> {
            scratch: &mut Workspace::new(),
            extractor: &mut extractor,
            tile_len: 1,
        }
        .execute_node(&mut serial, u128::MAX, NodePlan::Equal(equal), required);
        pool.install(|| {
            Sorter {
                scratch: &mut Workspace::new(),
                extractor: &mut extractor,
                tile_len: 1,
            }
            .sort_root(&mut records, u128::MAX, required)
        });
        assert_eq!(records, serial);
        assert_eq!(records, expected);
    }
}

#[test]
fn bucket_slices_keep_provenance() {
    for mut records in [[3_u64, 2, 1, 0, 7, 6, 5, 4], [0, 1, 2, 3, 4, 5, 6, 7]] {
        sort_group(&mut records, Direct);
        assert_eq!(records, [0, 1, 2, 3, 4, 5, 6, 7]);
    }
}

#[test]
fn descending_children_keep_equal_key_order() {
    // Each bucket starts with an equal pair before descending. Both completion
    // routes must undo equal-run reversal, not just reverse the whole child.
    let input = [
        (3u64, 0),
        (3, 1),
        (2, 2),
        (0, 3),
        (7, 4),
        (7, 5),
        (6, 6),
        (4, 7),
    ];
    let mut expected = input;
    expected.sort_by_key(|row| row.0);
    let mut records = input;
    sort_group(&mut records, ByKey(&|row: &(u64, usize)| row.0));
    assert_eq!(records, expected);
    for band in input.chunks(4) {
        let mut records = band.to_vec();
        let mut expected = records.clone();
        expected.sort_by_key(|row| row.0);
        let required = Requirement::All;
        Sorter::<_, _> {
            scratch: &mut Workspace::new(),
            extractor: &mut ByKey(|row: &(u64, usize)| row.0),
            tile_len: tile::finishing_capacity::<(u64, usize)>(records.len(), 3, 1),
        }
        .sort_child(&mut records, 3, required);
        assert_eq!(records, expected);
    }
}

#[test]
#[cfg(not(miri))]
fn partial_root_bands_keep_exclusive_records_and_recover() {
    use super::super::refinement_tests::assert_members;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let len = 257;
    for index in [3, len - 7] {
        for fail in [false, true] {
            let mut backing: Vec<_> = (0..len).map(Cell::new).collect();
            let mut records: Vec<_> = backing
                .iter_mut()
                .enumerate()
                .map(|(id, value)| {
                    let low = (id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 1;
                    (
                        low | if id % 3 == 0 { 0 } else { 1 << 63 },
                        id,
                        value,
                        Cell::new(false),
                    )
                })
                .collect();
            let mut expected: Vec<_> = (0..len).collect();
            expected.sort_by_key(|&id| records[id].0);
            let entered = std::sync::atomic::AtomicBool::new(false);
            let key = |record: &(u64, usize, &mut Cell<usize>, Cell<bool>)| {
                if record.3.replace(true) {
                    assert!(
                        (index == 3) == (record.0 >> 63 == 0),
                        "skipped root band was analyzed"
                    );
                    entered.store(true, Ordering::Relaxed);
                    assert!(!fail, "panic in partial root child");
                }
                record.0
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                pool.install(|| {
                    let mut extractor = ByKey(&key);
                    Sorter {
                        scratch: &mut Workspace::new(),
                        extractor: &mut extractor,
                        tile_len: 4,
                    }
                    .partition_root(
                        &mut records,
                        KeyDigit::new(ByKey(&key), 63),
                        Split {
                            radix: 1,
                            candidate: u64::MAX as u128 >> 1,
                            finished: None,
                        },
                        3,
                        Requirement::Nth(index),
                    );
                });
            }));
            assert!(entered.load(Ordering::Relaxed));
            assert_eq!(result.is_err(), fail);
            let mut ids: Vec<_> = records.iter().map(|record| record.1).collect();
            if !fail {
                assert_members(&ids, &expected, index);
            }
            ids.sort_unstable();
            assert_eq!(ids, (0..len).collect::<Vec<_>>());
            for (_, id, value, _) in records {
                assert_eq!(value.get(), id);
                value.set(id + 1);
            }
            assert!(
                backing
                    .iter()
                    .enumerate()
                    .all(|(id, value)| value.get() == id + 1)
            );
        }
    }
}

#[test]
fn owned_records_remain_stable() {
    struct Row {
        key: Cell<u64>,
        id: String,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for Row {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let mut records: Vec<_> = [3_u64, 2, 3, 0, 7, 6, 7, 4]
        .into_iter()
        .enumerate()
        .map(|(id, key)| Row {
            key: Cell::new(key),
            id: id.to_string(),
            drops: drops.clone(),
        })
        .collect();
    sort_group(&mut records, ByKey(&|row: &Row| row.key.get()));
    assert_eq!(
        records
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["3", "1", "0", "2", "7", "5", "4", "6"]
    );
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(records);
    assert_eq!(drops.load(Ordering::Relaxed), 8);
}

#[test]
fn exclusive_borrows_stay_disjoint() {
    let mut storage = [3_u64, 2, 1, 0, 7, 6, 5, 4].map(Cell::new);
    let mut records: Vec<_> = storage.iter_mut().collect();
    sort_group(&mut records, ByKey(&|row: &&mut Cell<u64>| row.get()));
    assert_eq!(
        records.iter().map(|row| row.get()).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5, 6, 7]
    );
    for (index, record) in records.into_iter().enumerate() {
        record.set(index as u64 + 10);
    }
    assert_eq!(
        storage.map(Cell::into_inner),
        [13, 12, 11, 10, 17, 16, 15, 14]
    );
}

#[test]
#[cfg(not(miri))]
fn parallel_preparation_preserves_order_ties_and_send_only() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    // Large enough to span multiple `MIN_TASK_BYTES` leaves in `confirm_order`
    // and multiple waves in `scan_varying_waves`, with non-`Sync` `Cell` records.
    let len = (2 * MIN_TASK_BYTES) / core::mem::size_of::<(Cell<u64>, usize)>() + 17;
    let tile_len = tile_capacity::<(Cell<u64>, usize)>(TILE_BYTES);
    pool.install(|| {
        let mut ext = ByKey(|r: &(Cell<u64>, usize)| r.0.get());
        let mk = |f: &dyn Fn(usize) -> u64| -> Vec<_> {
            (0..len).map(|i| (Cell::new(f(i)), i)).collect()
        };

        let mut asc = mk(&|i| i as u64);
        assert!(matches!(
            confirm_order_parallel(&mut asc, &mut ext),
            Order::Ascending
        ));

        let mut strict_desc = mk(&|i| (len - i) as u64);
        assert!(matches!(
            confirm_order_parallel(&mut strict_desc, &mut ext),
            Order::Descending { strict: true }
        ));
        assert_eq!(
            prepare_parallel::<true, _, _>(
                &mut strict_desc,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
            ),
            None
        );
        assert!(
            strict_desc
                .iter()
                .enumerate()
                .all(|(i, r)| r.1 == len - 1 - i)
        );

        let mut tied_desc = mk(&|i| ((len - i) / 2) as u64);
        assert!(matches!(
            confirm_order_parallel(&mut tied_desc, &mut ext),
            Order::Descending { strict: false }
        ));

        // T1: descending input whose ONLY equal-key tie lies across the midpoint
        // leaf boundary must classify as non-strict and preserve tie payload order.
        let mid = len / 2;
        let mut seam_tie = mk(&|i| {
            let rank = if i == mid { mid - 1 } else { i };
            (len - rank) as u64
        });
        assert!(matches!(
            confirm_order_parallel(&mut seam_tie, &mut ext),
            Order::Descending { strict: false }
        ));
        assert_eq!(
            prepare_parallel::<true, _, _>(
                &mut seam_tie,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
            ),
            None
        );
        assert!(seam_tie.windows(2).all(|w| {
            w[0].0.get() < w[1].0.get() || (w[0].0.get() == w[1].0.get() && w[0].1 < w[1].1)
        }));

        let mut constant = mk(&|_| 42);
        assert!(matches!(
            confirm_order_parallel(&mut constant, &mut ext),
            Order::Ascending
        ));
        assert_eq!(
            scan_varying_waves(&mut constant, u128::from(u64::MAX), ext.clone(), |e, r| {
                e.key(r)
            })
            .0,
            0
        );

        // T1: flat-sampled ascending and descending inputs whose sole key step
        // lies between sampled pairs must finish inside `prepare_parallel`
        // (returning `None` before allocating partition scratch).
        let mut flat_asc = mk(&|i| u64::from(i >= 50));
        assert!(sample_order_pairs(&flat_asc, &mut ext) == Some(Order::Flat));
        assert_eq!(
            prepare_parallel::<true, _, _>(
                &mut flat_asc,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
            ),
            None
        );
        assert!(flat_asc.iter().enumerate().all(|(i, r)| r.1 == i));

        let mut flat_desc = mk(&|i| u64::from(i < 50));
        assert!(sample_order_pairs(&flat_desc, &mut ext) == Some(Order::Flat));
        assert_eq!(
            prepare_parallel::<true, _, _>(
                &mut flat_desc,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
            ),
            None
        );
        assert!(flat_desc.windows(2).all(|w| {
            w[0].0.get() < w[1].0.get() || (w[0].0.get() == w[1].0.get() && w[0].1 < w[1].1)
        }));

        // Prefix inversion caught before parallel bisection, plus midpoint seam inversion.
        let mut prefix_inv = mk(&|i| i as u64);
        prefix_inv.swap(0, 1);
        assert!(matches!(
            confirm_order_parallel(&mut prefix_inv, &mut ext),
            Order::Unsorted
        ));

        let mut seam_inv = mk(&|i| i as u64);
        seam_inv[mid].0.set(0);
        assert!(matches!(
            confirm_order_parallel(&mut seam_inv, &mut ext),
            Order::Unsorted
        ));

        // Late witness past the initial probe and first wave.
        let mut late = mk(&|_| 0x100);
        late[len - 1].0.set(0x105);
        let (varying, scanned) = scan_varying_waves(&mut late, 0xff, ext.clone(), |e, r| e.key(r));
        assert_eq!(varying, 0x5);
        assert_eq!(scanned, len);

        // Early exit stops before scanning the full slice without pinning probe length.
        let mut early = mk(&|_| 0);
        early[1].0.set(0xff);
        let (varying, scanned) = scan_varying_waves(&mut early, 0xff, ext.clone(), |e, r| e.key(r));
        assert_eq!(varying, 0xff);
        assert!(scanned >= 2 && scanned < len);
    });
}

#[test]
fn deferred_handoff_reuses_buffers_and_recovers() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    // Small Miri-compatible fixture covering the deferred-child ownership handoff:
    // skip an oversized bucket during a two-shard partition, then reborrow the
    // restored slice and reuse shard zero's `Buffers` in a second partition,
    // including unwind recovery on `&mut Cell` records.
    let len = 36usize;
    for fail in [false, true] {
        let mut backing: Vec<_> = (0..len).map(Cell::new).collect();
        let mut records: Vec<_> = backing
            .iter_mut()
            .enumerate()
            .map(|(id, cell)| {
                let key = if id % 4 == 0 {
                    (1u64 << 6) | ((id * 7) % 16) as u64
                } else {
                    ((id * 13 + 3) % 16) as u64
                };
                (key, id, cell)
            })
            .collect();
        let mut scratch = Workspace::<(u64, usize, &mut Cell<usize>)>::new();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let ext = ByKey(|row: &(u64, usize, &mut Cell<usize>)| row.0);
            let visit = |bucket: usize,
                         _: core::ops::Range<usize>,
                         child: &mut [(u64, usize, &mut Cell<usize>)]| {
                if bucket == 0 {
                    return; // Defer oversized bucket 0 until parent partition completes.
                }
                child.sort_by_key(|r| r.0);
            };
            let ends = block::partition_for_test(
                &mut records,
                1,
                KeyDigit::new(ext.clone(), 6),
                &mut scratch.block,
                2,
                4,
                false,
                Some(&visit),
            );
            let deferred = &mut records[0..ends[0]];
            let calls = AtomicUsize::new(0);
            let child_visit =
                |_: usize,
                 _: core::ops::Range<usize>,
                 child: &mut [(u64, usize, &mut Cell<usize>)]| {
                    assert!(
                        !fail || calls.fetch_add(1, Ordering::Relaxed) == 0,
                        "deferred child panic"
                    );
                    child.sort_by_key(|r| r.0);
                };
            block::partition_for_test(
                deferred,
                2,
                KeyDigit::new(ext, 2),
                &mut scratch.block,
                2,
                4,
                false,
                Some(&child_visit),
            );
        }));
        assert_eq!(result.is_err(), fail);
        if !fail {
            assert!(
                records
                    .windows(2)
                    .all(|w| w[0].0 < w[1].0 || (w[0].0 == w[1].0 && w[0].1 < w[1].1))
            );
        }
        let mut ids: Vec<_> = records
            .into_iter()
            .map(|(_, id, cell)| {
                assert_eq!(cell.get(), id);
                cell.set(id + 1);
                id
            })
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..len).collect::<Vec<_>>());
        assert!(backing.iter().enumerate().all(|(id, c)| c.get() == id + 1));
    }
}

#[test]
#[cfg(not(miri))]
fn deferred_parallel_children_sort_and_recover() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    // Exceed `MIN_PARALLEL_BYTES` so an oversized unbalanced child defers past
    // root completion and continues through `sort_root`.
    let record_bytes = core::mem::size_of::<(u64, usize, &mut Cell<usize>)>();
    let len = (2 * MIN_PARALLEL_BYTES).div_ceil(record_bytes) + 19;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    for fail in [false, true] {
        let mut backing: Vec<_> = (0..len).map(Cell::new).collect();
        let mut records: Vec<_> = backing
            .iter_mut()
            .enumerate()
            .map(|(id, cell)| {
                // One 75% bucket with varying low bits forces deferred parallel
                // continuation after the root digit split.
                let key = if id % 4 == 0 {
                    (1u64 << 60) | ((id as u64).wrapping_mul(0x9e3779b97f4a7c15) >> 12)
                } else {
                    (id as u64).wrapping_mul(0x9e3779b97f4a7c15) >> 20
                };
                (key, id, cell)
            })
            .collect();
        let calls = AtomicUsize::new(0);
        let result = catch_unwind(AssertUnwindSafe(|| {
            pool.install(|| {
                let mut ext = ByKey(|row: &(u64, usize, &mut Cell<usize>)| {
                    if fail && calls.fetch_add(1, Ordering::Relaxed) > 3 * len {
                        panic!("deferred child panic");
                    }
                    row.0
                });
                let tile_len = tile_capacity::<(u64, usize, &mut Cell<usize>)>(TILE_BYTES);
                if let Some(varying) = prepare_parallel::<true, _, _>(
                    &mut records,
                    u128::from(u64::MAX),
                    &mut ext,
                    tile_len,
                ) {
                    dispatch_root(&mut records, ext, varying, tile_len, ParallelRoot);
                }
            });
        }));
        assert_eq!(result.is_err(), fail);
        if !fail {
            assert!(
                records
                    .windows(2)
                    .all(|w| w[0].0 < w[1].0 || (w[0].0 == w[1].0 && w[0].1 < w[1].1))
            );
        }
        let mut ids: Vec<_> = records
            .into_iter()
            .map(|(_, id, cell)| {
                assert_eq!(cell.get(), id);
                cell.set(id + 1);
                id
            })
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..len).collect::<Vec<_>>());
        assert!(backing.iter().enumerate().all(|(id, c)| c.get() == id + 1));
    }
}
