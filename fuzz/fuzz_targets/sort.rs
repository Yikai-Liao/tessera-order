// SPDX-License-Identifier: BSD-2-Clause

#![no_main]

use libfuzzer_sys::fuzz_target;
use std::cmp::Reverse;
use tessera_order::{
    RadixKey, argsort, argsort_by_key, select_nth, select_nth_by_key, sort, sort_by_cached_key,
    sort_by_key,
};

fuzz_target!(|data: &[u8]| check(data));

/// Checks Tessera's ordering operations against a `RadixKey::encode` oracle.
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
    check_key(bytes.clone(), selector);
    check_key(bytes.iter().copied().map(Reverse).collect(), selector);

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
    check_key(wide, selector);

    let floats: Vec<f64> = (0..len)
        .map(|i| {
            f64::from_bits(u64::from_le_bytes(std::array::from_fn(|j| {
                payload[(i + j) % payload.len()]
            })))
        })
        .collect();
    check_key(floats, selector);
}

fn check_key<K: RadixKey>(keys: Vec<K>, selector: Option<u16>)
where
    K::Encoded: core::fmt::Debug,
{
    let len = keys.len();
    let rows: Vec<(K, usize)> = keys.iter().copied().zip(0..len).collect();
    let mut expected = rows.clone();
    expected.sort_by_key(|&(k, _)| k.encode());
    let same_rows = |a: &[(K, usize)], b: &[(K, usize)]| {
        a.iter()
            .map(|&(k, i)| (k.encode(), i))
            .eq(b.iter().map(|&(k, i)| (k.encode(), i)))
    };

    let mut by_key = rows.clone();
    sort_by_key(&mut by_key, |&(k, _)| k);
    assert!(same_rows(&by_key, &expected));

    let mut direct = keys.clone();
    sort(&mut direct);
    assert!(
        direct
            .iter()
            .map(|k| k.encode())
            .eq(expected.iter().map(|&(k, _)| k.encode()))
    );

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
        let pivot = expected[rank].0.encode();

        let mut direct_sel = keys;
        let (before, nth, after) = select_nth(&mut direct_sel, rank);
        assert_eq!(nth.encode(), pivot);
        assert!(before.iter().all(|k| k.encode() <= pivot));
        assert!(after.iter().all(|k| k.encode() >= pivot));
        direct_sel.sort_by_key(|k| k.encode());
        assert!(
            direct_sel
                .iter()
                .map(|k| k.encode())
                .eq(expected.iter().map(|&(k, _)| k.encode()))
        );

        let mut keyed_sel = rows;
        let (before, nth, after) = select_nth_by_key(&mut keyed_sel, rank, |&(k, _)| k);
        let pivot_row = (pivot, expected[rank].1);
        assert_eq!((nth.0.encode(), nth.1), pivot_row);
        assert!(before.iter().all(|&(k, i)| (k.encode(), i) < pivot_row));
        assert!(after.iter().all(|&(k, i)| (k.encode(), i) > pivot_row));
        keyed_sel.sort_by_key(|&(k, _)| k.encode());
        assert!(same_rows(&keyed_sel, &expected));
    }
}
