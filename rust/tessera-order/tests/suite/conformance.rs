// SPDX-License-Identifier: BSD-2-Clause

//! Ordering tests: every key encoding, float total order, `Reverse`, length
//! thresholds, 128-bit key halves and unusual record layouts, checked against
//! the standard library's stable sort.

use std::cmp::Reverse;
use std::num::NonZero;
use tessera_order::{RadixKey, sort, sort_by_cached_key, sort_by_key};

fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut x = *state;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

#[test]
#[cfg(not(miri))]
fn insertion_budget_handles_large_input() {
    // Keep the 64-key head ordered so the 64 KiB probe runs and completes
    // with 4,064 swaps; `4,064 * 1,100,000` still overflows a 32-bit usize.
    let mut records: Vec<u32> = (0..1_100_000)
        .map(|id| {
            if id < 64 {
                id
            } else if id < 8_192 {
                id ^ 1
            } else if id < 16_384 {
                id
            } else {
                5_000_000 - id
            }
        })
        .collect();
    let mut expected = records.clone();
    expected.sort();
    sort(&mut records);
    assert_eq!(records, expected);
}

#[test]
fn integer_encodings() {
    macro_rules! check {
        ($($ty:ty),*) => {$(
            let mut state = 17;
            let mut values: Vec<$ty> = (0..if cfg!(miri) { 80 } else { 5000 })
                .map(|_| next(&mut state) as $ty).collect();
            values.extend([<$ty>::MIN, 0, <$ty>::MAX]);
            check_sort(&values);
        )*};
    }
    check!(
        u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
    );
}

fn check_sort<K: RadixKey + Ord + core::fmt::Debug>(unsorted: &[K]) {
    let (mut actual, mut expected) = (unsorted.to_vec(), unsorted.to_vec());
    expected.sort();
    sort(&mut actual);
    assert_eq!(actual, expected);
    let mut rev: Vec<_> = unsorted.iter().copied().map(Reverse).collect();
    let mut expected_rev = rev.clone();
    expected_rev.sort();
    sort(&mut rev);
    assert_eq!(rev, expected_rev);
}

#[test]
fn primitive_extension_keys() {
    let mut state = 211;
    let len = if cfg!(miri) { 49 } else { 2048 };

    // `bool`: direct sort, `Reverse`, and stable predicate partitioning.
    let bools: Vec<_> = (0..len).map(|_| next(&mut state) & 1 != 0).collect();
    check_sort(&bools);
    let mut pred: Vec<_> = (0..len).map(|id| (next(&mut state), id)).collect();
    let mut exp = pred.clone();
    exp.sort_by_key(|r| r.0 % 3 == 0);
    sort_by_cached_key(&mut pred, |r| r.0 % 3 == 0);
    assert_eq!(pred, exp);

    // `char`: ASCII, BMP, surrogate-adjacent scalars, supplementary plane, `char::MAX`.
    let special = ['\0', 'A', '\u{d7ff}', '\u{e000}', '🦀', char::MAX];
    let mut chars: Vec<char> = (0..len)
        .map(|_| {
            loop {
                let raw = (next(&mut state) as u32) % (char::MAX as u32 + 1);
                if let Some(ch) = char::from_u32(raw) {
                    break ch;
                }
            }
        })
        .collect();
    chars.extend(special);
    check_sort(&chars);

    // All 12 `NonZero<T>` primitive integer types.
    macro_rules! check_nz {
        ($($ty:ty: [$($extra:expr),*]),* $(,)?) => {$(
            let mut v: Vec<NonZero<$ty>> = (0..len)
                .map(|_| {
                    let r = next(&mut state) as $ty;
                    NonZero::new(if r == 0 { 1 } else { r }).unwrap()
                })
                .collect();
            v.extend([NonZero::<$ty>::MIN, NonZero::<$ty>::MAX $(, NonZero::new($extra as $ty).unwrap())*]);
            check_sort(&v);
        )*};
    }
    if cfg!(miri) {
        check_nz!(u8: [], u32: [], u64: [], u128: [], i64: [-1, 1]);
    } else {
        check_nz!(
            u8: [], u16: [], u32: [], u64: [], u128: [], usize: [],
            i8: [-1, 1], i16: [-1, 1], i32: [-1, 1], i64: [-1, 1], i128: [-1, 1], isize: [-1, 1],
        );
    }

    // Representative `[u8; N]` widths (1, padded 3, word 8, full 16 bytes).
    macro_rules! check_bytes {
        ($($n:literal),*) => {$(
            let mut v: Vec<[u8; $n]> = (0..len)
                .map(|_| {
                    let b = ((u128::from(next(&mut state)) << 64) | u128::from(next(&mut state)))
                        .to_le_bytes();
                    core::array::from_fn(|i| b[i])
                })
                .collect();
            v.extend([[0u8; $n], [0xffu8; $n]]);
            check_sort(&v);
        )*};
    }
    check_bytes!(1, 3, 8, 16);

    // Mixed tuple, keyed stability, and 128-bit `([u8; 12], char)` boundary.
    let tuples: Vec<_> = (0..len)
        .map(|_| {
            let r = (next(&mut state) % 9) as i16 - 4;
            let b = next(&mut state).to_le_bytes();
            (
                next(&mut state) & 1 != 0,
                NonZero::new(if r == 0 { -1 } else { r }).unwrap(),
                [b[0] % 4, b[1] % 5, b[2] % 7],
                Reverse(special[next(&mut state) as usize % special.len()]),
            )
        })
        .collect();
    check_sort(&tuples);
    let mut rows: Vec<_> = tuples.into_iter().enumerate().collect();
    let mut exp = rows.clone();
    exp.sort_by_key(|r| r.1);
    sort_by_key(&mut rows, |r| r.1);
    assert_eq!(rows, exp);
    let z = [0u8; 12];
    check_sort(&[
        (z, char::MAX),
        (z, '\0'),
        ([0xff; 12], 'a'),
        (z, '\u{e000}'),
    ]);
}

#[test]
fn float_total_order() {
    macro_rules! check {
        ($f:ty, $u:ty, $special:expr) => {{
            let mut state = 91;
            let mut values: Vec<$f> = (0..if cfg!(miri) { 80 } else { 9000 })
                .map(|_| <$f>::from_bits(next(&mut state) as $u))
                .collect();
            values.extend($special.into_iter().map(<$f>::from_bits));
            let mut expected = values.clone();
            expected.sort_by(<$f>::total_cmp);
            sort(&mut values);
            assert_eq!(
                values.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                expected.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
            );
            let mut rows: Vec<_> = values.into_iter().enumerate().collect();
            let mut expected = rows.clone();
            expected.sort_by(|a, b| b.1.total_cmp(&a.1));
            sort_by_key(&mut rows, |x| Reverse(x.1));
            assert_eq!(
                rows.iter()
                    .map(|x| (x.0, x.1.to_bits()))
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|x| (x.0, x.1.to_bits()))
                    .collect::<Vec<_>>()
            );
        }};
    }
    check!(
        f32,
        u32,
        [
            0, 1, 0x80000000, 0x80000001, 0x7f800000, 0xff800000, 0x7fc00001, 0x7f800001,
            0xffc00001
        ]
    );
    check!(
        f64,
        u64,
        [
            0,
            1,
            0x8000000000000000,
            0x8000000000000001,
            0x7ff0000000000000,
            0xfff0000000000000,
            0x7ff8000000000001,
            0xfff8000000000001
        ]
    );
}

#[test]
fn descending_ties_stay_stable() {
    let lengths: &[usize] = if cfg!(miri) {
        &[4, 49, 129]
    } else {
        &[4, 49, 129, 8192]
    };
    for &len in lengths {
        for start in [0, len / 2, len - 2] {
            for run_len in [2, 3] {
                if start + run_len > len {
                    continue;
                }
                let mut records: Vec<_> = (0..len).map(|id| ((len - id) as u64, id)).collect();
                let key = records[start].0;
                for record in &mut records[start + 1..start + run_len] {
                    record.0 = key;
                }
                let mut expected = records.clone();
                expected.sort_by_key(|record| record.0);
                sort_by_key(&mut records, |record| record.0);
                assert_eq!(
                    records, expected,
                    "len={len} start={start} run_len={run_len}"
                );
            }
        }
    }
}

#[test]
fn record_shapes_and_thresholds() {
    let mut state = 71;
    // Exercise length boundaries with full-width keys, then key shapes on
    // one multi-tile input instead of multiplying independent dimensions.
    let lengths: &[usize] = if cfg!(miri) {
        &[0, 1, 2, 47, 48, 49, 81]
    } else {
        &[0, 1, 2, 47, 48, 49, 2047, 2048, 2049, 8193, 65536]
    };
    let shape_len = if cfg!(miri) { 81 } else { 65536 };
    for (len, shape) in lengths.iter().map(|&len| (len, 2)).chain(
        (0..6)
            .filter(|&shape| shape != 2)
            .map(|shape| (shape_len, shape)),
    ) {
        let mut values: Vec<_> = (0..len)
            .map(|id| {
                let random = next(&mut state);
                let key = match shape {
                    0 => random as u128,
                    1 => (random as u128) << 64,
                    2 => ((random as u128) << 64) | next(&mut state) as u128,
                    3 => (random % 16) as u128,
                    4 => {
                        if random % 100 < 98 {
                            0
                        } else {
                            random as u128
                        }
                    }
                    _ => ((random % 8) as u128) * 0x01010101010101010101010101010101,
                };
                (key, id)
            })
            .collect();
        let mut expected = values.clone();
        expected.sort_by_key(|x| x.0);
        sort_by_key(&mut values, |x| x.0);
        assert_eq!(values, expected, "len={len} shape={shape}");
    }
}

#[test]
fn narrow_direct_ranges() {
    // Above one tile, a node whose keys differ only inside one eight-bit window
    // is finished by counting rather than by the block partition. Float keys
    // check what the fill has to preserve: equal encoded keys are equal bit
    // patterns, signed zeros and NaN payloads included.
    let lengths: &[usize] = if cfg!(miri) { &[257] } else { &[8193, 65_537] };
    let mut state = 4242;
    for &len in lengths {
        // Windows at the bottom, in the middle, in the exponent and at the top
        // of the key.
        for (low, width) in [(0usize, 8usize), (0, 3), (9, 8), (52, 8)] {
            let value_mask = (1u64 << width) - 1;
            let base = next(&mut state) & !(value_mask << low);
            let draw = |id: usize| {
                let random = (id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                base | ((random & value_mask) << low)
            };
            let mut values: Vec<f64> = (0..len).map(|id| f64::from_bits(draw(id))).collect();
            let mut expected = values.clone();
            expected.sort_by(f64::total_cmp);
            sort(&mut values);
            let sorted: Vec<u64> = values.iter().map(|x| x.to_bits()).collect();
            let wanted: Vec<u64> = expected.iter().map(|x| x.to_bits()).collect();
            assert_eq!(sorted, wanted, "f64 len={len} low={low} width={width}");

            // Only the high half varies, so a 128-bit key continues as one half.
            let mut values: Vec<u128> = (0..len).map(|id| u128::from(draw(id)) << 64).collect();
            let mut expected = values.clone();
            expected.sort();
            sort(&mut values);
            assert_eq!(values, expected, "u128 len={len} low={low} width={width}");
        }
    }
}
#[test]
fn unusual_record_layouts() {
    #[repr(align(128))]
    struct Wide {
        key: u64,
        id: usize,
        payload: [u8; 257],
    }
    let len = if cfg!(miri) { 130 } else { 4097 };
    let mut state = 9;
    let mut input: Vec<_> = (0..len)
        .map(|id| Wide {
            key: next(&mut state) % 16,
            id,
            payload: [id as u8; 257],
        })
        .collect();
    let mut expected: Vec<_> = input.iter().map(|x| (x.key, x.id)).collect();
    expected.sort_by_key(|x| x.0);
    sort_by_key(&mut input, |x| x.key);
    assert_eq!(
        input.iter().map(|x| (x.key, x.id)).collect::<Vec<_>>(),
        expected
    );
    for x in &input {
        assert_eq!(x.payload, [x.id as u8; 257]);
    }
    let mut empty = [(); 100];
    sort_by_key(&mut empty, |_| 0u8);
}

#[test]
fn tuple_keys_preserve_lexicographic_order_stability_and_bits() {
    let len = if cfg!(miri) { 64 } else { 2048 };
    let mut state = 1337;

    // Mixed signed, unsigned, reversed and float fields across non-power-of-2
    // total widths (i16 + u8 = 24 bits inside u32, plus nested Reverse<(u16, u8)>).
    let mut rows: Vec<_> = (0..len)
        .map(|id| {
            let a = (next(&mut state) % 5) as i16 - 2;
            let b = (next(&mut state) % 7) as u8;
            let c = (next(&mut state) % 9) as u16;
            let d = (next(&mut state) % 4) as u8;
            (a, b, c, d, id)
        })
        .collect();
    let mut expected = rows.clone();
    expected.sort_by_key(|r| (r.0, Reverse((r.2, r.3)), r.1));
    sort_by_key(&mut rows, |r| (r.0, Reverse((r.2, r.3)), r.1));
    assert_eq!(rows, expected);

    // Direct tuple sort including floats with signed zeros and distinct NaN payloads,
    // verifying both ordering and bit-exact counted/terminal decoding.
    let special_f32: [u32; 7] = [
        0x0000_0000,
        0x8000_0000,
        0x3f80_0000,
        0xbf80_0000,
        0x7fc0_0001,
        0x7fc0_0002,
        0xffc0_0003,
    ];
    let mut float_tuples: Vec<(u8, f32, Reverse<i8>)> = (0..len)
        .map(|i| {
            let tag = (next(&mut state) % 3) as u8;
            let f = if i < special_f32.len() * 4 {
                f32::from_bits(special_f32[i % special_f32.len()])
            } else {
                f32::from_bits(next(&mut state) as u32)
            };
            let tail = (next(&mut state) % 5) as i8 - 2;
            (tag, f, Reverse(tail))
        })
        .collect();
    let mut expected_floats = float_tuples.clone();
    expected_floats.sort_by(|x, y| {
        x.0.cmp(&y.0)
            .then_with(|| x.1.total_cmp(&y.1))
            .then_with(|| y.2.0.cmp(&x.2.0))
    });
    sort(&mut float_tuples);
    assert_eq!(
        float_tuples
            .iter()
            .map(|&(a, b, c)| (a, b.to_bits(), c))
            .collect::<Vec<_>>(),
        expected_floats
            .iter()
            .map(|&(a, b, c)| (a, b.to_bits(), c))
            .collect::<Vec<_>>()
    );

    // Exact-width nested tuple: 8 + 24 = 32 bits in u32. Shifting by storage width
    // (32 instead of 24) would discard the leading u8 and misorder these pairs.
    let mut exact_nested = [(1u8, (0u16, 0u8)), (0u8, (0u16, 1u8))];
    sort(&mut exact_nested);
    assert_eq!(exact_nested, [(0u8, (0u16, 1u8)), (1u8, (0u16, 0u8))]);

    // Only bit 0 varies, so the tile counts these keys and decodes them. Decoding the
    // inner field with its 32-bit storage width would turn every leading 1 into 0.
    let mut counted: Vec<_> = (0..128u8).map(|i| (1u8, (0u16, i & 1))).collect();
    let mut expected = counted.clone();
    expected.sort();
    sort(&mut counted);
    assert_eq!(counted, expected);

    let mut wide = [(u64::MAX, 0u64), (0, u64::MAX)];
    sort(&mut wide);
    assert_eq!(wide, [(0, u64::MAX), (u64::MAX, 0)]);

    type Sixteen = (
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
    );
    let mut sixteen: Vec<Sixteen> = (0..len.min(128))
        .map(|_| {
            let a = next(&mut state).to_le_bytes();
            let b = next(&mut state).to_le_bytes();
            (
                a[0] % 3,
                a[1] % 3,
                a[2],
                a[3],
                a[4],
                a[5],
                a[6],
                a[7],
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                b[5],
                b[6],
                b[7],
            )
        })
        .collect();
    let to_arr = |t: &Sixteen| {
        [
            t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7, t.8, t.9, t.10, t.11, t.12, t.13, t.14, t.15,
        ]
    };
    let mut expected_16: Vec<[u8; 16]> = sixteen.iter().map(to_arr).collect();
    expected_16.sort();
    sort(&mut sixteen);
    assert_eq!(sixteen.iter().map(to_arr).collect::<Vec<_>>(), expected_16);
}

#[test]
#[allow(deprecated)]
fn deprecated_stable_names_forward_to_the_new_names() {
    let input: Vec<(u8, u32)> = (0..200).map(|i| ((i * 7 % 13) as u8, i)).collect();
    let mut expected = input.clone();
    sort_by_key(&mut expected, |x| x.0);
    let mut actual = input.clone();
    tessera_order::stable_sort_by_key(&mut actual, |x| x.0);
    assert_eq!(actual, expected);
    let mut keys: Vec<u32> = input.iter().map(|x| x.1 * 31 % 17).collect();
    let mut expected = keys.clone();
    sort(&mut expected);
    tessera_order::stable_sort(&mut keys);
    assert_eq!(keys, expected);
    #[cfg(feature = "rayon")]
    {
        let mut actual = input.clone();
        tessera_order::par_stable_sort_by_key(&mut actual, |x| x.0);
        let mut expected = input.clone();
        sort_by_key(&mut expected, |x| x.0);
        assert_eq!(actual, expected);
        let mut keys: Vec<u32> = input.iter().map(|x| x.1 * 31 % 17).collect();
        let mut expected = keys.clone();
        sort(&mut expected);
        tessera_order::par_stable_sort(&mut keys);
        assert_eq!(keys, expected);
    }
}

#[test]
fn standard_fixed_width_and_radix_order_keys() {
    use core::{
        net::{Ipv4Addr, Ipv6Addr},
        num::{Saturating, Wrapping},
        sync::atomic::{AtomicU64, AtomicUsize, Ordering},
        time::Duration,
    };
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use tessera_order::{RadixOrder, argsort, select_nth};

    let len = if cfg!(miri) { 81 } else { 8_209 };
    let mut state = 2026;

    // `Ipv4Addr`, `Ipv6Addr`, `Duration`, `Wrapping`, and `Saturating`.
    let v4: Vec<Ipv4Addr> = (0..len)
        .map(|_| Ipv4Addr::from_bits(next(&mut state) as u32))
        .collect();
    check_sort(&v4);

    let v6: Vec<Ipv6Addr> = (0..len)
        .map(|_| {
            Ipv6Addr::from_bits((u128::from(next(&mut state)) << 64) | u128::from(next(&mut state)))
        })
        .collect();
    check_sort(&v6);

    let mut durations: Vec<Duration> = (0..len)
        .map(|_| {
            Duration::new(
                next(&mut state) % 8,
                (next(&mut state) % 1_000_000_000) as u32,
            )
        })
        .collect();
    durations.extend([Duration::ZERO, Duration::new(0, 999_999_999), Duration::MAX]);
    check_sort(&durations);

    let wrapping: Vec<Wrapping<i64>> = (0..len)
        .map(|_| Wrapping(next(&mut state) as i64))
        .collect();
    check_sort(&wrapping);

    let saturating: Vec<Saturating<u32>> = (0..len)
        .map(|_| Saturating(next(&mut state) as u32))
        .collect();
    check_sort(&saturating);

    // `Option<K>` across all four null-ordering combinations (`Reverse` + `Option`),
    // niche-bearing `NonZero`, 104-bit `Option<Duration>`, 128-bit `Option<[u8; 15]>`,
    // and narrow single-window multi-tile slices spanning `None` and `Some(NonZero)`.
    let nullable_nz: Vec<Option<NonZero<i32>>> = (0..len)
        .map(|_| {
            let r = next(&mut state);
            if r.is_multiple_of(5) {
                None
            } else {
                NonZero::new(((r % 19) as i32 - 9).max(1) * if r & 1 == 0 { 1 } else { -1 })
            }
        })
        .collect();
    check_sort(&nullable_nz);
    let asc_nulls_last: Vec<_> = nullable_nz
        .iter()
        .copied()
        .map(|o| Reverse(o.map(Reverse)))
        .collect();
    check_sort(&asc_nulls_last);
    let desc_nulls_first: Vec<_> = nullable_nz
        .iter()
        .copied()
        .map(|o| o.map(Reverse))
        .collect();
    check_sort(&desc_nulls_first);

    let narrow_opt_nz: Vec<Option<NonZero<u8>>> = (0..len)
        .map(|i| match i % 3 {
            0 => None,
            1 => Some(NonZero::new(0x80).unwrap()),
            _ => Some(NonZero::new(0xc0).unwrap()),
        })
        .collect();
    check_sort(&narrow_opt_nz);

    let opt_dur: Vec<(u16, Option<Duration>)> = (0..len)
        .map(|_| {
            let tag = (next(&mut state) % 4) as u16;
            let d = (!next(&mut state).is_multiple_of(4))
                .then(|| Duration::new(next(&mut state) % 3, (next(&mut state) % 1000) as u32));
            (tag, d)
        })
        .collect();
    check_sort(&opt_dur);

    // `Option<Reverse<Inner>>` where `Inner` has unused constant-0 bits (`bool`,
    // `Option<u8>`, `Duration`), plus `Option<f64>` bit-exact NaN / signed-zero fill.
    let opt_rev_bool: Vec<Option<Reverse<bool>>> = (0..len)
        .map(|i| match i % 3 {
            0 => None,
            _ => Some(Reverse(true)),
        })
        .collect();
    check_sort(&opt_rev_bool);

    let opt_rev_opt_u8: Vec<Option<Reverse<Option<u8>>>> = (0..len)
        .map(|i| match i % 3 {
            0 => None,
            _ => Some(Reverse(Some(255u8))),
        })
        .collect();
    check_sort(&opt_rev_opt_u8);

    let opt_rev_dur: Vec<Option<Reverse<Duration>>> = (0..len)
        .map(|i| match i % 4 {
            0 => None,
            1 => Some(Reverse(Duration::ZERO)),
            2 => Some(Reverse(Duration::new(u64::MAX, 0x1fff_ffff))),
            _ => Some(Reverse(Duration::MAX)),
        })
        .collect();
    check_sort(&opt_rev_dur);

    let special_f64: [Option<u64>; 6] = [
        None,
        Some((-0.0f64).to_bits()),
        Some(0.0f64.to_bits()),
        Some(0x7ff8_0000_0000_0001),
        Some(0x7ff8_0000_0000_0002),
        Some(0xfff8_0000_0000_0001),
    ];
    let mut opt_floats: Vec<Option<f64>> = (0..len)
        .map(|i| special_f64[i % special_f64.len()].map(f64::from_bits))
        .collect();
    let mut expected_opt_floats = opt_floats.clone();
    expected_opt_floats.sort_by(|a, b| match (a, b) {
        (None, None) => core::cmp::Ordering::Equal,
        (None, Some(_)) => core::cmp::Ordering::Less,
        (Some(_), None) => core::cmp::Ordering::Greater,
        (Some(x), Some(y)) => x.total_cmp(y),
    });
    sort(&mut opt_floats);
    assert_eq!(
        opt_floats
            .iter()
            .map(|o| o.map(f64::to_bits))
            .collect::<Vec<_>>(),
        expected_opt_floats
            .iter()
            .map(|o| o.map(f64::to_bits))
            .collect::<Vec<_>>()
    );

    // Safe `RadixOrder` on a padded multi-field struct with an unprojected payload
    // field (`seq`), verifying whole-record preservation even on narrow 1-byte ranges.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct EventKey {
        tenant: u32,
        timestamp: i64,
        seq: u32,
    }

    impl RadixOrder for EventKey {
        type Key = (u32, i64);

        #[inline]
        fn radix_key(self) -> Self::Key {
            (self.tenant, self.timestamp)
        }
    }

    let mut narrow_events: Vec<EventKey> = (0..len)
        .map(|seq| EventKey {
            tenant: 7,
            timestamp: 1_000 + (next(&mut state) % 16) as i64,
            seq: seq as u32,
        })
        .collect();
    let mut expected_events = narrow_events.clone();
    expected_events.sort_by_key(|e| (e.tenant, e.timestamp));

    let idx = argsort(&narrow_events);
    assert_eq!(
        idx.iter().map(|&i| narrow_events[i]).collect::<Vec<_>>(),
        expected_events
    );

    let mut sel = narrow_events.clone();
    let mid = len / 2;
    let (before, chosen, after) = select_nth(&mut sel, mid);
    assert_eq!(*chosen, expected_events[mid]);
    before.sort_by_key(|e| (e.tenant, e.timestamp));
    after.sort_by_key(|e| (e.tenant, e.timestamp));
    assert_eq!(before, &expected_events[..mid]);
    assert_eq!(after, &expected_events[mid + 1..]);

    let mut cached_events = narrow_events.clone();
    sort_by_cached_key(&mut cached_events, |&e| Option::Some(Reverse(e)));
    let mut expected_rev_opt = narrow_events.clone();
    expected_rev_opt.sort_by_key(|e| Reverse((e.tenant, e.timestamp)));
    assert_eq!(cached_events, expected_rev_opt);

    sort(&mut narrow_events);
    assert_eq!(narrow_events, expected_events);

    #[cfg(feature = "rayon")]
    {
        let par_len = if cfg!(miri) { len } else { 66_000 };
        let run_in_pool = |f: &mut dyn FnMut()| {
            if cfg!(miri) {
                f();
            } else {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(2)
                    .build()
                    .unwrap()
                    .install(f);
            }
        };

        // Narrow 4-bit window above the 1 MiB parallel root cutoff: verifies
        // `sort_root` never admits `RadixOrder` projections to `try_count_window`.
        let mut par_narrow: Vec<EventKey> = (0..par_len)
            .map(|seq| EventKey {
                tenant: 7,
                timestamp: 1_000 + (next(&mut state) % 16) as i64,
                seq: seq as u32,
            })
            .collect();
        let mut expected_narrow_idx: Vec<usize> = (0..par_len).collect();
        expected_narrow_idx.sort_by_key(|&i| (par_narrow[i].tenant, par_narrow[i].timestamp));
        let expected_narrow: Vec<EventKey> =
            expected_narrow_idx.iter().map(|&i| par_narrow[i]).collect();
        run_in_pool(&mut || {
            assert_eq!(tessera_order::par_argsort(&par_narrow), expected_narrow_idx);
            tessera_order::par_sort(&mut par_narrow);
        });
        assert_eq!(par_narrow, expected_narrow);

        let mut par_events: Vec<Option<EventKey>> = (0..par_len)
            .map(|seq| {
                (!seq.is_multiple_of(7)).then(|| EventKey {
                    tenant: (next(&mut state) % 5) as u32,
                    timestamp: (next(&mut state) % 32) as i64 - 16,
                    seq: seq as u32,
                })
            })
            .collect();
        let mut expected_par_idx: Vec<usize> = (0..par_len).collect();
        expected_par_idx.sort_by_key(|&i| par_events[i].map(|e| (e.tenant, e.timestamp)));
        let expected_par: Vec<Option<EventKey>> =
            expected_par_idx.iter().map(|&i| par_events[i]).collect();
        run_in_pool(&mut || {
            assert_eq!(tessera_order::par_argsort(&par_events), expected_par_idx);
            tessera_order::par_sort(&mut par_events);
        });
        assert_eq!(par_events, expected_par);
    }

    // Adversarial non-deterministic and panicking `RadixOrder`: memory-safe and
    // preserves all input records on unwind.
    #[derive(Clone, Copy, Debug)]
    struct ChaoticKey<'a> {
        id: usize,
        tick: &'a AtomicU64,
        panic_at: Option<usize>,
        calls: &'a AtomicUsize,
    }

    impl RadixOrder for ChaoticKey<'_> {
        type Key = u64;

        fn radix_key(self) -> u64 {
            let n = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
            if self.panic_at == Some(n) {
                panic!("chaotic radix_key unwind");
            }
            self.tick
                .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed)
        }
    }

    let adv_len = if cfg!(miri) { 65 } else { 4_097 };
    let tick = AtomicU64::new(1);
    let calls = AtomicUsize::new(0);
    let mut chaotic: Vec<_> = (0..adv_len)
        .map(|id| ChaoticKey {
            id,
            tick: &tick,
            panic_at: None,
            calls: &calls,
        })
        .collect();
    let _ = catch_unwind(AssertUnwindSafe(|| sort(&mut chaotic)));
    let mut ids: Vec<_> = chaotic.iter().map(|c| c.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, (0..adv_len).collect::<Vec<_>>());

    for panic_step in [1usize, 17, adv_len / 2 + 3] {
        let tick = AtomicU64::new(7);
        let calls = AtomicUsize::new(0);
        let mut unwinding: Vec<_> = (0..adv_len)
            .map(|id| ChaoticKey {
                id,
                tick: &tick,
                panic_at: Some(panic_step),
                calls: &calls,
            })
            .collect();
        assert!(catch_unwind(AssertUnwindSafe(|| sort(&mut unwinding))).is_err());
        let mut ids: Vec<_> = unwinding.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..adv_len).collect::<Vec<_>>());
    }

    // ZST `RadixOrder` and `#[fundamental]` shared-reference `impl RadixOrder for &T`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct UnitKey;
    impl RadixOrder for UnitKey {
        type Key = bool;
        fn radix_key(self) -> bool {
            false
        }
    }
    let mut units = [UnitKey; 65];
    sort(&mut units);
    assert_eq!(units, [UnitKey; 65]);

    #[derive(Debug, PartialEq, Eq)]
    struct NonCopyRecord {
        key: i32,
        label: String,
    }
    impl RadixOrder for &NonCopyRecord {
        type Key = i32;
        fn radix_key(self) -> i32 {
            self.key
        }
    }
    let backing: Vec<_> = (0..65)
        .map(|i| NonCopyRecord {
            key: ((i * 17) % 7) - 3,
            label: format!("r{i}"),
        })
        .collect();
    let mut refs: Vec<&NonCopyRecord> = backing.iter().collect();
    let mut expected_refs = refs.clone();
    expected_refs.sort_by_key(|r| r.key);
    sort(&mut refs);
    assert_eq!(refs, expected_refs);
}
