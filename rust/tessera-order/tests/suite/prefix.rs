// SPDX-License-Identifier: BSD-2-Clause

use core::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(all(feature = "rayon", not(miri)))]
use std::sync::atomic::AtomicBool;
#[cfg(feature = "rayon")]
use std::sync::atomic::{AtomicUsize, Ordering};
use tessera_order::{
    argsort_by_bytes, argsort_by_prefix, argsort_bytes, sort_by_bytes, sort_by_key, sort_by_prefix,
    sort_bytes,
};
#[cfg(feature = "rayon")]
use tessera_order::{
    par_argsort_by_bytes, par_argsort_by_prefix, par_argsort_bytes, par_sort_by_bytes,
    par_sort_by_key, par_sort_by_prefix, par_sort_bytes,
};

#[derive(Debug, PartialEq, Eq)]
struct NonCopyRow {
    p0: u128,
    p1: u64,
    id: Box<usize>,
}

impl NonCopyRow {
    fn new(p0: u128, p1: u64, id: usize) -> Self {
        Self {
            p0,
            p1,
            id: Box::new(id),
        }
    }

    fn clone_vec(src: &[Self]) -> Vec<Self> {
        src.iter().map(|r| Self::new(r.p0, r.p1, *r.id)).collect()
    }
}

fn check_two_stage_rows(rows: &[NonCopyRow]) {
    let mut expected = NonCopyRow::clone_vec(rows);
    expected.sort_by_key(|r| (r.p0, r.p1));
    let expected_ids: Vec<usize> = expected.iter().map(|r| *r.id).collect();
    let any_tie = rows.len() >= 2 && {
        let mut keys: Vec<u128> = rows.iter().map(|r| r.p0).collect();
        keys.sort_unstable();
        keys.windows(2).any(|w| w[0] == w[1])
    };

    let mut actual = NonCopyRow::clone_vec(rows);
    let mut tie_calls = 0usize;
    sort_by_prefix(
        &mut actual,
        |r| r.p0,
        |ties| {
            assert!(ties.len() >= 2);
            // Incoming equal-prefix bands must already be in stable input order.
            assert!(ties.windows(2).all(|w| *w[0].id < *w[1].id));
            tie_calls += 1;
            sort_by_key(ties, |r| r.p1);
        },
    );
    assert_eq!(actual, expected);
    if !any_tie {
        assert_eq!(tie_calls, 0);
    }

    let mut idx_tie_calls = 0usize;
    let idx = argsort_by_prefix(
        rows,
        |r| r.p0,
        |ties| {
            assert!(ties.len() >= 2);
            assert!(ties.windows(2).all(|w| w[0] < w[1]));
            idx_tie_calls += 1;
            sort_by_key(ties, |&i| rows[i].p1);
        },
    );
    assert_eq!(
        idx.iter().map(|&i| *rows[i].id).collect::<Vec<_>>(),
        expected_ids
    );
    if !any_tie {
        assert_eq!(idx_tie_calls, 0);
    }

    #[cfg(feature = "rayon")]
    {
        let par_ties = AtomicUsize::new(0);
        let mut par_actual = NonCopyRow::clone_vec(rows);
        par_sort_by_prefix(
            &mut par_actual,
            |r| r.p0,
            |ties| {
                assert!(ties.len() >= 2);
                assert!(ties.windows(2).all(|w| *w[0].id < *w[1].id));
                par_ties.fetch_add(1, Ordering::Relaxed);
                par_sort_by_key(ties, |r| r.p1);
            },
        );
        assert_eq!(par_actual, expected);
        if !any_tie {
            assert_eq!(par_ties.load(Ordering::Relaxed), 0);
        }

        let par_idx_ties = AtomicUsize::new(0);
        let par_idx = par_argsort_by_prefix(
            rows,
            |r| r.p0,
            |ties| {
                assert!(ties.len() >= 2);
                assert!(ties.windows(2).all(|w| w[0] < w[1]));
                par_idx_ties.fetch_add(1, Ordering::Relaxed);
                par_sort_by_key(ties, |&i| rows[i].p1);
            },
        );
        assert_eq!(
            par_idx.iter().map(|&i| *rows[i].id).collect::<Vec<_>>(),
            expected_ids
        );
        if !any_tie {
            assert_eq!(par_idx_ties.load(Ordering::Relaxed), 0);
        }
    }
}

#[test]
fn prefix_tie_continuation_covers_all_leaf_and_node_paths() {
    // Empty and singleton never invoke `tie`.
    check_two_stage_rows(&[]);
    check_two_stage_rows(&[NonCopyRow::new(7, 3, 0)]);

    // Zero-sized records still dispatch equal-prefix bands cleanly.
    #[derive(Clone, Copy)]
    struct Zst;
    let mut zsts = [Zst; 5];
    let mut zst_band_len = 0;
    sort_by_prefix(&mut zsts, |_| 9u32, |band| zst_band_len = band.len());
    assert_eq!(zst_band_len, 5);
    let mut zst_bytes = [Zst; 4];
    sort_by_bytes(&mut zst_bytes, |_| b"same");

    let n_small = 25;
    let n_large = if cfg!(miri) { 68 } else { 70_000 };

    // 1. All-equal (`Order::Equal` below and above 8192).
    for len in [n_small, n_large] {
        let rows: Vec<_> = (0..len)
            .map(|i| NonCopyRow::new(0xdead_beef << 64, (i as u64).wrapping_mul(17) % 11, i))
            .collect();
        check_two_stage_rows(&rows);
    }

    // 2. Strictly ascending and strictly descending (zero tie calls).
    for len in [n_small, n_large] {
        let asc: Vec<_> = (0..len)
            .map(|i| NonCopyRow::new(i as u128, (len - i) as u64, i))
            .collect();
        check_two_stage_rows(&asc);

        let desc: Vec<_> = (0..len)
            .map(|i| NonCopyRow::new((len - i) as u128, i as u64, i))
            .collect();
        check_two_stage_rows(&desc);
    }

    // 3. Ascending with ties (including huge seam-straddling ties) and descending with ties.
    for len in [n_small, n_large] {
        let asc_ties: Vec<_> = (0..len)
            .map(|i| NonCopyRow::new((i / (len / 3).max(2)) as u128, (len - i) as u64 % 7, i))
            .collect();
        check_two_stage_rows(&asc_ties);

        let desc_ties: Vec<_> = (0..len)
            .map(|i| {
                NonCopyRow::new(
                    ((len - 1 - i) / 4) as u128,
                    (i as u64).wrapping_mul(13) % 5,
                    i,
                )
            })
            .collect();
        check_two_stage_rows(&desc_ties);
    }

    // 4. Nearly sorted (`insertion_probe` and `SourceOrder` sparse inversions) + dominant mode.
    for len in [n_small, n_large] {
        let mut near: Vec<_> = (0..len)
            .map(|i| NonCopyRow::new((i / 3) as u128, (len - i) as u64 % 9, i))
            .collect();
        near.swap(1, len / 2);
        for (pos, r) in near.iter_mut().enumerate() {
            *r.id = pos;
        }
        check_two_stage_rows(&near);

        let dominant: Vec<_> = (0..len)
            .map(|i| {
                let p0 = if i % 64 == 0 {
                    (i % 192) as u128
                } else {
                    1u128 << 80
                };
                NonCopyRow::new(p0, (len - i) as u64 % 13, i)
            })
            .collect();
        check_two_stage_rows(&dominant);
    }

    // 5. Rotated two-run (`NodePlan::Runs`), two-run `PackedRuns`, low-half, high-half and full 128b.
    let rotated: Vec<_> = (0..n_large)
        .map(|i| {
            let hi = if i < n_large / 3 { 1u128 << 120 } else { 0 };
            NonCopyRow::new(hi | ((i % 29) as u128), (n_large - i) as u64 % 11, i)
        })
        .collect();
    check_two_stage_rows(&rotated);

    let packed_sparse: Vec<_> = (0..n_large)
        .map(|i| {
            let h = (i as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let p0 = ((h & 0x7) << 118) | (h & 0x1ff);
            NonCopyRow::new(p0, (i as u64).wrapping_mul(31) % 17, i)
        })
        .collect();
    check_two_stage_rows(&packed_sparse);

    // 1-byte window (`lower == 0` in `argsort` and `split.1 == 0` in `execute_node` / `partition_root`).
    let single_byte: Vec<_> = (0..n_large)
        .map(|i| NonCopyRow::new(((i * 37) % 19) as u128, (n_large - i) as u64 % 23, i))
        .collect();
    check_two_stage_rows(&single_byte);
}

#[derive(Debug, PartialEq, Eq)]
struct OwnedBytes {
    data: Vec<u8>,
    id: Box<usize>,
}

impl OwnedBytes {
    fn new(data: Vec<u8>, id: usize) -> Self {
        Self {
            data,
            id: Box::new(id),
        }
    }

    fn clone_vec(src: &[Self]) -> Vec<Self> {
        src.iter()
            .map(|r| Self::new(r.data.clone(), *r.id))
            .collect()
    }
}

fn check_byte_suite(items: &[Vec<u8>]) {
    let rows: Vec<OwnedBytes> = items
        .iter()
        .enumerate()
        .map(|(i, b)| OwnedBytes::new(b.clone(), i))
        .collect();
    let mut expected = OwnedBytes::clone_vec(&rows);
    expected.sort_by(|a, b| a.data.cmp(&b.data));
    let expected_ids: Vec<usize> = expected.iter().map(|r| *r.id).collect();
    let expected_vecs: Vec<Vec<u8>> = expected.iter().map(|r| r.data.clone()).collect();

    let mut direct = items.to_vec();
    sort_bytes(&mut direct);
    assert_eq!(direct, expected_vecs);

    let mut keyed = OwnedBytes::clone_vec(&rows);
    sort_by_bytes(&mut keyed, |r| r.data.as_slice());
    assert_eq!(keyed, expected);

    assert_eq!(argsort_bytes(items), expected_ids);
    assert_eq!(argsort_by_bytes(&rows, |r| r.data.as_slice()), expected_ids);

    #[cfg(feature = "rayon")]
    {
        let mut par_direct = items.to_vec();
        par_sort_bytes(&mut par_direct);
        assert_eq!(par_direct, expected_vecs);

        let mut par_keyed = OwnedBytes::clone_vec(&rows);
        par_sort_by_bytes(&mut par_keyed, |r| r.data.as_slice());
        assert_eq!(par_keyed, expected);

        assert_eq!(par_argsort_bytes(items), expected_ids);
        assert_eq!(
            par_argsort_by_bytes(&rows, |r| r.data.as_slice()),
            expected_ids
        );
    }
}

#[test]
fn byte_and_string_sorting_handles_embedded_nuls_lengths_and_long_lcp() {
    let mut tricky: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"\0".to_vec(),
        b"\0\0".to_vec(),
        b"\0a".to_vec(),
        b"ab".to_vec(),
        b"ab\0".to_vec(),
        b"ab\0\0".to_vec(),
        b"ab\0a".to_vec(),
        b"abcdefghijklmno".to_vec(),
        b"abcdefghijklmno\0".to_vec(),
        b"abcdefghijklmno\0\0".to_vec(),
        b"abcdefghijklmno\0x".to_vec(),
        b"abcdefghijklmno\x01".to_vec(),
        "é".as_bytes().to_vec(),
        "e\u{301}".as_bytes().to_vec(),
        "🦀".as_bytes().to_vec(),
    ];
    let max_len = if cfg!(miri) { 18 } else { 34 };
    for len in 0..=max_len {
        tricky.push(vec![0u8; len]);
        tricky.push(vec![b'm'; len]);
        let mut nul_padded = vec![b'm'; len];
        nul_padded.push(0);
        tricky.push(nul_padded);
    }
    // Duplicate and shuffle deterministically to verify stability on every edge length.
    let base_len = tricky.len();
    let reps = if cfg!(miri) { 2 } else { 3 };
    let mut corpus = Vec::with_capacity(base_len * reps);
    for i in 0..(base_len * reps) {
        corpus.push(tricky[(i * 19 + 7) % base_len].clone());
    }
    check_byte_suite(&corpus);

    // Long shared LCP skip (identical prefix + suffix, and completely identical).
    let (lcp_bytes, lcp_count) = if cfg!(miri) { (128, 16) } else { (4096, 400) };
    let header = vec![b'h'; lcp_bytes];
    let mut long_lcp = Vec::with_capacity(lcp_count);
    for i in 0..lcp_count {
        let mut buf = header.clone();
        if i % 5 != 0 {
            buf.push((255 - (i % 17)) as u8);
            buf.push((i % 7) as u8);
        }
        long_lcp.push(buf);
    }
    check_byte_suite(&long_lcp);

    let all_same_long = vec![header; lcp_count];
    check_byte_suite(&all_same_long);
}

#[test]
fn deep_caterpillar_byte_tries_switch_to_iterative_work_stack() {
    // > MAX_RECURSIVE_PASSES (16) distinct 15-byte levels with > 64 active strings at every
    // transition so execution crosses from recursive passes into the iterative O(√n) work stack.
    let levels = if cfg!(miri) { 18 } else { 22 };
    let tail_fan = if cfg!(miri) { 66 } else { 72 };
    let mut items = Vec::with_capacity(levels * 2 + tail_fan);
    for d in 0..levels {
        let mut s = vec![b'a'; d * 15];
        s.push(b'b');
        items.push(s.clone());
        items.push(s);
    }
    for j in 0..tail_fan {
        let mut s = vec![b'a'; levels * 15];
        s.push(b'a' + ((tail_fan - 1 - j) % 9) as u8);
        if j % 3 == 0 {
            s.push(0);
        }
        items.push(s);
    }
    // Deterministic permutation.
    let n = items.len();
    let perm: Vec<Vec<u8>> = (0..n).map(|i| items[(i * 37 + 11) % n].clone()).collect();
    check_byte_suite(&perm);
}

#[test]
fn unwind_and_inconsistent_prefixes_preserve_non_copy_records() {
    let len: usize = if cfg!(miri) { 135 } else { 1_025 };
    let bucket0_len = len.div_ceil(2);
    let make_records = || -> Vec<(Box<usize>, Cell<u32>, Vec<u8>)> {
        (0..len)
            .map(|i| {
                let mut b = vec![b'p'; 18];
                b[0] = (i % 2) as u8;
                b[16] = ((i.wrapping_mul(73)) % 251) as u8;
                b[17] = ((i.wrapping_mul(131)) % 251) as u8;
                (Box::new(i), Cell::new(0), b)
            })
            .collect()
    };
    let assert_intact = |records: Vec<(Box<usize>, Cell<u32>, Vec<u8>)>| {
        let mut ids: Vec<usize> = records.into_iter().map(|r| *r.0).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..len).collect::<Vec<_>>());
    };

    // 1. Panic inside `tie` preserves all records and prior interior edits.
    let mut recs = make_records();
    let res = catch_unwind(AssertUnwindSafe(|| {
        sort_by_prefix(
            &mut recs,
            |r| r.2[0],
            |ties| {
                ties[0].1.set(99);
                panic!("tie unwind");
            },
        );
    }));
    assert!(res.is_err());
    assert!(recs.iter().any(|r| r.1.get() == 99));
    assert_intact(recs);

    let recs = make_records();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let _ = argsort_by_prefix(
            &recs,
            |r| r.2[0],
            |ties| {
                recs[ties[0]].1.set(77);
                panic!("argsort tie unwind");
            },
        );
    }));
    assert!(res.is_err());
    assert!(recs.iter().enumerate().all(|(i, r)| *r.0 == i));
    assert!(recs.iter().any(|r| r.1.get() == 77));

    // 2. Panic inside `sort_by_bytes` suffix continuation (both during `plan_continuation`
    //    and after child `tile::Scratch` Pass 1 has moved owned records out of `recs` into
    //    scratch) cannot pass on a root-only unwind and never calls the extractor on recovery.
    for panic_in_scratch in [false, true] {
        let mut recs = make_records();
        let start_addr = recs.as_ptr().addr();
        let end_addr = start_addr + recs.len() * core::mem::size_of_val(&recs[0]);
        let slice_addrs = start_addr..end_addr;
        let mut zero_run = 0usize;
        let mut awaiting_suffix = false;
        let mut in_suffix = false;
        let mut suffix_reads = 0usize;
        let mut panicked = false;
        let mut recovery_called = false;
        let res = catch_unwind(AssertUnwindSafe(|| {
            sort_by_bytes(&mut recs, |r| {
                if panicked || std::thread::panicking() {
                    recovery_called = true;
                }
                if !in_suffix {
                    if r.2[0] == 0 {
                        if awaiting_suffix {
                            in_suffix = true;
                        } else {
                            zero_run += 1;
                        }
                    } else {
                        if zero_run >= bucket0_len {
                            awaiting_suffix = true;
                        }
                        zero_run = 0;
                    }
                }
                if in_suffix {
                    suffix_reads += 1;
                    let moved_to_scratch = !slice_addrs.contains(&core::ptr::from_ref(r).addr());
                    if (!panic_in_scratch && suffix_reads == 2)
                        || (panic_in_scratch && moved_to_scratch)
                    {
                        panicked = true;
                        panic!("byte suffix key unwind");
                    }
                }
                r.2.as_slice()
            });
        }));
        let err = res.expect_err("expected panic during byte suffix continuation");
        assert_eq!(err.downcast_ref::<&str>(), Some(&"byte suffix key unwind"));
        assert!(in_suffix, "panic occurred before suffix continuation");
        assert!(panicked, "intended suffix panic trigger did not fire");
        assert!(!recovery_called, "recovery called extractor during unwind");
        assert_intact(recs);
    }

    // 3. Inconsistent / alternating long byte keys terminate and preserve all records & valid indices.
    static ALT_A: [u8; 256] = [0x11; 256];
    static ALT_B: [u8; 256] = [0x22; 256];
    let mut recs = make_records();
    let mut tick = 0usize;
    sort_by_bytes(&mut recs, |_| {
        tick = tick.wrapping_add(1);
        if tick.is_multiple_of(3) {
            &ALT_A[..192]
        } else {
            &ALT_B
        }
    });
    assert_intact(recs);

    let recs = make_records();
    let mut tick = 0usize;
    let idx = argsort_by_bytes(&recs, |_| {
        tick = tick.wrapping_add(1);
        if tick.is_multiple_of(2) {
            &ALT_A[..5]
        } else {
            &ALT_B
        }
    });
    let mut sorted_idx = idx;
    sorted_idx.sort_unstable();
    assert_eq!(sorted_idx, (0..len).collect::<Vec<_>>());

    #[cfg(all(feature = "rayon", not(miri)))]
    {
        // Above-cutoff owned records (1,280 * 1,056 B > 1 MiB) across 16 root prefix
        // bands of 80 records (> LEAF_CAP = 64) so root partitioning runs in Rayon and
        // hands each completed tie band to a Rayon worker continuation.
        let par_len = 1_280usize;
        let mut par_recs: Vec<(Box<usize>, Vec<u8>, [u8; 1024])> = (0..par_len)
            .map(|i| {
                let mut b = vec![b'p'; 20];
                b[0] = (i % 16) as u8;
                b[16..20].copy_from_slice(&((par_len - i) as u32).to_be_bytes());
                (Box::new(i), b, [0u8; 1024])
            })
            .collect();
        let seen: Vec<AtomicBool> = (0..par_len).map(|_| AtomicBool::new(false)).collect();
        let tie_reads: Vec<AtomicUsize> = (0..par_len).map(|_| AtomicUsize::new(0)).collect();
        let unique_seen = AtomicUsize::new(0);
        let panicked_bucket = AtomicUsize::new(usize::MAX);
        let panicked_on_worker = AtomicBool::new(false);
        let recovery_called_extractor = AtomicBool::new(false);

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let res = catch_unwind(AssertUnwindSafe(|| {
            pool.install(|| {
                par_sort_by_bytes(&mut par_recs, |r| {
                    let id = *r.0;
                    let bucket = usize::from(r.1[0]);
                    // Each completed 80-record root bucket is lent exclusively to one Rayon task;
                    // after that task panics, any further extractor call on any of the 80 records
                    // in `bucket` (not only the panicking record) would come from unwind recovery.
                    if std::thread::panicking() || panicked_bucket.load(Ordering::Acquire) == bucket
                    {
                        recovery_called_extractor.store(true, Ordering::Release);
                    }
                    let all_classified = unique_seen.load(Ordering::Acquire) == par_len;
                    if !seen[id].swap(true, Ordering::AcqRel) {
                        unique_seen.fetch_add(1, Ordering::AcqRel);
                    } else if all_classified
                        && tie_reads[id].fetch_add(1, Ordering::AcqRel) == 1
                        && panicked_bucket
                            .compare_exchange(
                                usize::MAX,
                                bucket,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                    {
                        panicked_on_worker
                            .store(rayon::current_thread_index().is_some(), Ordering::Release);
                        panic!("parallel byte key unwind");
                    }
                    r.1.as_slice()
                });
            });
        }));
        let err = res.expect_err("expected panic inside Rayon byte tie continuation");
        let msg = err
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| err.downcast_ref::<String>().map(String::as_str));
        assert_eq!(msg, Some("parallel byte key unwind"));
        assert!(
            panicked_on_worker.load(Ordering::Acquire),
            "panic did not fire on a Rayon worker continuation"
        );
        assert!(
            !recovery_called_extractor.load(Ordering::Acquire),
            "recovery called the extractor on a record during unwind"
        );
        let mut ids: Vec<usize> = par_recs.into_iter().map(|r| *r.0).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..par_len).collect::<Vec<_>>());
    }
}

#[test]
fn documented_byte_input_types_typecheck_and_sort() {
    use std::borrow::Cow;

    let mut strs: [&str; 3] = ["b", "a", ""];
    sort_bytes(&mut strs);
    assert_eq!(strs, ["", "a", "b"]);

    let mut strings = vec![String::from("b"), String::from("a")];
    sort_bytes(&mut strings);
    assert_eq!(strings, ["a", "b"]);

    let mut byte_refs: [&[u8]; 3] = [b"b", b"a", b""];
    sort_bytes(&mut byte_refs);
    assert_eq!(byte_refs, [&b""[..], &b"a"[..], &b"b"[..]]);

    let mut vecs = vec![b"b".to_vec(), b"a".to_vec()];
    sort_bytes(&mut vecs);
    assert_eq!(vecs, [b"a".to_vec(), b"b".to_vec()]);

    let mut cow_bytes: Vec<Cow<'_, [u8]>> = vec![
        Cow::Borrowed(b"c"),
        Cow::Owned(b"a".to_vec()),
        Cow::Borrowed(b"b"),
    ];
    sort_bytes(&mut cow_bytes);
    assert_eq!(
        cow_bytes.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        [&b"a"[..], &b"b"[..], &b"c"[..]]
    );

    let mut boxed_bytes: Vec<Box<[u8]>> = vec![b"b".to_vec().into(), b"a".to_vec().into()];
    sort_bytes(&mut boxed_bytes);
    assert_eq!(
        boxed_bytes.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        [&b"a"[..], &b"b"[..]]
    );

    let mut byte_arrays: [[u8; 2]; 2] = [*b"ba", *b"ab"];
    sort_bytes(&mut byte_arrays);
    assert_eq!(byte_arrays, [*b"ab", *b"ba"]);

    let mut boxed_strs: Vec<Box<str>> = vec!["b".into(), "a".into()];
    sort_by_bytes(&mut boxed_strs, |s| s.as_bytes());
    assert_eq!(
        boxed_strs.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        ["a", "b"]
    );

    let mut cow_strs: Vec<Cow<'_, str>> = vec![
        Cow::Borrowed("c"),
        Cow::Owned(String::from("a")),
        Cow::Borrowed("b"),
    ];
    sort_by_bytes(&mut cow_strs, |s| s.as_bytes());
    assert_eq!(
        cow_strs.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
}
