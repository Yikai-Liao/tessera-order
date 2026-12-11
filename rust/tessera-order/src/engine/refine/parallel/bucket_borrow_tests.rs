// SPDX-License-Identifier: BSD-2-Clause

//! Exercise scoped bucket handoff through the real partition callback.

use super::*;
use crate::engine::key::{ByKey, KeyDigit};
use crate::engine::unwind::{Drops, Tracked};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

fn sort_group<T: Send, E: Extract<T> + Clone + Send>(records: &mut [T], extractor: E) {
    let mut scratch = Workspace::new();
    let mut child_scratch = Workspace::new();
    let mut visit = |_: usize,
                     _: core::ops::Range<usize>,
                     bucket: &mut [T],
                     digit: &mut KeyDigit<E, E::Value>| {
        Sorter(
            &mut child_scratch,
            &mut digit.0,
            tile_capacity::<T>(TILE_BYTES),
            &mut (),
        )
        .sort_child(bucket, 3, ALL);
    };
    let digit = KeyDigit::new(extractor, 2);
    block::partition(records, 1, digit, &mut scratch.block, &mut visit);
}

#[test]
#[cfg(not(miri))]
fn streamed_child_can_reenter_and_panic() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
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
                    if calls.fetch_add(1, Ordering::Relaxed) > 2 * len
                        && !entered.swap(true, Ordering::Relaxed)
                    {
                        let (left, right) = rayon::join(|| 91, || 91);
                        assert_eq!(left, right);
                        assert!(!fail, "panic in streamed child after reentry");
                    }
                    row.0
                });
                Sorter(&mut Workspace::new(), &mut extractor, 8, &mut ()).sort_root(
                    &mut records,
                    u128::from(u64::MAX),
                    ALL,
                );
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
        let mut extractor = ByKey(|row: &(Cell<u128>, Box<usize>)| row.0.get());
        assert!(
            matches!(plan_node(&records, u128::MAX, 1, 1, &mut extractor), NodePlan::Equal(pivot) if pivot == equal)
        );
        Sorter(&mut Workspace::new(), &mut extractor, 1, &mut ()).execute_node(
            &mut serial,
            u128::MAX,
            NodePlan::Equal(equal),
            ALL,
        );
        pool.install(|| {
            Sorter(&mut Workspace::new(), &mut extractor, 1, &mut ()).sort_root(
                &mut records,
                u128::MAX,
                ALL,
            );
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
        let cap = tile::finishing_capacity::<(u64, usize)>(records.len(), 3, 1);
        Sorter(
            &mut Workspace::new(),
            &mut ByKey(|row: &(u64, usize)| row.0),
            cap,
            &mut (),
        )
        .sort_child(&mut records, 3, ALL);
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
                    Sorter(&mut Workspace::new(), &mut extractor, 4, &mut ()).partition_root(
                        &mut records,
                        Split(1, u64::MAX as u128 >> 1, None, SplitKind::Digit(63)),
                        3,
                        index,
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
    let keys = [3_u64, 2, 3, 0, 7, 6, 7, 4];
    let (drops, mut records) = Drops::records(keys.len(), |id| Cell::new(keys[id]));
    sort_group(
        &mut records,
        ByKey(&|row: &Tracked<Cell<u64>>| row.value.get()),
    );
    assert_eq!(
        records.iter().map(|row| row.id).collect::<Vec<_>>(),
        [3, 1, 0, 2, 7, 5, 4, 6]
    );
    drops.assert_dropped(records);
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
            Order::DescendingStrict
        ));
        assert_eq!(
            prepare_parallel::<true, _, _, _>(
                &mut strict_desc,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
                &mut (),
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
            Order::DescendingTies
        ));

        let mid = len / 2;
        let mut seam_tie = mk(&|i| {
            let rank = if i == mid { mid - 1 } else { i };
            (len - rank) as u64
        });
        assert!(matches!(
            confirm_order_parallel(&mut seam_tie, &mut ext),
            Order::DescendingTies
        ));
        assert_eq!(
            prepare_parallel::<true, _, _, _>(
                &mut seam_tie,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
                &mut (),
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
            scan_varying_waves(&mut constant, u128::from(u64::MAX), ext.clone()).0,
            0
        );

        let mut flat_asc = mk(&|i| u64::from(i >= 50));
        assert!(sample_order_pairs(&flat_asc, &mut ext) == Some(Order::Flat));
        assert_eq!(
            prepare_parallel::<true, _, _, _>(
                &mut flat_asc,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
                &mut (),
            ),
            None
        );
        assert!(flat_asc.iter().enumerate().all(|(i, r)| r.1 == i));

        let mut flat_desc = mk(&|i| u64::from(i < 50));
        assert!(sample_order_pairs(&flat_desc, &mut ext) == Some(Order::Flat));
        assert_eq!(
            prepare_parallel::<true, _, _, _>(
                &mut flat_desc,
                u128::from(u64::MAX),
                &mut ext,
                tile_len,
                &mut (),
            ),
            None
        );
        assert!(flat_desc.windows(2).all(|w| {
            w[0].0.get() < w[1].0.get() || (w[0].0.get() == w[1].0.get() && w[0].1 < w[1].1)
        }));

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

        let mut late = mk(&|_| 0x100);
        late[len - 1].0.set(0x105);
        let (varying, scanned) = scan_varying_waves(&mut late, 0xff, ext.clone());
        assert_eq!(varying, 0x5);
        assert_eq!(scanned, len);

        let mut early = mk(&|_| 0);
        early[1].0.set(0xff);
        let (varying, scanned) = scan_varying_waves(&mut early, 0xff, ext.clone());
        assert_eq!(varying, 0xff);
        assert!(scanned >= 2 && scanned < len);
    });
}

#[test]
fn deferred_handoff_reuses_buffers_and_recovers() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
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
                    return;
                }
                child.sort_by_key(|r| r.0);
            };
            let ends = block::partition_sharded::<false, _, _>(
                &mut records,
                1,
                KeyDigit::new(ext.clone(), 6),
                &mut scratch.block,
                2,
                4,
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
            block::partition_sharded::<false, _, _>(
                deferred,
                2,
                KeyDigit::new(ext, 2),
                &mut scratch.block,
                2,
                4,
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
fn ascending_join_bounds_peeling_keys_and_keeps_midpoint_ties_intact() {
    thread_local! {
        static WORKER_BASE: Cell<usize> = const { Cell::new(0) };
    }

    struct ProbeState<'a> {
        peak_stack: &'a AtomicUsize,
        limit: AtomicUsize,
    }

    impl ProbeState<'_> {
        fn classify(&self, record: usize) -> u64 {
            let marker = 0usize;
            let cur_sp = core::ptr::from_ref(&marker).addr();
            WORKER_BASE.with(|b| {
                let base = b.get();
                if base != 0 {
                    self.peak_stack
                        .fetch_max(base.abs_diff(cur_sp), Ordering::Relaxed);
                }
            });
            let cur = self.limit.load(Ordering::Relaxed);
            let limit = if cur == usize::MAX {
                let init = record.saturating_mul(2).saturating_sub(1);
                self.limit.store(init, Ordering::Relaxed);
                init
            } else {
                cur
            };
            u64::from(record >= limit)
        }
    }

    impl Clone for ProbeState<'_> {
        fn clone(&self) -> Self {
            Self {
                peak_stack: self.peak_stack,
                limit: AtomicUsize::new(usize::MAX),
            }
        }
    }

    #[derive(Clone)]
    struct RecordBand<'a>(&'a std::sync::Mutex<Vec<Range<usize>>>);

    impl TieSink<usize> for RecordBand<'_> {
        const ACTIVE: bool = true;
        fn finish_band(&mut self, band: &mut [usize]) {
            self.0
                .lock()
                .unwrap()
                .push(band[0]..band[band.len() - 1] + 1);
        }
    }

    // Tiny 256 KiB worker stacks fail immediately if peeling keys cause linear join recursion.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .stack_size(256 * 1024)
        .build()
        .unwrap();
    pool.broadcast(|_| {
        let anchor = 0usize;
        WORKER_BASE.with(|b| b.set(core::ptr::from_ref(&anchor).addr()));
    });

    for len in [8_192usize, 65_536] {
        let mut peeling: Vec<usize> = (0..len).collect();
        let peak_stack = AtomicUsize::new(0);
        let sink_bands = std::sync::Mutex::new(Vec::new());
        let state = ProbeState {
            peak_stack: &peak_stack,
            limit: AtomicUsize::new(usize::MAX),
        };
        let peel_ext = ByKey(move |record: &usize| state.classify(*record));
        pool.install(|| {
            finish_ascending_join(&mut peeling, 2, 4, &peel_ext, &RecordBand(&sink_bands));
        });
        let used = peak_stack.load(Ordering::Relaxed);
        assert!(
            used < 64 * 1024,
            "peeling keys grew worker stack usage to {used} bytes at len={len}"
        );
        assert_eq!(peeling, (0..len).collect::<Vec<_>>());
    }

    let len = 32_768usize;
    // Consistent ascending keys with a tie band crossing the midpoint (and another reaching the
    // end) must deliver each multi-record tie band intact and once, even at budget = 1.
    let key_of = |i: &usize| -> u64 {
        if (10_000..22_000).contains(i) {
            10_000
        } else if *i >= 28_000 {
            28_000
        } else {
            *i as u64
        }
    };
    for budget in [1, 4] {
        let mut consistent: Vec<usize> = (0..len).collect();
        let bands = std::sync::Mutex::new(Vec::new());
        pool.install(|| {
            finish_ascending_join(
                &mut consistent,
                64,
                budget,
                &ByKey(key_of),
                &RecordBand(&bands),
            );
        });
        let mut got = bands.into_inner().unwrap();
        got.sort_by_key(|r| r.start);
        assert_eq!(got, vec![10_000..22_000, 28_000..len]);
    }
}

#[test]
#[cfg(not(miri))]
fn deferred_parallel_children_sort_and_recover() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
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
                if let Some(varying) = prepare_parallel::<true, _, _, _>(
                    &mut records,
                    u128::from(u64::MAX),
                    &mut ext,
                    tile_len,
                    &mut (),
                ) {
                    Sorter(&mut Workspace::new(), &mut ext, tile_len, &mut ()).sort_root(
                        &mut records,
                        varying,
                        ALL,
                    );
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
