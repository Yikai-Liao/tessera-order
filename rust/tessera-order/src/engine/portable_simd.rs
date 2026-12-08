// SPDX-License-Identifier: BSD-2-Clause

//! Vector scans, prefix sums and odd-even MSD finishing via `fearless_simd`.

use super::key::{CountFn, Direct, DirectKeys, RadixKey, Unsigned};
use crate::engine::order;
use fearless_simd::prelude::*;
use fearless_simd::{Level, Simd, dispatch, u8x16, u16x8};

pub(crate) const SIMD_MIN: usize = 64;
pub(crate) const SIMD_PAIR_MIN: usize = 32;
const PEEL: usize = 4;
const MSD_STREAMS: usize = 4;

#[doc(hidden)]
pub trait SimdKey: Copy {
    const SIMD: bool = false;
    type Vec<S: Simd>: SimdInt<S>;
    fn splat_encoded<S: Simd>(_simd: S, _v: Option<Self>) -> Self::Vec<S> {
        unreachable!()
    }
    fn load_encoded<S: Simd>(_simd: S, _slice: &[Self]) -> Self::Vec<S> {
        unreachable!()
    }
    fn store_decoded<S: Simd>(_vec: Self::Vec<S>, _slice: &mut [Self]) {
        unreachable!()
    }
}

pub(crate) const fn direct_keys<K: RadixKey>(count: Option<CountFn<K>>) -> DirectKeys<K> {
    macro_rules! opt {
        ($f:expr) => {
            if K::SIMD { Some($f) } else { None }
        };
    }
    DirectKeys {
        shift: 0,
        count,
        msd: opt!(finish_msd::<K>),
        inv: opt!(first_inversion::<K>),
        ins: opt!(insertion_sort_simd::<K>),
        bits: opt!(scan_bits::<K>),
        desc: opt!(confirm_descending_simd::<K>),
    }
}

pub(crate) const fn word_keys() -> DirectKeys<usize> {
    DirectKeys {
        bits: None,
        desc: None,
        ..direct_keys::<usize>(None)
    }
}

#[inline(always)]
fn msd_supported<S: Simd, K: SimdKey>(simd: S) -> bool {
    K::SIMD && !simd.level().is_fallback() && K::Vec::<S>::LEN >= 8
}

#[inline]
pub(crate) fn finish_msd<K: RadixKey>(keys: &mut [K], largest: usize) -> bool {
    keys.len() >= SIMD_MIN
        && if largest == 0 {
            can_finish_msd::<K>()
        } else {
            finish_msd_simd(keys, largest)
        }
}

#[inline(never)]
fn can_finish_msd<K: RadixKey>() -> bool {
    dispatch!(Level::new(), simd => msd_supported::<_, K>(simd))
}

#[inline(never)]
fn finish_msd_simd<K: RadixKey>(keys: &mut [K], largest: usize) -> bool {
    dispatch!(Level::new(), simd => finish_msd_with(simd, keys, largest))
}

#[inline(always)]
fn finish_msd_with<S: Simd, K: RadixKey>(simd: S, keys: &mut [K], largest: usize) -> bool {
    let (w, len) = (K::Vec::<S>::LEN, keys.len());
    if !msd_supported::<S, K>(simd) || len < 2 * w || largest > w + 1 {
        return false;
    }
    if largest <= 1 {
        return true;
    }
    let max_v = K::splat_encoded(simd, None);
    let lane0 = K::Vec::<S>::from_fn(simd, |i| <K::Vec<S> as SimdBase<S>>::Element::from(i == 0))
        .simd_ne(<K::Vec<S> as SimdBase<S>>::Element::from(false));
    macro_rules! sort_pair {
        ($a:expr, $b:expr) => {{
            let (mut even, mut odd) = ($a).deinterleave($b);
            for _ in 0..largest / 2 {
                let (e, o) = (even.min(odd), even.max(odd));
                let e_next = e.slide::<1>(max_v);
                odd = o.min(e_next);
                even = lane0.select(e, o.max(e_next).rotate_elements_right::<1>());
            }
            if largest & 1 != 0 {
                (even, odd) = (even.min(odd), even.max(odd));
            }
            even.interleave(odd)
        }};
    }
    macro_rules! repair {
        ($win:expr) => {{
            let win = $win;
            let (lo, hi) = sort_pair!(
                K::load_encoded(simd, &win[..w]),
                K::load_encoded(simd, &win[w..2 * w])
            );
            K::store_decoded::<S>(lo, &mut win[..w]);
            K::store_decoded::<S>(hi, &mut win[w..2 * w]);
        }};
    }
    let mut pos = 0;
    if len >= 2 * MSD_STREAMS * w {
        let seg = (len / (MSD_STREAMS * w)) * w;
        let mut carry = [max_v; MSD_STREAMS];
        for (i, slot) in carry.iter_mut().enumerate() {
            *slot = K::load_encoded(simd, &keys[i * seg..i * seg + w]);
        }
        for off in (w..seg).step_by(w) {
            for (i, slot) in carry.iter_mut().enumerate() {
                let s = i * seg + off;
                let (lo, hi) = sort_pair!(*slot, K::load_encoded(simd, &keys[s..s + w]));
                K::store_decoded::<S>(lo, &mut keys[s - w..s]);
                *slot = hi;
            }
        }
        for (i, &slot) in carry.iter().enumerate() {
            K::store_decoded::<S>(slot, &mut keys[(i + 1) * seg - w..(i + 1) * seg]);
        }
        for i in 1..MSD_STREAMS {
            repair!(&mut keys[i * seg - w..i * seg + w]);
        }
        pos = MSD_STREAMS * seg;
    }
    if pos < len {
        let mut p = pos.saturating_sub(w);
        while p + 2 * w <= len {
            repair!(&mut keys[p..p + 2 * w]);
            p += w;
        }
        if p + w != len {
            repair!(&mut keys[len - 2 * w..len]);
        }
    }
    true
}

#[inline(never)]
pub(crate) fn insertion_sort_simd<K: RadixKey>(keys: &mut [K], budget: usize) -> Option<usize> {
    dispatch!(Level::new(), simd => order::insertion_loop(keys, budget, &mut Direct, |v, _| scan_pairs::<false, _, _>(simd, v, SIMD_MIN)))
}

const SCAN_MASKS: [[u8; 16]; 4] = [
    *b"\xff\xff\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d",
    *b"\xff\xff\xff\xff\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b",
    *b"\xff\xff\xff\xff\xff\xff\xff\xff\x00\x01\x02\x03\x04\x05\x06\x07",
    *b"\x0e\x0f\x0e\x0f\x0e\x0f\x0e\x0f\x0e\x0f\x0e\x0f\x0e\x0f\x0e\x0f",
];

pub(crate) fn prefix_sum(counts: &mut [u16]) -> u16 {
    dispatch!(Level::new(), simd => prefix_sum_with(simd, counts))
}

#[inline(always)]
fn prefix_sum_with<S: Simd>(simd: S, counts: &mut [u16]) -> u16 {
    let [s1, s2, s4, last] = SCAN_MASKS.map(|a| u8x16::<S>::from_slice(simd, &a));
    let (mut carry, mut max_vec) = (u16x8::<S>::splat(simd, 0), u16x8::<S>::splat(simd, 0));
    let (chunks, rem) = counts.as_chunks_mut::<8>();
    for chunk in chunks {
        let raw = u16x8::<S>::from_slice(simd, chunk);
        max_vec = max_vec.max(raw);
        let mut scan = raw + raw.swizzle_dyn_precise(s1);
        scan = scan + scan.swizzle_dyn_precise(s2);
        scan = scan + scan.swizzle_dyn_precise(s4);
        (scan.swizzle_dyn_precise(s1) + carry).store_slice(chunk);
        carry += scan.swizzle_dyn_precise(last);
    }
    let (mut largest, mut offset) = (max_vec.reduce_max(), carry.to_array()[0]);
    for slot in rem {
        let c = *slot;
        (largest, *slot, offset) = (largest.max(c), offset, offset.wrapping_add(c));
    }
    largest
}

#[inline(never)]
pub(crate) fn confirm_descending_simd<K: RadixKey>(values: &[K], strict: bool) -> Option<bool> {
    // SAFETY: `Reverse<K>` is `#[repr(transparent)]` over `K`.
    let rev = unsafe {
        core::slice::from_raw_parts(
            values.as_ptr().cast::<core::cmp::Reverse<K>>(),
            values.len(),
        )
    };
    dispatch!(Level::new(), simd => {
        if !strict { return scan_pairs::<false, _, _>(simd, rev, SIMD_PAIR_MIN).is_none().then_some(false); }
        match scan_pairs::<true, _, _>(simd, rev, SIMD_PAIR_MIN) {
            None => Some(true),
            Some(i) if values[i].encode() < values[i + 1].encode() => None,
            Some(i) => scan_pairs::<false, _, _>(simd, &rev[i + 1..], SIMD_PAIR_MIN).is_none().then_some(false),
        }
    })
}

#[inline(never)]
pub(crate) fn scan_bits<K: RadixKey>(values: &[K], candidate: u128, any: bool) -> u128 {
    dispatch!(Level::new(), simd => if any { scan_bits_with::<true, _, K>(simd, values, candidate) } else { scan_bits_with::<false, _, K>(simd, values, candidate) })
}

#[inline(always)]
fn scan_bits_with<const ANY: bool, S: Simd, K: RadixKey>(
    simd: S,
    values: &[K],
    candidate: u128,
) -> u128 {
    let lanes = K::Vec::<S>::LEN;
    let anchor = K::splat_encoded(simd, Some(values[0]));
    let (first, w) = (values[0].encode().to_u128(), size_of::<K>());
    let zero = K::Vec::<S>::splat(simd, false.into());
    let mut acc = zero;
    let (mut tail, mut idx, mut batch) = (0u128, 1, (4 * lanes).max(64));
    loop {
        let end = (idx + batch).min(values.len());
        while idx + 4 * lanes <= end {
            let b = &values[idx..idx + 4 * lanes];
            acc |= ((K::load_encoded(simd, &b[..lanes]) ^ anchor)
                | (K::load_encoded(simd, &b[lanes..2 * lanes]) ^ anchor))
                | ((K::load_encoded(simd, &b[2 * lanes..3 * lanes]) ^ anchor)
                    | (K::load_encoded(simd, &b[3 * lanes..]) ^ anchor));
            idx += 4 * lanes;
        }
        for v in &values[idx..end] {
            tail |= v.encode().to_u128() ^ first;
        }
        idx = end;
        let mut seen = tail;
        if acc.simd_ne(zero).to_bitmask() != 0 {
            for lane in acc.to_bytes().as_slice().chunks_exact(w) {
                let mut b = [0u8; 16];
                b[if cfg!(target_endian = "little") {
                    0..w
                } else {
                    16 - w..16
                }]
                .copy_from_slice(lane);
                seen |= u128::from_ne_bytes(b);
            }
        }
        seen &= candidate;
        if idx == values.len() || (ANY && seen != 0) || seen == candidate {
            return seen;
        }
        batch = batch.saturating_mul(2);
    }
}

#[inline(never)]
pub(crate) fn first_inversion<K: RadixKey>(values: &[K]) -> Option<usize> {
    dispatch!(Level::new(), simd => scan_pairs::<false, _, _>(simd, values, SIMD_PAIR_MIN))
}

#[inline(always)]
fn first_bad_scalar<const OR_EQUAL: bool, K: RadixKey>(values: &[K]) -> Option<usize> {
    let mut prev = values.first()?.encode();
    values[1..].iter().position(|v| {
        let cur = v.encode();
        let bad = if OR_EQUAL { prev >= cur } else { prev > cur };
        prev = cur;
        bad
    })
}

#[inline(always)]
fn scan_pairs<const OR_EQUAL: bool, S: Simd, K: RadixKey>(
    s: S,
    values: &[K],
    min: usize,
) -> Option<usize> {
    let (lanes, mut base, simd) = (K::Vec::<S>::LEN, 0, s);
    if K::SIMD && values.len() >= min.max(PEEL + 1) && lanes > 1 {
        if let Some(i) = first_bad_scalar::<OR_EQUAL, K>(&values[..=PEEL]) {
            return Some(i);
        }
        let rest = &values[PEEL..];
        let (pairs, block_len, mut index) = (rest.len().saturating_sub(1), 4 * lanes, 0);
        macro_rules! bad {
            ($src:expr, $o:expr) => {{
                let l = K::load_encoded(simd, &$src[$o..$o + lanes]);
                let r = K::load_encoded(simd, &$src[$o + 1..=$o + lanes]);
                if OR_EQUAL { l.simd_ge(r) } else { l.simd_gt(r) }
            }};
        }
        while index + block_len <= pairs {
            let b = &rest[index..=index + block_len];
            let (m0, m1, m2, m3) = (
                bad!(b, 0),
                bad!(b, lanes),
                bad!(b, 2 * lanes),
                bad!(b, 3 * lanes),
            );
            if ((m0 | m1) | (m2 | m3)).to_bitmask() != 0 {
                for (v, m) in [m0, m1, m2, m3].into_iter().enumerate() {
                    let bits = m.to_bitmask();
                    if bits != 0 {
                        return Some(PEEL + index + v * lanes + bits.trailing_zeros() as usize);
                    }
                }
            }
            index += block_len;
        }
        while index + lanes <= pairs {
            let bits = bad!(rest, index).to_bitmask();
            if bits != 0 {
                return Some(PEEL + index + bits.trailing_zeros() as usize);
            }
            index += lanes;
        }
        base = PEEL + index;
    }
    first_bad_scalar::<OR_EQUAL, K>(&values[base..]).map(|i| base + i)
}

#[cfg(target_pointer_width = "64")]
type PtrU = u64;
#[cfg(target_pointer_width = "64")]
type PtrI = i64;
#[cfg(target_pointer_width = "32")]
type PtrU = u32;
#[cfg(target_pointer_width = "32")]
type PtrI = i32;

macro_rules! simd_keys {
    (int: $($ty:ty),+; ptr: $(($ptr:ty, $fixed:ty)),+; flt: $(($f:ty, $u:ty)),+) => {
        $( impl SimdKey for $ty {
            const SIMD: bool = true;
            type Vec<S: Simd> = <Self as SimdIntElement>::Native<S>;
            #[inline(always)] fn splat_encoded<S: Simd>(simd: S, v: Option<Self>) -> Self::Vec<S> { Self::Vec::<S>::splat(simd, v.unwrap_or(Self::MAX)) }
            #[inline(always)] fn load_encoded<S: Simd>(simd: S, s: &[Self]) -> Self::Vec<S> { Self::Vec::<S>::from_slice(simd, s) }
            #[inline(always)] fn store_decoded<S: Simd>(v: Self::Vec<S>, s: &mut [Self]) { v.store_slice(s); }
        } )+
        $( impl SimdKey for $ptr {
            const SIMD: bool = true;
            type Vec<S: Simd> = <$fixed as SimdKey>::Vec<S>;
            #[inline(always)] fn splat_encoded<S: Simd>(simd: S, v: Option<Self>) -> Self::Vec<S> { <$fixed as SimdKey>::splat_encoded(simd, v.map(|x| x as $fixed)) }
            // SAFETY: pointer-sized integers share `$fixed`'s exact layout and validity.
            #[inline(always)] fn load_encoded<S: Simd>(simd: S, s: &[Self]) -> Self::Vec<S> { <$fixed as SimdKey>::load_encoded(simd, unsafe { core::slice::from_raw_parts(s.as_ptr().cast(), s.len()) }) }
            // SAFETY: pointer-sized integers share `$fixed`'s exact layout and validity.
            #[inline(always)] fn store_decoded<S: Simd>(v: Self::Vec<S>, s: &mut [Self]) { <$fixed as SimdKey>::store_decoded::<S>(v, unsafe { core::slice::from_raw_parts_mut(s.as_mut_ptr().cast(), s.len()) }); }
        } )+
        $( impl SimdKey for $f {
            const SIMD: bool = true;
            type Vec<S: Simd> = <<Self as SimdFloatElement>::Native<S> as SimdFloat<S>>::Bits;
            #[inline(always)] fn splat_encoded<S: Simd>(simd: S, v: Option<Self>) -> Self::Vec<S> { Self::Vec::<S>::splat(simd, v.map_or(<$u>::MAX, RadixKey::encode)) }
            #[inline(always)] fn load_encoded<S: Simd>(simd: S, s: &[Self]) -> Self::Vec<S> {
                let (sign, zero): (Self::Vec<S>, Self::Vec<S>) = (((1 as $u) << (<$u>::BITS - 1)).simd_into(simd), (0 as $u).simd_into(simd));
                let bits = <Self as SimdFloatElement>::Native::<S>::from_slice(simd, s).to_bits();
                bits ^ ((zero - (bits >> (<$u>::BITS - 1))) | sign)
            }
            #[inline(always)] fn store_decoded<S: Simd>(v: Self::Vec<S>, s: &mut [Self]) {
                let simd = v.token();
                let (sign, one): (Self::Vec<S>, Self::Vec<S>) = (((1 as $u) << (<$u>::BITS - 1)).simd_into(simd), (1 as $u).simd_into(simd));
                <Self as SimdFloatElement>::Native::<S>::from_bits(v ^ (((v >> (<$u>::BITS - 1)) - one) | sign)).store_slice(s);
            }
        } )+
    };
}
simd_keys!(int: u8, u16, u32, u64, i8, i16, i32, i64; ptr: (usize, PtrU), (isize, PtrI); flt: (f32, u32), (f64, u64));

impl<const N: usize> SimdKey for [u8; N] {
    type Vec<S: Simd> = S::u64s;
}
impl<K: RadixKey> SimdKey for core::cmp::Reverse<K> {
    const SIMD: bool = K::SIMD;
    type Vec<S: Simd> = K::Vec<S>;
    #[inline(always)]
    fn splat_encoded<S: Simd>(simd: S, v: Option<Self>) -> Self::Vec<S> {
        v.map_or_else(
            || K::splat_encoded(simd, None),
            |x| !K::splat_encoded(simd, Some(x.0)),
        )
    }
    #[inline(always)]
    fn load_encoded<S: Simd>(simd: S, s: &[Self]) -> Self::Vec<S> {
        // SAFETY: `Reverse<K>` is `#[repr(transparent)]` over `K`.
        !K::load_encoded(simd, unsafe {
            core::slice::from_raw_parts(s.as_ptr().cast(), s.len())
        })
    }
    #[inline(always)]
    fn store_decoded<S: Simd>(v: Self::Vec<S>, s: &mut [Self]) {
        // SAFETY: `Reverse<K>` is `#[repr(transparent)]` over `K`.
        K::store_decoded::<S>(!v, unsafe {
            core::slice::from_raw_parts_mut(s.as_mut_ptr().cast(), s.len())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scan_varying_bits<K: RadixKey>(v: &[K], c: u128) -> u128 {
        order::scan_varying_bits(v, c, &mut Direct)
    }
    fn confirm_equal<K: RadixKey>(v: &[K], a: K::Encoded) -> bool {
        order::confirm_equal(v, &mut Direct, a)
    }
    fn confirm_ascending<K: RadixKey>(v: &[K], p: K::Encoded) -> bool {
        order::confirm_ascending(v, &mut Direct, p)
    }
    fn confirm_descending<K: RadixKey>(v: &[K], p: K::Encoded, s: bool) -> Option<bool> {
        order::confirm_descending(v, &mut Direct, p, s)
    }
    fn finish_insertion<K: RadixKey>(v: &mut [K]) {
        order::finish_insertion(v, &mut Direct);
    }
    fn insertion_sort<K: RadixKey>(v: &mut [K], b: usize) -> Option<usize> {
        order::insertion_sort(v, b, &mut Direct)
    }

    fn test_levels() -> Vec<Level> {
        if cfg!(miri) {
            vec![Level::baseline()]
        } else {
            vec![Level::baseline(), Level::new()]
        }
    }

    fn check_sorted_scans<K: RadixKey>(mut values: Vec<K>) {
        if !values.is_empty() {
            let full = K::VARYING_MASK;
            let expected = crate::engine::order::scan_varying_bits(
                &values,
                full,
                &mut super::super::key::ByKey(|k: &K| *k),
            );
            assert_eq!(scan_varying_bits(&values, full), expected);
            assert_eq!(confirm_equal(&values, values[0].encode()), expected == 0);
        }
        let mut desc = values.clone();
        desc.reverse();
        if let Some(df) = desc.first() {
            let tied = desc.windows(2).any(|w| w[0].encode() == w[1].encode());
            assert_eq!(
                confirm_descending(&desc[1..], df.encode(), true),
                Some(!tied)
            );
            assert_eq!(
                confirm_descending(&desc[1..], df.encode(), false),
                Some(false)
            );
        }
        if let Some(first) = values.first() {
            assert!(confirm_ascending(&values, first.encode()));
            if let Some(larger) = values.iter().find(|value| value.encode() > first.encode()) {
                assert!(!confirm_ascending(&values, larger.encode()));
            }
        }
        for level in msd_levels() {
            let (w, supported) = msd_info::<K>(level);
            let mut partitioned = values.clone();
            for bucket in partitioned.chunks_mut(w + 1) {
                bucket.reverse();
            }
            check_msd(
                level,
                partitioned,
                w + 1,
                supported && values.len() >= 2 * w,
            );
        }
        for level in test_levels() {
            assert_eq!(
                dispatch!(level, simd => scan_pairs::<false, _, _>(simd, &values, SIMD_PAIR_MIN)),
                None
            );
            assert_eq!(first_inversion(&values), None);
            for index in 0..values.len().saturating_sub(1) {
                if cfg!(miri)
                    && ![0, 3, 4, 35, 36, 67, 68, values.len().saturating_sub(2)].contains(&index)
                {
                    continue;
                }
                if values[index].encode() == values[index + 1].encode() {
                    continue;
                }
                values.swap(index, index + 1);
                assert_eq!(
                    dispatch!(level, simd => scan_pairs::<false, _, _>(simd, &values, SIMD_PAIR_MIN)),
                    Some(index),
                    "level={level:?} len={} index={index}",
                    values.len()
                );
                assert_eq!(first_inversion(&values), Some(index));
                if !cfg!(miri) || index == 4 {
                    assert!(!confirm_ascending(&values, values[0].encode()));
                }
                values.swap(index, index + 1);
            }
        }
    }

    #[test]
    fn integer_scans() {
        let lengths: &[usize] = if cfg!(miri) {
            &[0, 1, 71]
        } else {
            &[0, 1, 2, 31, 63, 64, 65, 97, 129, 265]
        };
        macro_rules! check {
            ($($ty:ty),*) => {$(
                for &length in lengths {
                    let mut seed = 17u64;
                    let mut values: Vec<$ty> = (0..length).map(|_| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        seed as $ty
                    }).collect();
                    values.sort();
                    check_sorted_scans(values.clone());
                    check_sorted_scans(
                        values.iter().rev().copied().map(core::cmp::Reverse).collect(),
                    );
                    if !cfg!(miri) {
                        check_sorted_scans(
                            values
                                .into_iter()
                                .map(|key| core::cmp::Reverse(core::cmp::Reverse(key)))
                                .collect(),
                        );
                    }
                }
            )*};
        }
        if cfg!(miri) {
            check!(u8, u16, u32, u64, u128, usize, i8, i64, isize);
        } else {
            check!(
                u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
            );
        }
    }

    #[test]
    fn pointer_sized_lanes_match_fixed_width() {
        #[cfg(target_pointer_width = "64")]
        type FixedU = u64;
        #[cfg(target_pointer_width = "64")]
        type FixedI = i64;
        #[cfg(target_pointer_width = "32")]
        type FixedU = u32;
        #[cfg(target_pointer_width = "32")]
        type FixedI = i32;
        #[cfg(target_pointer_width = "16")]
        type FixedU = u16;
        #[cfg(target_pointer_width = "16")]
        type FixedI = i16;

        #[cfg(any(
            target_pointer_width = "16",
            target_pointer_width = "32",
            target_pointer_width = "64"
        ))]
        {
            fn lanes<S: Simd, K: SimdKey>(_: S) -> usize {
                if K::SIMD { K::Vec::<S>::LEN } else { 1 }
            }
            for level in test_levels() {
                dispatch!(level, simd => {
                    let (u, i) = (lanes::<_, FixedU>(simd), lanes::<_, FixedI>(simd));
                    assert_eq!(lanes::<_, usize>(simd), u);
                    assert_eq!(lanes::<_, isize>(simd), i);
                    assert_eq!(lanes::<_, core::cmp::Reverse<usize>>(simd), u);
                    assert_eq!(lanes::<_, core::cmp::Reverse<isize>>(simd), i);
                });
            }
        }
    }

    #[test]
    fn float_scans() {
        let lengths: &[usize] = if cfg!(miri) {
            &[0, 1, 65]
        } else {
            &[0, 1, 2, 31, 63, 64, 65, 97, 129, 265]
        };
        macro_rules! check {
            ($f:ty, $u:ty) => {{
                for &length in lengths {
                    let mut seed = 91u64;
                    let mut values: Vec<$f> = (0..length)
                        .map(|_| {
                            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                            <$f>::from_bits(seed as $u)
                        })
                        .collect();
                    values.extend([
                        -<$f>::NAN,
                        <$f>::NEG_INFINITY,
                        -1.0,
                        -0.0,
                        0.0,
                        <$f>::from_bits(1),
                        1.0,
                        <$f>::INFINITY,
                        <$f>::NAN,
                    ]);
                    values.sort_by(<$f>::total_cmp);
                    check_sorted_scans(values.clone());
                    check_sorted_scans(
                        values
                            .iter()
                            .rev()
                            .copied()
                            .map(core::cmp::Reverse)
                            .collect(),
                    );
                    if !cfg!(miri) {
                        check_sorted_scans(
                            values
                                .into_iter()
                                .map(|key| core::cmp::Reverse(core::cmp::Reverse(key)))
                                .collect(),
                        );
                    }
                }
            }};
        }
        check!(f32, u32);
        check!(f64, u64);
    }

    #[test]
    fn earliest_of_multiple_inversions() {
        for level in test_levels() {
            for (first, later) in [
                (4, 12),
                (5, 8),
                (7, 12),
                (7, 33),
                (31, 65),
                (35, 67),
                (67, 95),
            ] {
                let mut keys: Vec<u64> = (0..129).collect();
                keys.swap(first, first + 1);
                keys.swap(later, later + 1);
                assert_eq!(
                    dispatch!(level, simd => scan_pairs::<false, _, _>(simd, &keys, SIMD_PAIR_MIN)),
                    Some(first),
                    "level={level:?} first={first} later={later}"
                );
                let keys: Vec<_> = keys
                    .into_iter()
                    .map(|key| core::cmp::Reverse(!key))
                    .collect();
                assert_eq!(
                    dispatch!(level, simd => scan_pairs::<false, _, _>(simd, &keys, SIMD_PAIR_MIN)),
                    Some(first)
                );
            }
        }
    }

    #[test]
    fn prefix_sums() {
        for length in [0, 1, 7, 8, 9, 15, 16, 17, 31, 32, 257, 16384] {
            if cfg!(miri) && length > 257 {
                continue;
            }
            for shape in 0..4 {
                let counts: Vec<u16> = (0..length)
                    .map(|index| match shape {
                        0 => 0,
                        1 => {
                            if index == length / 2 {
                                u16::MAX
                            } else {
                                0
                            }
                        }
                        2 => {
                            if index + 1 == length {
                                u16::MAX
                            } else {
                                0
                            }
                        }
                        _ => ((index * 37 + 11) % 4) as u16,
                    })
                    .collect();
                let expected_max = counts.iter().copied().max().unwrap_or(0);
                let mut total = 0u32;
                let expected: Vec<u16> = counts
                    .iter()
                    .map(|&count| {
                        let start = total;
                        total += u32::from(count);
                        assert!(total <= u32::from(u16::MAX));
                        start as u16
                    })
                    .collect();
                for level in test_levels() {
                    let mut actual = counts.clone();
                    let largest = dispatch!(level, simd => prefix_sum_with(simd, &mut actual));
                    assert_eq!(
                        actual, expected,
                        "level={level:?} len={length} shape={shape}"
                    );
                    assert_eq!(
                        largest, expected_max,
                        "largest mismatch: level={level:?} len={length} shape={shape}"
                    );
                }
            }
        }
    }

    #[test]
    fn insertion_encodings() {
        use crate::engine::key::ByKey;

        fn check<K: RadixKey>(keys: Vec<K>)
        where
            K::Encoded: core::fmt::Debug,
        {
            let encoded = |keys: &[K]| keys.iter().copied().map(K::encode).collect::<Vec<_>>();
            for budget in [0, 10, usize::MAX] {
                let mut direct = keys.clone();
                let mut scalar = keys.clone();
                assert_eq!(
                    insertion_sort(&mut direct, budget),
                    order::insertion_sort(&mut scalar, budget, &mut ByKey(|key: &K| *key)),
                );
                assert_eq!(encoded(&direct), encoded(&scalar));
            }
            let mut expected = encoded(&keys);
            expected.sort_unstable();
            let mut finished = keys;
            finish_insertion(&mut finished);
            assert_eq!(encoded(&finished), expected);
        }

        // Cross the dispatch threshold with repeated keys and exact float bits,
        // including both NaN signs and signed zeros. Partial passes must agree
        // with callback extraction as well as complete insertion finishing.
        for length in [63, 64, 65, 97] {
            let bits = [
                0,
                1 << 63,
                u64::MAX,
                0x7ff8_0000_0000_0001,
                1,
                0xfff0_0000_0000_0000,
            ];
            let keys: Vec<_> = (0..length)
                .map(|index| f64::from_bits(bits[(index * 5) % bits.len()]))
                .collect();
            check(keys.clone());
            check(keys.into_iter().map(core::cmp::Reverse).collect());
            check(
                (0..length)
                    .map(|index| ((index % 7) as u128) << 80)
                    .collect(),
            );
        }
    }

    #[test]
    fn insertion_budget() {
        for length in [0u32, 1, 48, 63, 64, 65, if cfg!(miri) { 97 } else { 500 }] {
            let mut keys: Vec<_> = (0..length).map(|index| (index * 37) % length).collect();
            let mut expected = keys.clone();
            expected.sort_unstable();
            finish_insertion(&mut keys);
            assert_eq!(keys, expected);

            for budget in [0, 10, usize::MAX] {
                let mut keys: Vec<_> = (0..length).rev().collect();
                let swaps = length as usize * length.saturating_sub(1) as usize / 2;
                assert_eq!(
                    insertion_sort(&mut keys, budget),
                    (swaps <= budget).then_some(swaps),
                );
                keys.sort_unstable();
                assert_eq!(keys, (0..length).collect::<Vec<_>>());
            }
        }
    }

    fn msd_levels() -> Vec<Level> {
        let levels = vec![Level::baseline(), Level::new()];
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let levels = levels
            .into_iter()
            .chain(Level::new().as_avx2().map(Level::Avx2))
            .collect();
        levels
    }

    fn msd_info<K: SimdKey>(level: Level) -> (usize, bool) {
        dispatch!(level, simd => {
            fn info<S: Simd, K: SimdKey>(simd: S) -> (usize, bool) {
                (if K::SIMD { K::Vec::<S>::LEN } else { 1 }, msd_supported::<S, K>(simd))
            }
            info::<_, K>(simd)
        })
    }

    fn check_msd<K: RadixKey>(level: Level, mut keys: Vec<K>, largest: usize, eligible: bool) {
        use crate::engine::key::Unsigned;
        let encoded = |keys: &[K]| {
            keys.iter()
                .map(|k| k.encode().to_u128())
                .collect::<Vec<_>>()
        };
        let mut expected = encoded(&keys);
        if eligible {
            expected.sort();
        }
        assert_eq!(
            dispatch!(level, simd => finish_msd_with(simd, &mut keys, largest)),
            eligible,
            "level={level:?} len={} largest={largest}",
            keys.len()
        );
        // Scalar encoding is bijective, including NaN payloads and signed zeros.
        assert_eq!(encoded(&keys), expected);
    }

    #[test]
    fn finish_msd_boundaries() {
        // Window geometry is independent of encoding; the scan fixtures above
        // exercise the individual encodings. Keep ordinary and wide lane counts.
        fn check<K: RadixKey>(make: impl Fn(usize) -> K) {
            for level in msd_levels() {
                let (w, supported) = msd_info::<K>(level);
                let lengths: &[usize] = if cfg!(miri) {
                    &[0, 2 * w - 1, 2 * w, 8 * w + 1, 10 * w + 3]
                } else {
                    &[
                        0,
                        2 * w - 1,
                        2 * w,
                        2 * w + 1,
                        8 * w - 1,
                        8 * w,
                        8 * w + 1,
                        9 * w,
                        9 * w + 3,
                        10 * w + 3,
                    ]
                };
                let bucket_caps: &[usize] = if cfg!(miri) {
                    &[1, w, w + 1, w + 2]
                } else {
                    &[1, 2, w, w + 1, w + 2]
                };
                for &len in lengths {
                    for &largest in bucket_caps {
                        let mut keys: Vec<K> = (0..len).map(&make).collect();
                        for bucket in keys.chunks_mut(largest) {
                            bucket.reverse();
                        }
                        check_msd(
                            level,
                            keys,
                            largest,
                            supported && len >= 2 * w && largest <= w + 1,
                        );
                    }
                }
                if supported {
                    let len = 10 * w + 3;
                    let seg = (len / (4 * w)) * w;
                    // A worst-case (w + 1)-record bucket crosses every stream
                    // seam and tail boundary, at both starting parities.
                    for seam in [seg, 2 * seg, 3 * seg, 4 * seg, 4 * seg + w, len - w] {
                        for parity in [0, 1] {
                            let start = seam.saturating_sub(w / 2 + parity);
                            let mut keys: Vec<K> = (0..len).map(&make).collect();
                            keys[start..(start + w + 1).min(len)].reverse();
                            check_msd(level, keys, w + 1, true);
                        }
                    }
                    // Mixed-size tail: `[4*seg + 2 .. 4*seg + w + 1)` lies
                    // outside both the seam repair `[4*seg - w .. 4*seg + w)`
                    // and the shifted end `[len - 2*w .. len)`, so only the
                    // interior aligned tail window `[4*seg .. 4*seg + 2*w)`
                    // covers the whole reversed bucket.
                    let mut mixed: Vec<K> = (0..len).map(&make).collect();
                    mixed[..w + 1].reverse();
                    mixed[4 * seg + 2..4 * seg + w + 1].reverse();
                    check_msd(level, mixed, w + 1, true);
                }
            }
        }
        check(|i| i as u32);
        check(|i| (i / 8) as u8);
        let mut short = [2u32; SIMD_MIN - 1];
        assert!(!finish_msd(&mut short, 2));
        assert_eq!(short, [2u32; SIMD_MIN - 1]);
        let mut wide = [3u128; SIMD_MIN];
        assert!(!finish_msd(&mut wide, 2));
        assert_eq!(wide, [3u128; SIMD_MIN]);
    }
}
