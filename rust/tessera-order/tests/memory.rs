// SPDX-License-Identifier: BSD-2-Clause

//! Per-call scratch allocation and release, measured with a counting allocator.

// Miri keeps its own allocator; the other suites cover record handling there.
#![cfg(not(miri))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use tessera_order::{sort, sort_by_key};

static POOL_GATE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static IS_POOL_WORKER: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}
struct Counting;
#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn record(bytes: isize, allocation: bool) {
    if ENABLED.try_with(Cell::get).unwrap_or(false)
        && (!IS_POOL_WORKER.try_with(Cell::get).unwrap_or(false)
            || POOL_GATE.load(Ordering::Acquire))
    {
        BYTES.with(|total| {
            let live = total.get() + bytes;
            total.set(live);
            PEAK.with(|peak| peak.set(peak.get().max(live)));
        });
        if allocation {
            ALLOCS.with(|total| total.set(total.get() + 1));
        }
    }
}

// SAFETY: all allocation operations forward the same pointer and Layout to
// System. Thread-local bookkeeping neither allocates nor changes storage.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a valid allocation layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record(layout.size() as isize, true);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record(-(layout.size() as isize), false);
        // SAFETY: ptr/layout came from this forwarding allocator.
        unsafe {
            System.dealloc(ptr, layout);
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the original pointer/layout and requested size come from
        // GlobalAlloc's caller and are passed unchanged to System.
        let next = unsafe { System.realloc(ptr, layout, size) };
        if !next.is_null() {
            record(size as isize - layout.size() as isize, true);
        }
        next
    }
}

fn measure(f: impl FnOnce()) -> (usize, isize) {
    measure_peak(f).0
}

/// Measures allocation count, net bytes and the peak live size of one call.
fn measure_peak(f: impl FnOnce()) -> ((usize, isize), isize) {
    ALLOCS.with(|x| x.set(0));
    BYTES.with(|x| x.set(0));
    PEAK.with(|x| x.set(0));
    ENABLED.with(|x| x.set(true));
    f();
    ENABLED.with(|x| x.set(false));
    (
        (ALLOCS.with(Cell::get), BYTES.with(Cell::get)),
        PEAK.with(Cell::get),
    )
}

#[test]
fn scratch_released_after_sort() {
    let mut input: Vec<_> = (0..20000u64)
        .map(|id| (id.wrapping_mul(0x9e3779b97f4a7c15), id))
        .collect();
    let (allocations, bytes) = measure(|| sort_by_key(&mut input, |x| x.0));
    assert!(allocations > 0);
    assert_eq!(bytes, 0);
    assert!(input.is_sorted_by_key(|x| x.0));

    let mut keys: Vec<_> = (0..20000u64)
        .map(|id| id.wrapping_mul(0x9e3779b97f4a7c15))
        .collect();
    let (allocations, bytes) = measure(|| sort(&mut keys));
    assert!(allocations > 0);
    assert_eq!(bytes, 0);
    assert!(keys.is_sorted());
}

#[test]
fn bucket_ordered_input_keeps_scratch_in_one_tile() {
    // A sorted body with a run of keys above it is already in bucket order at
    // the top bit, so splitting there needs no block partition. The run sits
    // either side of the body: behind it after a rotation. The wide digit the
    // partition would choose reserves 2 * 2^12 blocks of records, which is
    // 8 MiB for these keys.
    let len = 65_536usize;
    let run = len / 128;
    let above: Vec<u64> = (0..run as u64).rev().map(|id| 1 << 63 | id).collect();
    let body: Vec<u64> = (0..(len - run) as u64).collect();
    for keys in [
        body.iter().chain(&above).copied().collect::<Vec<_>>(),
        above.iter().chain(&body).copied().collect::<Vec<_>>(),
    ] {
        let mut keys = keys;
        let ((_, net), peak) = measure_peak(|| sort(&mut keys));
        assert!(keys.is_sorted());
        assert_eq!(net, 0);
        assert!(peak <= 128 * 1024, "peak scratch {peak}");
    }
}

#[test]
fn ordered_inputs_do_not_allocate() {
    for len in [0, 1, 48, 49, 8193, 20000] {
        for constant in [false, true] {
            let mut keys: Vec<_> = (0..len as u64)
                .map(|id| if constant { 7 } else { id })
                .collect();
            assert_eq!(measure(|| sort(&mut keys)), (0, 0));
            let mut records: Vec<_> = keys.iter().copied().enumerate().collect();
            assert_eq!(measure(|| sort_by_key(&mut records, |x| x.1)), (0, 0));
        }
    }
}

#[test]
fn wide_serial_partition_avoids_per_bucket_free_cache_allocations() {
    // 4,096 distinct 12-bit categories trigger a full 4,096-bucket serial block
    // distribution; with one shared free stack, total heap allocations stay O(1)
    // rather than scaling with the 4,096 nonempty buckets.
    let len = 65_536usize;
    let mut keys: Vec<u64> = (0..len as u64)
        .map(|id| id.wrapping_mul(0x9e37_79b9_7f4a_7c15) & 0xfff)
        .collect();
    let (allocations, net) = measure(|| tessera_order::sort_by_cached_key(&mut keys, |&k| k));
    assert!(keys.is_sorted());
    assert_eq!(net, 0);
    assert!(
        allocations < 64,
        "expected O(1) allocations for 4096-bucket serial distribution, got {allocations}"
    );
}

#[test]
fn boundary_selection_does_not_allocate() {
    let len = 65_536usize;
    let mut constant: Vec<_> = (0..len).map(|id| (id, 7u64)).collect();
    let (allocations, net) = measure(|| {
        let (_, selected, _) = tessera_order::select_nth_by_key(&mut constant, 4, |r| r.1);
        assert_eq!(selected.0, 4);
    });
    assert_eq!((allocations, net), (0, 0));

    // Over-budget all-minimum prefix on 128-byte records: `rank + 1` exceeds
    // the sparse-order budget on both 32-bit and 64-bit targets, yet the zero
    // pivot skips scanning the suffix.
    let over_budget_rank = 4_000usize;
    assert_eq!(core::mem::size_of::<(u64, u64, [u8; 112])>(), 128);
    let mut wide: Vec<_> = (0..len as u64)
        .map(|id| {
            let key = if id <= over_budget_rank as u64 {
                0
            } else {
                1 + (id % 97)
            };
            (id, key, [0u8; 112])
        })
        .collect();
    let (allocations, net) = measure(|| {
        let (_, selected, _) = tessera_order::select_nth_by_key(&mut wide, over_budget_rank, |r| {
            assert!(
                r.0 <= over_budget_rank as u64,
                "all-minimum prefix scanned suffix at {}",
                r.0
            );
            r.1
        });
        assert_eq!(selected.0, over_budget_rank as u64);
    });
    assert_eq!((allocations, net), (0, 0));

    // Padded tuple maximum certifies the boundary without allocating scratch.
    let rank = len - 5;
    let mut tuples: Vec<_> = (0..len)
        .map(|id| {
            let key = if id >= rank {
                (u16::MAX, u8::MAX)
            } else {
                (7, 3)
            };
            (id, key)
        })
        .collect();
    let (allocations, net) = measure(|| {
        let (_, selected, _) = tessera_order::select_nth_by_key(&mut tuples, rank, |r| r.1);
        assert_eq!(selected.0, rank);
    });
    assert_eq!((allocations, net), (0, 0));
}

#[test]
fn one_sided_cut_reads_only_prefix_and_outlier() {
    let len = 65_536usize;
    let mut skewed: Vec<_> = (0..len)
        .map(|id| (id, if id == 2 { 7u64 } else { 0 }))
        .collect();
    let ((_, net), peak) = measure_peak(|| {
        let (before, selected, after) = tessera_order::select_nth_by_key(&mut skewed, 4, |r| {
            assert!(r.0 <= 5, "one-sided cut scanned past outlier at {}", r.0);
            r.1
        });
        assert_eq!(selected.0, 5);
        assert!(before.iter().map(|r| r.0).eq([0, 1, 3, 4]));
        assert_eq!(after.len(), len - 5);
        assert_eq!(after.iter().filter(|r| *r == &(2, 7)).count(), 1);
        assert!(after.iter().filter(|r| r.1 == 0).map(|r| r.0).eq(6..len));
    });
    assert_eq!(net, 0);
    assert!(peak <= 1024, "peak scratch {peak}");
}

#[test]
fn large_inputs_scale_within_sqrt_n_auxiliary_memory_bound() {
    // Across 1M, 4M and 16M records (16x input growth, 8 MiB to 128 MiB),
    // auxiliary scratch + ledger scales within O(sqrt(n)) rather than O(n).
    let mut peaks = Vec::new();
    for &len in &[1_048_576usize, 4_194_304, 16_777_216] {
        let mut rows: Vec<(u32, u32)> = (0..len as u32)
            .map(|id| (id.wrapping_mul(0x9e37_79b9), id))
            .collect();
        let ((_, net), peak) = measure_peak(|| sort_by_key(&mut rows, |r| r.0));
        assert_eq!(net, 0);
        assert!(rows.is_sorted_by_key(|r| r.0));
        peaks.push(peak);
    }
    // 16x input growth (8 MiB -> 128 MiB) grows auxiliary memory by at most ~4.5x
    // and stays well below 5 MiB (< 4% of the 128 MiB input).
    assert!(
        peaks[2] <= 5 * 1024 * 1024 && peaks[2] * 2 <= peaks[0] * 9,
        "expected O(sqrt(n)) peak growth across 1M..16M, got {peaks:?}"
    );
}

#[test]
fn ordered_byte_inputs_do_not_allocate() {
    // Deep shared-prefix staircase (> 16 passes, > 64-entry deepest band) in sorted order:
    // traverses all recursive levels into `run_work_stack` without allocating.
    let mut deep_sorted: Vec<Vec<u8>> = Vec::new();
    for level in 1..=20usize {
        let mut s = vec![b'm'; level * 16];
        s.push(b'0');
        deep_sorted.push(s);
    }
    for tail in 0..80u8 {
        let mut s = vec![b'm'; 21 * 16];
        s.extend_from_slice(&[b'a' + (tail / 26), b'a' + (tail % 26)]);
        deep_sorted.push(s);
    }
    assert!(deep_sorted.is_sorted());
    let snapshot = deep_sorted.clone();
    assert_eq!(
        measure(|| tessera_order::sort_bytes(&mut deep_sorted)),
        (0, 0)
    );
    assert_eq!(deep_sorted, snapshot);

    #[cfg(feature = "rayon")]
    {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        // Force both workers to steal from a peer deque, initialize thread-local
        // `Thread::current()`, and enter macOS `Condvar::wait` on both the caller
        // `LockLatch` and idle worker `Sleep` latches before arming counters.
        let _ = std::thread::current();
        let b1 = std::sync::Barrier::new(2);
        let b2 = std::sync::Barrier::new(2);
        pool.install(|| {
            rayon::join(
                || {
                    b1.wait();
                },
                || {
                    rayon::join(
                        || {
                            b1.wait();
                            b2.wait();
                        },
                        || {
                            b2.wait();
                        },
                    );
                },
            );
        });
        pool.install(|| std::thread::sleep(std::time::Duration::from_millis(2)));
        std::thread::sleep(std::time::Duration::from_millis(2));
        pool.broadcast(|_| {
            let _ = std::thread::current();
            IS_POOL_WORKER.with(|w| w.set(true));
            ENABLED.with(|x| x.set(true));
        });

        let measure_pool = |f: &mut (dyn FnMut() + Send)| -> usize {
            pool.broadcast(|_| ALLOCS.with(|x| x.set(0)));
            POOL_GATE.store(true, Ordering::Release);
            let (caller_allocs, _) = measure(|| pool.install(f));
            POOL_GATE.store(false, Ordering::Release);
            let worker_allocs: usize = pool.broadcast(|_| ALLOCS.with(Cell::get)).into_iter().sum();
            caller_allocs + worker_allocs
        };

        // 65,536 * 32 B = 2 MiB (> 1 MiB parallel cutoff), distinct prefixes, already ascending.
        let mut distinct: Vec<[u8; 32]> = (0..65_536u64)
            .map(|i| {
                let mut b = [0u8; 32];
                b[..8].copy_from_slice(&i.to_be_bytes());
                b
            })
            .collect();
        pool.install(|| tessera_order::par_sort_bytes(&mut distinct));
        assert_eq!(
            measure_pool(&mut || tessera_order::par_sort_bytes(&mut distinct)),
            0
        );

        // 65,536 * 32 B = 2 MiB, ascending 16-byte prefix ties that are already ordered in tails.
        let mut shared_sorted: Vec<[u8; 32]> = (0..65_536u64)
            .map(|i| {
                let mut b = [b'p'; 32];
                b[..8].copy_from_slice(&(i / 32).to_be_bytes());
                b[24..32].copy_from_slice(&(i % 32).to_be_bytes());
                b
            })
            .collect();
        assert_eq!(
            measure_pool(&mut || tessera_order::par_sort_bytes(&mut shared_sorted)),
            0
        );

        // Genuine unsorted ties inside ascending 16-byte prefixes still finish stably.
        let mut with_ties: Vec<(usize, [u8; 32])> = (0..65_536usize)
            .map(|i| {
                let mut b = [b'p'; 32];
                b[..8].copy_from_slice(&((i / 8) as u64).to_be_bytes());
                b[31] = (7 - (i % 8)) as u8 & !1;
                (i, b)
            })
            .collect();
        let mut expected = with_ties.clone();
        expected.sort_by_key(|a| a.1);
        pool.install(|| tessera_order::par_sort_by_bytes(&mut with_ties, |r| &r.1));
        assert_eq!(with_ties, expected);
    }
}
