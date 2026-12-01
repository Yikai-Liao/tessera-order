// SPDX-License-Identifier: BSD-2-Clause

#![no_main]

use core::cmp::{Ordering, Reverse};
use libfuzzer_sys::fuzz_target;
use tessera_order::{
    RadixKey, argsort, argsort_by_key, select_nth, select_nth_by_key, sort, sort_by_cached_key,
    sort_by_key,
};

fuzz_target!(|data: &[u8]| check(data));

/// Checks Tessera's ordering operations against independent standard-library
/// comparators (`Ord::cmp` and `f64::total_cmp`).
///
/// Bytes `0..2` select a length below 8,193, or one million when both are 255.
/// Bytes `2..4` select the rank for `select_nth` (and enable `argsort`,
/// `select_nth` and `sort_by_cached_key` below one million records, keeping the
/// 1M branch fast). Remaining bytes supply repeating key material.
fn check(data: &[u8]) {
    if data.len() < 5 {
        return;
    }
    let len = if data[0..2] == [255, 255] {
        1_000_000
    } else {
        usize::from(u16::from_le_bytes([data[0], data[1]])) % 8193
    };
    let selector = (len < 1_000_000).then(|| u16::from_le_bytes([data[2], data[3]]));
    let payload = &data[4..];

    let bytes: Vec<i8> = (0..len).map(|i| payload[i % payload.len()] as i8).collect();
    check_key(bytes.clone(), selector, Ord::cmp);
    check_key(
        bytes.iter().copied().map(Reverse).collect(),
        selector,
        Ord::cmp,
    );

    // Inconsistent keys may return any order, but must preserve every record.
    let input: Vec<(i8, usize)> = bytes.into_iter().zip(0..len).collect();
    let mut actual = input.clone();
    let mut calls = 0u8;
    sort_by_key(&mut actual, |&(key, _)| {
        calls = calls.wrapping_add(1);
        key.wrapping_add(calls as i8)
    });
    actual.sort_by_key(|&(_, id)| id);
    assert_eq!(actual, input);

    let wide: Vec<i128> = (0..len)
        .map(|i| i128::from_le_bytes(std::array::from_fn(|j| payload[(i + j) % payload.len()])))
        .collect();
    check_key(wide, selector, Ord::cmp);

    let tuples: Vec<(u16, u8)> = (0..len)
        .map(|i| {
            let [a, b, c] = std::array::from_fn(|j| payload[(i + j) % payload.len()]);
            (u16::from_le_bytes([a, b]), c)
        })
        .collect();
    check_key(tuples, selector, Ord::cmp);

    let floats: Vec<f64> = (0..len)
        .map(|i| {
            f64::from_bits(u64::from_le_bytes(std::array::from_fn(|j| {
                payload[(i + j) % payload.len()]
            })))
        })
        .collect();
    check_key(floats, selector, f64::total_cmp);
}

fn check_key<K: RadixKey>(keys: Vec<K>, selector: Option<u16>, cmp: fn(&K, &K) -> Ordering) {
    let len = keys.len();
    let rows: Vec<(K, usize)> = keys.iter().copied().zip(0..len).collect();
    let mut expected = rows.clone();
    expected.sort_by(|(a, _), (b, _)| cmp(a, b));
    let same_rows = |a: &[(K, usize)], b: &[(K, usize)]| {
        a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|((ak, ai), (bk, bi))| ai == bi && cmp(ak, bk).is_eq())
    };
    let same_keys = |a: &[K], b: &[(K, usize)]| {
        a.len() == b.len() && a.iter().zip(b).all(|(ak, (bk, _))| cmp(ak, bk).is_eq())
    };

    let mut by_key = rows.clone();
    sort_by_key(&mut by_key, |&(k, _)| k);
    assert!(same_rows(&by_key, &expected));

    let mut direct = keys.clone();
    sort(&mut direct);
    assert!(same_keys(&direct, &expected));

    let Some(raw) = selector else {
        return;
    };

    let mut cached = rows.clone();
    let mut seen = 0usize;
    sort_by_cached_key(&mut cached, |&(k, i)| {
        assert_eq!(i, seen);
        seen += 1;
        k
    });
    assert_eq!(seen, if len < 2 { 0 } else { len });
    assert!(same_rows(&cached, &expected));

    let expected_indices: Vec<usize> = expected.iter().map(|&(_, i)| i).collect();
    assert_eq!(argsort(&keys), expected_indices);
    assert_eq!(argsort_by_key(&rows, |&(k, _)| k), expected_indices);

    if len > 0 {
        let rank = usize::from(raw) % len;
        let pivot_row = expected[rank];

        let mut direct_sel = keys;
        let (before, nth, after) = select_nth(&mut direct_sel, rank);
        assert!(cmp(nth, &pivot_row.0).is_eq());
        assert!(before.iter().all(|k| cmp(k, &pivot_row.0).is_le()));
        assert!(after.iter().all(|k| cmp(k, &pivot_row.0).is_ge()));
        direct_sel.sort_by(cmp);
        assert!(same_keys(&direct_sel, &expected));

        let cmp_row =
            |(ak, ai): &(K, usize), (bk, bi): &(K, usize)| cmp(ak, bk).then_with(|| ai.cmp(bi));
        let mut keyed_sel = rows;
        let (before, nth, after) = select_nth_by_key(&mut keyed_sel, rank, |&(k, _)| k);
        assert!(cmp_row(nth, &pivot_row).is_eq());
        assert!(before.iter().all(|row| cmp_row(row, &pivot_row).is_lt()));
        assert!(after.iter().all(|row| cmp_row(row, &pivot_row).is_gt()));
        keyed_sel.sort_by(|(a, _), (b, _)| cmp(a, b));
        assert!(same_rows(&keyed_sel, &expected));
    }
}
