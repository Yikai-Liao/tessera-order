// SPDX-License-Identifier: BSD-2-Clause

//! Key encoding, key extraction and counted-window reconstruction.

use crate::engine::portable_simd::{self, SimdKey};
use core::{
    cmp::Reverse,
    num::NonZero,
    ops::{BitAnd, BitOrAssign, Not, Shl, Shr},
};
use fearless_simd::Simd;

/// A key type that Tessera can sort by.
///
/// Implemented for `bool`, `char`, every primitive integer from `u8`/`i8` to
/// `u128`/`i128` (including `usize` and `isize`), [`NonZero<T>`](NonZero) for
/// every primitive integer `T`, `f32` and `f64`, fixed-size byte arrays
/// `[u8; 1]` through `[u8; 16]`, [`Reverse<K>`](Reverse) of any supported key,
/// and tuples of 2 to 16 supported keys whose encoded widths sum to at most
/// 128 bits. The trait is sealed: other types, empty or over-wide byte arrays,
/// 1-tuples, and tuples wider than 128 bits cannot implement it, so an
/// unsupported key is a compile error.
///
/// Integers, `bool`, `char`, [`NonZero<T>`](NonZero) and byte arrays sort in
/// their standard [`Ord`] order, `f32` and `f64` follow [`f64::total_cmp`],
/// [`Reverse<K>`](Reverse) reverses the order of `K` while preserving stability
/// for equal keys, and tuples compare lexicographically by each field's Tessera
/// key order (so floats inside tuples follow `total_cmp`, e.g. `(false, -0.0)`
/// sorts before `(false, +0.0)`). See
/// [`conformance/semantics.md`](https://github.com/Yikai-Liao/tessera-order/blob/main/conformance/semantics.md#key-encoding)
/// for the normative bit-level encoding and padding rules.
///
/// Unsupported byte-array lengths, one-field tuples, and tuples whose fields
/// exceed 128 encoded bits fail to compile:
///
/// ```compile_fail
/// let mut keys = [[0u8; 0]];
/// tessera_order::sort(&mut keys);
/// ```
///
/// ```compile_fail
/// let mut keys = [[0u8; 17]];
/// tessera_order::sort(&mut keys);
/// ```
///
/// ```compile_fail
/// let mut keys = [([0u8; 13], 'a')];
/// tessera_order::sort(&mut keys);
/// ```
///
/// ```compile_fail
/// let mut keys = [(0u8,)];
/// tessera_order::sort(&mut keys);
/// ```
///
/// ```compile_fail
/// let mut keys = [(0u64, 0u64, 0u8)];
/// tessera_order::sort(&mut keys);
/// ```
///
/// ```compile_fail
/// let mut keys = [(0u128, 0u8)];
/// tessera_order::sort(&mut keys);
/// ```
pub trait RadixKey: SimdKey + Copy + Send + Sync {
    #[doc(hidden)]
    type Encoded: Unsigned;
    #[doc(hidden)]
    type Width: BitWidth;
    #[doc(hidden)]
    const VARYING_MASK: u128 = Self::Width::MASK;
    #[doc(hidden)]
    fn encode(self) -> Self::Encoded;
    #[doc(hidden)]
    fn decode(encoded: Self::Encoded) -> Self;
}

#[doc(hidden)]
pub trait BitWidth {
    const BITS: usize;
    const MASK: u128 = u128::MAX >> (128 - Self::BITS);
    type Encoded: Unsigned;
}

#[doc(hidden)]
pub trait SumWidth<Rhs: BitWidth>: BitWidth {
    type Sum: BitWidth;
}

#[doc(hidden)]
pub struct Width<const BITS: usize>;

#[doc(hidden)]
pub trait Unsigned:
    RadixKey<Encoded = Self>
    + Ord
    + BitAnd<Output = Self>
    + BitOrAssign
    + Shl<Output = Self>
    + Shr<Output = Self>
    + Not<Output = Self>
{
    const BITS: usize;
    fn from_usize(v: usize) -> Self;
    fn from_u128(v: u128) -> Self;
    fn to_usize(self) -> usize;
    fn to_u128(self) -> u128;
}

macro_rules! all_radix_keys {
    (
        widths: [ $($enc:ty: $($wb:literal),+);+ ];
        u: [ $($uty:ty),+ ];
        s: [ $(($sty:ty, $su:ty)),+ ];
        f: [ $(($fty:ty, $fu:ty)),+ ];
        nz: [ $($nz:ty),+ ];
        arr: [ $($an:literal),+ ];
        sk: [ $($sk:ty),+ ];
        tup: [ $($ti:ident),+ ]
    ) => {
        $($( impl BitWidth for Width<$wb> { const BITS: usize = $wb; type Encoded = $enc; } )+)+
        $(
            impl Unsigned for $uty {
                const BITS: usize = <$uty>::BITS as usize;
                #[inline] fn from_usize(v: usize) -> Self { v as Self }
                #[inline] fn from_u128(v: u128) -> Self { v as Self }
                #[inline] fn to_usize(self) -> usize { self as usize }
                #[inline] fn to_u128(self) -> u128 { self as u128 }
            }
            impl RadixKey for $uty {
                type Encoded = Self; type Width = Width<{ <$uty>::BITS as usize }>;
                #[inline] fn encode(self) -> Self { self }
                #[inline] fn decode(e: Self) -> Self { e }
            }
        )+
        $( impl RadixKey for $sty {
            type Encoded = $su; type Width = Width<{ <$su>::BITS as usize }>;
            #[inline] fn encode(self) -> $su { (self as $su) ^ (1 << (<$su>::BITS - 1)) }
            #[inline] fn decode(e: $su) -> $sty { (e ^ (1 << (<$su>::BITS - 1))) as $sty }
        } )+
        $( impl RadixKey for $fty {
            type Encoded = $fu; type Width = Width<{ <$fu>::BITS as usize }>;
            #[inline] fn encode(self) -> $fu { let b = self.to_bits(); b ^ ((0 as $fu).wrapping_sub(b >> (<$fu>::BITS - 1)) | (1 << (<$fu>::BITS - 1))) }
            #[inline] fn decode(e: $fu) -> $fty { <$fty>::from_bits(e ^ (((e >> (<$fu>::BITS - 1)).wrapping_sub(1)) | (1 << (<$fu>::BITS - 1)))) }
        } )+
        $(
            impl SimdKey for NonZero<$nz> { type Vec<S: Simd> = S::u64s; }
            impl RadixKey for NonZero<$nz> {
                type Encoded = <$nz as RadixKey>::Encoded; type Width = <$nz as RadixKey>::Width;
                #[inline] fn encode(self) -> Self::Encoded { self.get().encode() }
                #[inline] fn decode(e: Self::Encoded) -> Self { NonZero::new(<$nz>::decode(e)).expect("non-zero") }
            }
        )+
        $( impl RadixKey for [u8; $an] {
            type Width = Width<{ $an * 8 }>; type Encoded = <Self::Width as BitWidth>::Encoded;
            #[inline] fn encode(self) -> Self::Encoded { let mut b = [0u8; 16]; b[16 - $an..].copy_from_slice(&self); Self::Encoded::from_u128(u128::from_be_bytes(b)) }
            #[inline] fn decode(e: Self::Encoded) -> Self { let mut o = [0u8; $an]; o.copy_from_slice(&e.to_u128().to_be_bytes()[16 - $an..]); o }
        } )+
        $( impl SimdKey for $sk { type Vec<S: Simd> = S::u64s; } )+
        impl RadixKey for bool {
            type Encoded = u8; type Width = Width<8>; const VARYING_MASK: u128 = 1;
            #[inline] fn encode(self) -> u8 { u8::from(self) }
            #[inline] fn decode(e: u8) -> bool { debug_assert!(e <= 1); e != 0 }
        }
        impl RadixKey for char {
            type Encoded = u32; type Width = Width<32>; const VARYING_MASK: u128 = 0x001f_ffff;
            #[inline] fn encode(self) -> u32 { u32::from(self) }
            #[inline] fn decode(e: u32) -> char { char::from_u32(e).expect("valid char") }
        }
        impl<K: RadixKey> RadixKey for Reverse<K> {
            type Encoded = K::Encoded; type Width = K::Width; const VARYING_MASK: u128 = K::VARYING_MASK;
            #[inline] fn encode(self) -> Self::Encoded { !self.0.encode() & K::Encoded::from_u128(K::Width::MASK) }
            #[inline] fn decode(e: Self::Encoded) -> Self { Reverse(K::decode(!e & K::Encoded::from_u128(K::Width::MASK))) }
        }
        impl<A: SimdKey, B: SimdKey> SimdKey for (A, B) { type Vec<S: Simd> = S::u64s; }
        impl<A: RadixKey, B: RadixKey> RadixKey for (A, B) where A::Width: SumWidth<B::Width> {
            type Width = <A::Width as SumWidth<B::Width>>::Sum; type Encoded = <Self::Width as BitWidth>::Encoded;
            const VARYING_MASK: u128 = (A::VARYING_MASK << B::Width::BITS) | B::VARYING_MASK;
            #[inline] fn encode(self) -> Self::Encoded { Self::Encoded::from_u128((self.0.encode().to_u128() << B::Width::BITS) | self.1.encode().to_u128()) }
            #[inline] fn decode(e: Self::Encoded) -> Self { let r = e.to_u128(); (A::decode(A::Encoded::from_u128(r >> B::Width::BITS)), B::decode(B::Encoded::from_u128(r & B::Width::MASK))) }
        }
        tuple_keys!(@s [A, B]; $($ti),+);
    };
}

macro_rules! sum_widths {
    (@r $l:literal; [$s:literal $(,$sr:literal)*]; [$r:literal $(,$rr:literal)*]) => {
        impl SumWidth<Width<$r>> for Width<$l> { type Sum = Width<$s>; }
        sum_widths!(@r $l; [$($sr),*]; [$($rr),*]);
    };
    (@r $l:literal; []; [$($rr:literal),*]) => {};
    ($l:literal; $f:literal $(,$rest:literal)*) => {
        sum_widths!(@r $l; [$f $(,$rest)*]; [8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 88, 96, 104, 112, 120]);
        sum_widths!($f; $($rest),*);
    };
    ($l:literal;) => {};
}
sum_widths!(8; 16, 24, 32, 40, 48, 56, 64, 72, 80, 88, 96, 104, 112, 120, 128);

macro_rules! tuple_keys {
    (@s [$($h:ident),+]; $l:ident $(,$r:ident)*) => {
        impl<$($h: SimdKey,)+ $l: SimdKey> SimdKey for ($($h,)+ $l) { type Vec<S: Simd> = S::u64s; }
        impl<$($h: RadixKey,)+ $l: RadixKey> RadixKey for ($($h,)+ $l)
        where ($($h,)+): RadixKey, <($($h,)+) as RadixKey>::Width: SumWidth<$l::Width>,
        {
            type Width = <<($($h,)+) as RadixKey>::Width as SumWidth<$l::Width>>::Sum;
            type Encoded = <Self::Width as BitWidth>::Encoded;
            const VARYING_MASK: u128 = <(($($h,)+), $l) as RadixKey>::VARYING_MASK;
            #[inline] fn encode(self) -> Self::Encoded { #[allow(non_snake_case)] let ($($h,)+ $l) = self; (($($h,)+), $l).encode() }
            #[inline] fn decode(e: Self::Encoded) -> Self { #[allow(non_snake_case)] let (($($h,)+), $l) = <(($($h,)+), $l) as RadixKey>::decode(e); ($($h,)+ $l) }
        }
        tuple_keys!(@s [$($h,)+ $l]; $($r),*);
    };
    (@s [$($h:ident),+];) => {};
}

all_radix_keys!(
    widths: [ u8: 8; u16: 16; u32: 24, 32; u64: 40, 48, 56, 64; u128: 72, 80, 88, 96, 104, 112, 120, 128 ];
    u: [ u8, u16, u32, u64, u128, usize ];
    s: [ (i8, u8), (i16, u16), (i32, u32), (i64, u64), (i128, u128), (isize, usize) ];
    f: [ (f32, u32), (f64, u64) ];
    nz: [ u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize ];
    arr: [ 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16 ];
    sk: [ bool, char, u128, i128 ];
    tup: [ C, D, E, F, G, H, I, J, K, L, M, N, O, P ]
);

pub(crate) type CountFn<T> = fn(&mut [T], usize, usize, bool);
type InvFn<T> = fn(&[T]) -> Option<usize>;
type InsFn<T> = fn(&mut [T], usize) -> Option<usize>;
type BitsFn<T> = fn(&[T], u128, bool) -> u128;
type DescFn<T> = fn(&[T], bool) -> Option<bool>;

pub(crate) struct DirectKeys<T> {
    pub(crate) shift: usize,
    pub(crate) count: Option<CountFn<T>>,
    pub(crate) msd: Option<fn(&mut [T], usize) -> bool>,
    pub(crate) inv: Option<InvFn<T>>,
    pub(crate) ins: Option<InsFn<T>>,
    pub(crate) bits: Option<BitsFn<T>>,
    pub(crate) desc: Option<DescFn<T>>,
}

/// # Safety
///
/// If `PURE_KEY` or `DIRECT` is set, `key` must be deterministic and panic-free,
/// and any `DIRECT` hooks must preserve the complete record encoding.
pub(crate) unsafe trait Extract<T>: Sized {
    const DIRECT: Option<DirectKeys<T>> = None;
    const PURE_KEY: bool = Self::DIRECT.is_some();
    type Value: Unsigned;
    const KEY_MASK: u128 = u128::MAX >> (128 - Self::Value::BITS);
    fn key(&mut self, record: &T) -> Self::Value;
}

#[inline]
pub(crate) fn bit_len(value: u128) -> usize {
    (u128::BITS - value.leading_zeros()) as usize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Digit {
    pub(crate) shift: usize,
    pub(crate) width: usize,
}

impl Digit {
    #[inline]
    pub(crate) const fn new(shift: usize, width: usize) -> Self {
        Self { shift, width }
    }
    #[inline]
    pub(crate) fn mask<V: Unsigned>(self) -> V {
        V::from_usize((1usize << self.width) - 1) << V::from_usize(self.shift)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PackedRuns([u8; 4]);

impl PackedRuns {
    pub(crate) fn from_top_bits(varying: u128, max_bits: usize) -> Option<Self> {
        if varying == 0 || max_bits < 2 {
            return None;
        }
        let top = bit_len(varying);
        let hw = (varying << (128 - top)).leading_ones() as usize;
        if hw >= max_bits {
            return None;
        }
        let hs = top - hw;
        let rem = varying & ((1u128 << hs) - 1);
        if rem == 0 {
            return None;
        }
        let lt = bit_len(rem);
        let avail = (rem << (128 - lt)).leading_ones() as usize;
        let lw = (max_bits - hw <= avail)
            .then_some(max_bits - hw)
            .or_else(|| (rem.count_ones() as usize == avail).then_some(avail))?;
        Some(Self([hs as u8, hw as u8, (lt - lw) as u8, lw as u8]))
    }
    #[cfg(test)]
    pub(crate) const fn high(self) -> Digit {
        Digit::new(self.0[0] as usize, self.0[1] as usize)
    }
    #[cfg(test)]
    pub(crate) const fn low(self) -> Digit {
        Digit::new(self.0[2] as usize, self.0[3] as usize)
    }
    #[inline]
    pub(crate) const fn width(self) -> usize {
        self.0[1] as usize + self.0[3] as usize
    }
    #[inline]
    pub(crate) const fn mask(self) -> u128 {
        (((1u128 << self.0[1]) - 1) << self.0[0]) | (((1u128 << self.0[3]) - 1) << self.0[2])
    }
    #[inline(always)]
    pub(crate) fn bucket<V: Unsigned>(self, key: V) -> usize {
        let lw = self.0[3] as usize;
        let hi = (key >> V::from_usize(self.0[0] as usize)).to_usize() << lw;
        hi | ((key >> V::from_usize(self.0[2] as usize)).to_usize() & ((1usize << lw) - 1))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Rank<V> {
    equal: V,
    split: V,
}

impl<V: Unsigned> Rank<V> {
    pub(crate) fn new(equal: V, varying: u128) -> Self {
        let bit = V::from_usize(varying.ilog2() as usize);
        let mut split = equal & (!V::from_usize(0) << bit << V::from_usize(1));
        split |= V::from_usize(1) << bit;
        Self { equal, split }
    }
    pub(crate) fn equal_bucket(self) -> usize {
        1 + usize::from(self.equal >= self.split)
    }
    #[inline(always)]
    pub(crate) fn bucket(self, k: V) -> usize {
        usize::from(k >= self.equal) + usize::from(k > self.equal) + usize::from(k >= self.split)
    }
}

#[derive(Clone)]
pub(crate) struct KeyHalf<E, const SHIFT: usize>(pub E);
// SAFETY: inner extractor owns deterministic projection; constant omitted half is preserved.
unsafe impl<T, E: Extract<T>, const SHIFT: usize> Extract<T> for KeyHalf<E, SHIFT> {
    const DIRECT: Option<DirectKeys<T>> = match E::DIRECT {
        Some(d) => Some(DirectKeys {
            shift: d.shift + SHIFT,
            ..d
        }),
        None => None,
    };
    type Value = u64;
    #[inline(always)]
    fn key(&mut self, record: &T) -> u64 {
        self.0.key(record).to_u128().wrapping_shr(SHIFT as u32) as u64
    }
}

// SAFETY: forwards directly to the borrowed extractor.
unsafe impl<T, E: Extract<T>> Extract<T> for &mut E {
    const DIRECT: Option<DirectKeys<T>> = E::DIRECT;
    const PURE_KEY: bool = E::PURE_KEY;
    type Value = E::Value;
    const KEY_MASK: u128 = E::KEY_MASK;
    #[inline(always)]
    fn key(&mut self, record: &T) -> Self::Value {
        (**self).key(record)
    }
}

use crate::engine::block::Classify;

#[derive(Clone)]
pub(crate) struct KeyDigit<E, V>(pub E, pub V);
#[cfg(all(test, feature = "rayon"))]
impl<E, V: Unsigned> KeyDigit<E, V> {
    pub(crate) fn new(e: E, shift: usize) -> Self {
        Self(e, V::from_usize(shift))
    }
}
impl<T, E: Extract<T>> Classify<T> for KeyDigit<E, E::Value> {
    #[inline(always)]
    fn bucket(&mut self, r: &T) -> usize {
        (self.0.key(r) >> self.1).to_usize()
    }
}

#[derive(Clone)]
pub(crate) struct KeyRank<E, V>(pub E, pub Rank<V>);
impl<T, E: Extract<T>> Classify<T> for KeyRank<E, E::Value> {
    #[inline(always)]
    fn bucket(&mut self, r: &T) -> usize {
        self.1.bucket(self.0.key(r))
    }
}

#[derive(Clone)]
pub(crate) struct KeyRuns<E>(pub E, pub PackedRuns);
impl<T, E: Extract<T>> Classify<T> for KeyRuns<E> {
    #[inline(always)]
    fn bucket(&mut self, r: &T) -> usize {
        self.1.bucket(self.0.key(r))
    }
}

#[derive(Clone)]
pub(crate) struct ByKey<F>(pub F);
// SAFETY: user callbacks retain cached classifications.
unsafe impl<T, K: RadixKey, F: FnMut(&T) -> K> Extract<T> for ByKey<F> {
    type Value = K::Encoded;
    const KEY_MASK: u128 = K::VARYING_MASK;
    #[inline(always)]
    fn key(&mut self, record: &T) -> Self::Value {
        (self.0)(record).encode()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Direct;
// SAFETY: sealed key encodings are deterministic, panic-free and bitwise bijective.
unsafe impl<K: RadixKey> Extract<K> for Direct {
    const DIRECT: Option<DirectKeys<K>> = Some(portable_simd::direct_keys(Some(count_keys::<K>)));
    type Value = K::Encoded;
    const KEY_MASK: u128 = K::VARYING_MASK;
    #[inline(always)]
    fn key(&mut self, record: &K) -> Self::Value {
        record.encode()
    }
}

const SMALL_WINDOW_BITS: usize = 8;
const MAX_COUNT_BITS: usize = 16;

#[inline]
pub(crate) fn try_count_window<T, E: Extract<T>>(
    records: &mut [T],
    varying: u128,
    parallel: bool,
) -> bool {
    let Some(d) = E::DIRECT else { return false };
    let Some(count) = d.count else { return false };
    if varying == 0 {
        return true;
    }
    let low = varying.trailing_zeros() as usize;
    let (width, n, occ) = (
        bit_len(varying) - low,
        records.len(),
        if parallel { 4 } else { 2 },
    );
    if width > SMALL_WINDOW_BITS
        && (width > MAX_COUNT_BITS
            || (varying.count_ones() as usize) + 2 < width
            || !(4096..=u32::MAX as usize).contains(&n)
            || (1usize << width).saturating_mul(occ) > n)
    {
        return false;
    }
    if n > 0 {
        count(records, low + d.shift, width, parallel);
    }
    true
}

fn fill_runs<K: Copy>(mut band: &mut [K], counts: &[usize], base: usize, dec: impl Fn(usize) -> K) {
    for (off, &c) in counts.iter().enumerate() {
        if c != 0 {
            let (run, tail) = band.split_at_mut(c);
            band = tail;
            run.fill(dec(base + off));
        }
    }
}

fn count_keys<K: RadixKey>(records: &mut [K], low: usize, width: usize, parallel: bool) {
    let (buckets, shift) = (1usize << width, K::Encoded::from_usize(low));
    let m = buckets - 1;
    let outside = records[0].encode() & !(K::Encoded::from_usize(m) << shift);
    let decode = |b: usize| {
        let mut k = outside;
        k |= K::Encoded::from_usize(b) << shift;
        K::decode(k)
    };
    let count_one = |ch: &[K]| {
        if width <= SMALL_WINDOW_BITS {
            let mut o = [0usize; 1 << SMALL_WINDOW_BITS];
            for sub in ch.chunks(1 << 30) {
                let (mut a, mut b) = ([0u32; 256], [0u32; 256]);
                let (pairs, rem) = sub.as_chunks::<2>();
                for &[x, y] in pairs {
                    a[(x.encode() >> shift).to_usize() & m & 255] += 1;
                    b[(y.encode() >> shift).to_usize() & m & 255] += 1;
                }
                for &x in rem {
                    a[(x.encode() >> shift).to_usize() & m & 255] += 1;
                }
                for i in 0..buckets {
                    o[i] += (a[i] + b[i]) as usize;
                }
            }
            Ok(o)
        } else {
            let mut v = alloc::vec![0usize; buckets];
            assert!(m < v.len());
            for &r in ch {
                v[(r.encode() >> shift).to_usize() & m] += 1;
            }
            Err(v)
        }
    };
    fn sl(h: &mut Result<[usize; 256], alloc::vec::Vec<usize>>, n: usize) -> &mut [usize] {
        match h {
            Ok(a) => &mut a[..n],
            Err(v) => &mut v[..],
        }
    }
    #[cfg(feature = "rayon")]
    if parallel && records.len() >= 4096 {
        use rayon::prelude::*;
        let threads = rayon::current_num_threads().max(1);
        let shard = records.len().div_ceil(threads).max(1);
        let mut total = records
            .par_chunks(shard)
            .map(count_one)
            .reduce_with(|mut a, mut b| {
                sl(&mut a, buckets)
                    .iter_mut()
                    .zip(&*sl(&mut b, buckets))
                    .for_each(|(p, q)| *p += *q);
                a
            })
            .unwrap();
        let counts = &*sl(&mut total, buckets);
        let cap = (records.len() / (8 * threads)).max(1024);
        let (mut bands, mut rest, mut b0, mut acc) = (alloc::vec::Vec::new(), records, 0, 0);
        for (b, &c) in counts.iter().enumerate() {
            acc += c;
            if acc >= cap || b + 1 == buckets {
                if acc > 0 {
                    let (band, tail) = rest.split_at_mut(acc);
                    rest = tail;
                    bands.push((b0..b + 1, band));
                }
                (b0, acc) = (b + 1, 0);
            }
        }
        bands
            .into_par_iter()
            .for_each(|(r, band)| fill_runs(band, &counts[r.clone()], r.start, decode));
        return;
    }
    #[cfg(not(feature = "rayon"))]
    let _ = parallel;
    fill_runs(records, sl(&mut count_one(records), buckets), 0, decode);
}

#[derive(Clone, Copy)]
pub(crate) struct PrefixWords(pub usize);
// SAFETY: projection is deterministic and panic-free; stable passes keep ascending source indices.
unsafe impl Extract<usize> for PrefixWords {
    const DIRECT: Option<DirectKeys<usize>> = Some(portable_simd::word_keys());
    type Value = usize;
    #[inline(always)]
    fn key(&mut self, word: &usize) -> usize {
        *word >> self.0
    }
}

pub(crate) struct Indexed<'a, T, E>(pub &'a [T], pub E);
impl<T, E: Clone> Clone for Indexed<'_, T, E> {
    fn clone(&self) -> Self {
        Self(self.0, self.1.clone())
    }
}
// SAFETY: inherits determinism/panic-freedom from `E::PURE_KEY`.
unsafe impl<T, E: Extract<T>> Extract<usize> for Indexed<'_, T, E> {
    const PURE_KEY: bool = E::PURE_KEY;
    type Value = E::Value;
    const KEY_MASK: u128 = E::KEY_MASK;
    #[inline(always)]
    fn key(&mut self, &index: &usize) -> E::Value {
        self.1.key(&self.0[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    #[cfg_attr(miri, ignore = "exhaustive arithmetic is checked by native tests")]
    fn equality_digits_order_keys_and_hold_the_top_bit() {
        for top in 0..8 {
            let high = !0u8 << top << 1;
            for prefix in (0..=255u8).filter(|key| key & !high == 0) {
                let keys: Vec<u8> = (0..=255u8).filter(|key| key & high == prefix).collect();
                for &pivot in &keys {
                    let rank = Rank::new(pivot, 1u128 << top);
                    let equal = rank.equal_bucket();
                    let mut top_bits = [None; 4];
                    let mut previous = 0;
                    for &key in &keys {
                        let digit = rank.bucket(key);
                        assert!(previous <= digit && digit < 4);
                        assert_eq!(digit == equal, key == pivot);
                        let bit = key >> top & 1;
                        assert_eq!(*top_bits[digit].get_or_insert(bit), bit);
                        previous = digit;
                    }
                }
            }
        }
    }

    fn reference_pext(value: u128, mask: u128) -> usize {
        (0..128)
            .filter(|&pos| (mask >> pos) & 1 != 0)
            .enumerate()
            .fold(0, |out, (idx, pos)| {
                out | (((value >> pos) & 1) as usize) << idx
            })
    }

    #[test]
    fn packed_runs_select_and_extract_match_reference() {
        assert_eq!(PackedRuns::from_top_bits(0, 8), None);
        assert_eq!(PackedRuns::from_top_bits(0xff << 12, 8), None);
        assert_eq!(PackedRuns::from_top_bits(0x5555_5555_5555_5555, 8), None);
        assert_eq!(
            PackedRuns::from_top_bits((1u128 << 63) | (1u128 << 40) | 1, 8),
            None
        );

        let bimodal = PackedRuns::from_top_bits((1u128 << 63) | ((1u128 << 40) - 1), 8).unwrap();
        assert_eq!(core::mem::size_of::<PackedRuns>(), 4);
        assert_eq!(bimodal.high(), Digit::new(63, 1));
        assert_eq!(bimodal.low(), Digit::new(33, 7));

        let cases = [
            bimodal,
            PackedRuns::from_top_bits((0b11u128 << 62) | (0b111u128 << 10), 8).unwrap(),
            PackedRuns::from_top_bits((1u128 << 63) | (0xffu128 << 32) | 1, 8).unwrap(),
            PackedRuns::from_top_bits((1u128 << 127) | 1, 8).unwrap(),
            PackedRuns::from_top_bits((0xfu128 << 120) | (0xfu128 << 20), 8).unwrap(),
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u128;
        for runs in cases {
            let mask = runs.mask();
            let bucket_mask = (1usize << runs.width()) - 1;
            let mut c128 = move |r: &u128| runs.bucket(*r);
            let mut c64 = (mask >> 64 == 0).then_some(move |r: &u64| runs.bucket(*r));
            for _ in 0..64 {
                seed = seed
                    .wrapping_mul(0x2545_f491_4f6c_dd1d_9e37_79b9_7f4a_7c15)
                    .wrapping_add(1);
                assert_eq!(c128.bucket(&seed) & bucket_mask, reference_pext(seed, mask));
                if let Some(c64) = c64.as_mut() {
                    let k64 = seed as u64;
                    assert_eq!(
                        c64.bucket(&k64) & bucket_mask,
                        reference_pext(u128::from(k64), mask)
                    );
                }
            }
        }
    }

    #[test]
    fn decoding_inverts_every_encoding() {
        fn round_trip<K: RadixKey>(key: K, same: impl Fn(K, K) -> bool) {
            assert!(same(K::decode(key.encode()), key));
        }
        let bits = [
            0u64,
            1,
            0x7ff8_0000_0000_0001,
            0x8000_0000_0000_0000,
            u64::MAX,
        ];
        for value in bits {
            round_trip(value, |a, b| a == b);
            round_trip(value as i64, |a, b| a == b);
            round_trip(value as u8, |a, b| a == b);
            round_trip(value as i8, |a, b| a == b);
            round_trip((value as u128) << 64 | 3, |a, b| a == b);
            round_trip(((value as u128) << 64) as i128, |a, b| a == b);
            round_trip(f64::from_bits(value), |a, b| a.to_bits() == b.to_bits());
            round_trip(f32::from_bits((value >> 32) as u32), |a, b| {
                a.to_bits() == b.to_bits()
            });
            round_trip(Reverse(f64::from_bits(value)), |a, b| {
                a.0.to_bits() == b.0.to_bits()
            });
            round_trip(Reverse(Reverse(value as i32)), |a, b| a == b);
        }

        fn check_ordered<K: RadixKey + Eq>(sorted: &[K]) {
            let (mut prev, mut prev_rev) = (None, None);
            for &key in sorted {
                let enc = key.encode();
                assert_eq!(enc.to_u128() & !K::Width::MASK, 0);
                assert!(K::decode(enc) == key);
                assert!(prev.replace(enc).is_none_or(|p| p < enc));

                let rev = Reverse(key);
                let rev_enc = rev.encode();
                assert_eq!(rev_enc.to_u128() & !K::Width::MASK, 0);
                assert!(Reverse::<K>::decode(rev_enc) == rev);
                assert!(prev_rev.replace(rev_enc).is_none_or(|p| p > rev_enc));
            }
        }

        assert_eq!(<bool as RadixKey>::Width::BITS, 8);
        assert_eq!(<char as RadixKey>::Width::BITS, 32);
        assert_eq!(<([u8; 12], char) as RadixKey>::Width::BITS, 128);
        assert_eq!(false.encode(), 0u8);
        assert_eq!(true.encode(), 1u8);
        assert_eq!('A'.encode(), 0x41u32);
        assert_eq!(char::MAX.encode(), 0x10_ffffu32);
        check_ordered(&[false, true]);
        check_ordered(&['\0', 'A', '\u{d7ff}', '\u{e000}', '🦀', char::MAX]);

        macro_rules! check_nz {
            ($($ty:ty: [$($mid:expr),*]),* $(,)?) => {$(
                assert_eq!(<NonZero<$ty> as RadixKey>::Width::BITS, <$ty as RadixKey>::Width::BITS);
                check_ordered(&[NonZero::<$ty>::MIN, $(NonZero::new($mid as $ty).unwrap(),)* NonZero::<$ty>::MAX]);
            )*};
        }
        check_nz!(
            u8: [2], u16: [2], u32: [2], u64: [2], u128: [2], usize: [2],
            i8: [-1, 1], i16: [-1, 1], i32: [-1, 1], i64: [-1, 1], i128: [-1, 1], isize: [-1, 1],
        );

        macro_rules! check_bytes {
            ($($n:literal),*) => {$(
                assert_eq!(<[u8; $n] as RadixKey>::Width::BITS, $n * 8);
                assert_eq!(
                    size_of::<<[u8; $n] as RadixKey>::Encoded>(),
                    usize::next_power_of_two($n)
                );
                let (mut lo, mut hi) = ([0u8; $n], [0u8; $n]);
                (lo[$n - 1], hi[0]) = (1, 0x11);
                let mid = core::array::from_fn(|i| (0x10 + i) as u8);
                check_ordered(&[[0u8; $n], lo, mid, hi, [0xffu8; $n]]);
            )*};
        }
        check_bytes!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);

        let z = [0u8; 12];
        check_ordered(&[(z, '\0'), (z, char::MAX), ([0xff; 12], 'a')]);
        let nz = |v| NonZero::new(v).unwrap();
        check_ordered(&[
            (false, NonZero::<i16>::MIN, [0; 3], Reverse(char::MAX)),
            (false, nz(-1i16), [0x12, 0x34, 0x56], Reverse('\u{e000}')),
            (false, nz(1i16), [0x12, 0x34, 0x57], Reverse('\u{d7ff}')),
            (true, NonZero::<i16>::MAX, [0xff; 3], Reverse('\0')),
        ]);
    }

    #[test]
    fn counted_primitive_windows_skip_empty_and_keep_outside_bits() {
        fn check<K: RadixKey + Ord + core::fmt::Debug>(input: &[K], low: usize, width: usize) {
            let (mut actual, mut expected) = (input.to_vec(), input.to_vec());
            expected.sort();
            assert!(try_count_window::<_, Direct>(
                &mut actual,
                ((1u128 << width) - 1) << low,
                false
            ));
            assert_eq!(actual, expected);

            let mut rev: Vec<_> = input.iter().copied().map(Reverse).collect();
            let mut expected_rev = rev.clone();
            expected_rev.sort();
            assert!(try_count_window::<_, Direct>(
                &mut rev,
                ((1u128 << width) - 1) << low,
                false
            ));
            assert_eq!(rev, expected_rev);
        }
        check(&[true, false, true, false], 0, 1);
        check(&['\u{e1ff}', '\u{d7ff}', '\u{e0ff}', '\u{d6ff}'], 8, 6);
        check(&[3u8, 1, 2].map(|v| NonZero::new(v).unwrap()), 0, 2);
        check(&[-2i8, 2, -1, 1].map(|v| NonZero::new(v).unwrap()), 0, 8);
        check(&[0x35, 0x02, 0x3f, 0x00].map(|b| [0xab, b, 0xef]), 8, 6);
    }

    #[test]
    fn counted_floats_keep_exact_bits() {
        let mut negative: Vec<_> = (0..65)
            .map(|index| f32::from_bits(0xffc0_0000 | (index as u32 * 37 % 256)))
            .collect();
        let mut expected: Vec<_> = negative.iter().map(|key| key.to_bits()).collect();
        expected.sort_by_key(|&bits| f32::from_bits(bits).encode());
        assert!(try_count_window::<_, Direct>(&mut negative, 0xff, false));
        assert_eq!(
            negative.iter().map(|key| key.to_bits()).collect::<Vec<_>>(),
            expected
        );
    }

    fn check_confirmation<K: RadixKey>(mut keys: Vec<K>) {
        keys.sort_by_key(|key| key.encode());
        let zero = K::Encoded::from_usize(0);
        for previous in [zero, !zero] {
            let agrees = |records: &[K]| {
                assert_eq!(
                    crate::engine::order::confirm_ascending(records, &mut Direct, previous),
                    crate::engine::order::confirm_ascending(
                        records,
                        &mut ByKey(|key: &K| *key),
                        previous,
                    ),
                );
            };
            agrees(&keys);
            for index in 0..keys.len().saturating_sub(1) {
                keys.swap(index, index + 1);
                agrees(&keys);
                keys.swap(index, index + 1);
            }
        }
    }

    #[test]
    fn direct_confirmation_agrees_with_key_extraction() {
        for len in [0, 1, 2, 17, 63, 64, 65, 97] {
            check_confirmation((0..len).map(|index| (index as u64 * 17) % 13).collect());
            check_confirmation(
                (0..len)
                    .map(|index| core::cmp::Reverse(f64::from_bits((index as u64 * 37) << 58)))
                    .collect(),
            );
            check_confirmation((0..len).map(|index| (index as u128) << 64 | 9).collect());
        }
    }
}
