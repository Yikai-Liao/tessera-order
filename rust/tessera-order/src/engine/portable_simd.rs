// SPDX-License-Identifier: BSD-2-Clause

//! Vector scans and prefix sums, with per-operation instruction-set dispatch.
//!
//! Kernels are written once against `fearless_simd`'s [`Simd`] trait;
//! [`dispatch!`] picks the widest instruction set the CPU supports at run
//! time. Passes too short for a vector scan use scalar extraction. Other
//! passes select a backend once before the insertion loop, so dispatch cost
//! does not accumulate over the thousands of scans a sort performs.
//!
//! The same generic code serves every key width and every backend.

use super::key::RadixKey;
use crate::engine::key::Direct;
use fearless_simd::prelude::*;
use fearless_simd::{Level, Simd, dispatch, u8x16, u16x8};

/// Shortest slice worth a vector scan or SIMD MSD finish; below this scalar wins.
pub(crate) const SIMD_MIN: usize = 64;

/// Pairs checked scalar before the vector kernel is used.
///
/// Most inversions in unsorted input sit within the first few pairs, and the
/// scalar check finds them without paying for a vector block.
const PEEL: usize = 4;

/// Shortest native vector width for SIMD K=3 outlier-split MSD finishing.
/// Four lanes cover AVX-512, AVX2 (including 64-bit keys), and 128-bit
/// backends (`u32`/`i32`/`f32` on SSE4.2, NEON, `WasmSimd128`) while skipping
/// two-lane 64-bit vectors where shuffle overhead outweighs SIMD width.
const MSD_MIN_LANES: usize = 4;

/// Maximum bucket length guaranteed sorted by the fixed 3-phase K=3 repair
/// sweep; larger buckets are recorded as outliers during prefix summation.
pub(crate) const MSD_K3_CAP: u16 = 3;

/// Shortest and longest slice eligible for register bitonic sorting networks.
const TINY_SIMD_MIN: usize = 8;
const TINY_SIMD_MAX: usize = 64;

/// Native adjacent-pair comparison and encoded-order vector load/store for
/// direct keys.
///
/// `key::sealed::Sealed` seals [`RadixKey`] over this trait rather than
/// exposing `SimdKey` directly as a supertrait. The kernels own traversal,
/// mask aggregation and sorting networks. Each key owns only the backend's
/// lane count and its total-order vector encoding. One lane denotes a scalar
/// fallback, used by wide and tuple keys.
pub trait SimdKey: Copy {
    /// Native integer vector holding encoded keys in total order; unused when
    /// [`Self::lanes`] is 1.
    type Vec<S: Simd>: SimdInt<S>;

    /// Number of lanes processed per vector under this backend, from one
    /// through 64, matching the backend's native vector width.
    #[inline(always)]
    fn lanes<S: Simd>() -> usize {
        1
    }

    /// Largest representable lane value in [`Self::Vec`], used as sentinel
    /// padding during odd-even compare-exchange steps.
    fn max_lane<S: Simd>() -> <Self::Vec<S> as SimdBase<S>>::Element {
        unreachable!("max_lane called on scalar SimdKey")
    }

    /// Loads [`Self::lanes`] keys into a vector whose native integer order
    /// matches `Self`'s key order. Only called when `lanes > 1`.
    fn load_encoded<S: Simd>(_simd: S, _slice: &[Self]) -> Self::Vec<S> {
        unreachable!("load_encoded called on scalar SimdKey")
    }

    /// Decodes and stores [`Self::lanes`] keys loaded by [`Self::load_encoded`],
    /// preserving exact bit patterns. Only called when `lanes > 1`.
    fn store_decoded<S: Simd>(_vec: Self::Vec<S>, _slice: &mut [Self]) {
        unreachable!("store_decoded called on scalar SimdKey")
    }

    /// Lane `i` is true iff `left[i]`'s encoded key exceeds `right[i]`'s,
    /// for the first [`Self::lanes`] pairs. Both slices have exact length
    /// [`Self::lanes`]; only called when `lanes > 1`.
    #[inline(always)]
    fn pair_gt<S: Simd>(
        simd: S,
        left: &[Self],
        right: &[Self],
    ) -> <Self::Vec<S> as SimdBase<S>>::Mask {
        Self::load_encoded(simd, left).simd_gt(Self::load_encoded(simd, right))
    }
}

/// Provisional stream count for [`finish_msd_with`], kept small enough to stay
/// within AVX2's 16 vector registers without spilling.
const MSD_STREAMS: usize = 4;

/// Shared eligibility rule for both planning and finishing: require a real SIMD
/// backend (never scalar `Fallback` emulation) with at least [`MSD_MIN_LANES`].
#[inline(always)]
fn msd_supported<S: Simd, K: SimdKey>(simd: S) -> bool {
    !simd.level().is_fallback() && K::lanes::<S>() >= MSD_MIN_LANES
}

/// Whether the active backend supports SIMD MSD finishing for `K`.
pub(crate) fn can_finish_msd<K: RadixKey>() -> bool {
    dispatch!(Level::new(), simd => msd_supported::<_, K>(simd))
}

/// Whether `K` is eligible for register bitonic sorting networks on `simd`.
/// Restricts to 4- and 8-byte keys with 4..=16 lanes (128/256/512-bit vectors)
/// so narrow 8/16-bit vectors do not expand stack buffers or shuffle networks.
#[inline(always)]
fn bitonic_supported<S: Simd, K: SimdKey>(simd: S) -> bool {
    !simd.level().is_fallback() && size_of::<K>() >= 4 && (4..=16).contains(&K::lanes::<S>())
}

/// Precomputed byte-shuffle tables and directional masks for register bitonic
/// sorting networks up to `4 * w` keys (for `w` in `4, 8, 16`).
struct BitonicMasks<S: Simd, K: SimdKey> {
    xor1_in_block: <K::Vec<S> as Bytes>::Bytes,
    xor2_in_block: <K::Vec<S> as Bytes>::Bytes,
    rev_in_block: <K::Vec<S> as Bytes>::Bytes,
    xor2_full: <K::Vec<S> as Bytes>::Bytes,
    xor4_full: <K::Vec<S> as Bytes>::Bytes,
    xor8_full: <K::Vec<S> as Bytes>::Bytes,
    rev_full: <K::Vec<S> as Bytes>::Bytes,
    high1: <K::Vec<S> as SimdBase<S>>::Mask,
    high2: <K::Vec<S> as SimdBase<S>>::Mask,
    high4: <K::Vec<S> as SimdBase<S>>::Mask,
    high8: <K::Vec<S> as SimdBase<S>>::Mask,
    alt2_1: <K::Vec<S> as SimdBase<S>>::Mask,
    alt4_2: <K::Vec<S> as SimdBase<S>>::Mask,
    alt4_1: <K::Vec<S> as SimdBase<S>>::Mask,
    alt8_4: <K::Vec<S> as SimdBase<S>>::Mask,
    alt8_2: <K::Vec<S> as SimdBase<S>>::Mask,
    alt8_1: <K::Vec<S> as SimdBase<S>>::Mask,
}

impl<S: Simd, K: SimdKey> BitonicMasks<S, K> {
    #[inline(always)]
    fn new(simd: S) -> Self {
        let elem_bytes = size_of::<K>();
        let w = K::lanes::<S>();
        let lanes_per_128 = (16 / elem_bytes).min(w).max(1);
        let make_in = |f: fn(usize, usize) -> usize| -> <K::Vec<S> as Bytes>::Bytes {
            let mut arr = [0u8; 64];
            for lane in 0..w {
                let src = f(lane % lanes_per_128, lanes_per_128);
                for byte in 0..elem_bytes {
                    arr[lane * elem_bytes + byte] = (src * elem_bytes + byte) as u8;
                }
            }
            <K::Vec<S> as Bytes>::Bytes::from_slice(simd, &arr[..w * elem_bytes])
        };
        let make_full = |f: fn(usize, usize) -> usize| -> <K::Vec<S> as Bytes>::Bytes {
            let mut arr = [0u8; 64];
            for lane in 0..w {
                let src = f(lane, w);
                for byte in 0..elem_bytes {
                    arr[lane * elem_bytes + byte] = (src * elem_bytes + byte) as u8;
                }
            }
            <K::Vec<S> as Bytes>::Bytes::from_slice(simd, &arr[..w * elem_bytes])
        };
        let make_mask = |f: fn(usize) -> bool| -> <K::Vec<S> as SimdBase<S>>::Mask {
            let mut bits = 0u64;
            for lane in 0..w {
                if f(lane) {
                    bits |= 1u64 << lane;
                }
            }
            <K::Vec<S> as SimdBase<S>>::Mask::from_bitmask(simd, bits)
        };
        Self {
            xor1_in_block: make_in(|i, lp| if lp >= 2 { i ^ 1 } else { i }),
            xor2_in_block: make_in(|i, lp| if lp >= 4 { i ^ 2 } else { i }),
            rev_in_block: make_in(|i, lp| lp - 1 - i),
            xor2_full: make_full(|i, lanes| if lanes >= 4 { i ^ 2 } else { i }),
            xor4_full: make_full(|i, lanes| if lanes >= 8 { i ^ 4 } else { i }),
            xor8_full: make_full(|i, lanes| if lanes >= 16 { i ^ 8 } else { i }),
            rev_full: make_full(|i, lanes| lanes - 1 - i),
            high1: make_mask(|i| (i & 1) != 0),
            high2: make_mask(|i| (i & 2) != 0),
            high4: make_mask(|i| (i & 4) != 0),
            high8: make_mask(|i| (i & 8) != 0),
            alt2_1: make_mask(|i| ((i & 1) != 0) ^ ((i & 2) != 0)),
            alt4_2: make_mask(|i| ((i & 2) != 0) ^ ((i & 4) != 0)),
            alt4_1: make_mask(|i| ((i & 1) != 0) ^ ((i & 4) != 0)),
            alt8_4: make_mask(|i| ((i & 4) != 0) ^ ((i & 8) != 0)),
            alt8_2: make_mask(|i| ((i & 2) != 0) ^ ((i & 8) != 0)),
            alt8_1: make_mask(|i| ((i & 1) != 0) ^ ((i & 8) != 0)),
        }
    }

    #[inline(always)]
    fn reverse(&self, v: K::Vec<S>) -> K::Vec<S> {
        let w = K::lanes::<S>();
        let vec_bytes = w * size_of::<K>();
        if vec_bytes == 16 {
            v.swizzle_dyn_within_blocks(self.rev_in_block)
        } else if vec_bytes == 32 {
            let rev = v.swizzle_dyn_within_blocks(self.rev_in_block);
            if w == 4 {
                rev.rotate_elements_left::<2>()
            } else {
                rev.rotate_elements_left::<4>()
            }
        } else {
            v.swizzle_dyn(self.rev_full)
        }
    }

    #[inline(always)]
    fn step_1(&self, v: K::Vec<S>, dir: <K::Vec<S> as SimdBase<S>>::Mask) -> K::Vec<S> {
        let peer = v.swizzle_dyn_within_blocks(self.xor1_in_block);
        dir.select(v.max(peer), v.min(peer))
    }

    #[inline(always)]
    fn step_2(&self, v: K::Vec<S>, dir: <K::Vec<S> as SimdBase<S>>::Mask) -> K::Vec<S> {
        let peer = if size_of::<K>() == 4 {
            v.swizzle_dyn_within_blocks(self.xor2_in_block)
        } else if K::lanes::<S>() == 4 {
            v.rotate_elements_left::<2>()
        } else {
            v.swizzle_dyn(self.xor2_full)
        };
        dir.select(v.max(peer), v.min(peer))
    }

    #[inline(always)]
    fn step_4(&self, v: K::Vec<S>, dir: <K::Vec<S> as SimdBase<S>>::Mask) -> K::Vec<S> {
        let peer = if K::lanes::<S>() == 8 && size_of::<K>() == 4 {
            v.rotate_elements_left::<4>()
        } else {
            v.swizzle_dyn(self.xor4_full)
        };
        dir.select(v.max(peer), v.min(peer))
    }

    #[inline(always)]
    fn step_8(&self, v: K::Vec<S>, dir: <K::Vec<S> as SimdBase<S>>::Mask) -> K::Vec<S> {
        let peer = v.swizzle_dyn(self.xor8_full);
        dir.select(v.max(peer), v.min(peer))
    }

    #[inline(always)]
    fn clean_vec(&self, mut v: K::Vec<S>) -> K::Vec<S> {
        let w = K::lanes::<S>();
        if w >= 16 {
            v = self.step_8(v, self.high8);
        }
        if w >= 8 {
            v = self.step_4(v, self.high4);
        }
        if w >= 4 {
            v = self.step_2(v, self.high2);
        }
        self.step_1(v, self.high1)
    }

    #[inline(always)]
    fn sort_vec(&self, mut v: K::Vec<S>) -> K::Vec<S> {
        let w = K::lanes::<S>();
        v = self.step_1(v, self.alt2_1);
        if w == 4 {
            v = self.step_2(v, self.high2);
            return self.step_1(v, self.high1);
        }
        v = self.step_2(v, self.alt4_2);
        v = self.step_1(v, self.alt4_1);
        if w == 8 {
            v = self.step_4(v, self.high4);
            v = self.step_2(v, self.high2);
            return self.step_1(v, self.high1);
        }
        v = self.step_4(v, self.alt8_4);
        v = self.step_2(v, self.alt8_2);
        v = self.step_1(v, self.alt8_1);
        self.clean_vec(v)
    }

    #[inline(always)]
    fn merge_2(&self, a: K::Vec<S>, b: K::Vec<S>) -> (K::Vec<S>, K::Vec<S>) {
        let br = self.reverse(b);
        (self.clean_vec(a.min(br)), self.clean_vec(a.max(br)))
    }

    #[inline(always)]
    fn merge_4(
        &self,
        a0: K::Vec<S>,
        a1: K::Vec<S>,
        b0: K::Vec<S>,
        b1: K::Vec<S>,
    ) -> [K::Vec<S>; 4] {
        let br1 = self.reverse(b1);
        let br0 = self.reverse(b0);
        let (l0, h1) = (a0.min(br1), a0.max(br1));
        let (l1, h0) = (a1.min(br0), a1.max(br0));
        [
            self.clean_vec(l0.min(l1)),
            self.clean_vec(l0.max(l1)),
            self.clean_vec(h0.min(h1)),
            self.clean_vec(h0.max(h1)),
        ]
    }

    #[inline(always)]
    fn load_padded(simd: S, slice: &[K], max_v: K::Vec<S>) -> K::Vec<S> {
        let w = K::lanes::<S>();
        if slice.len() >= w {
            return K::load_encoded(simd, &slice[..w]);
        }
        if slice.is_empty() {
            return max_v;
        }
        let mut buf = [slice[0]; 16];
        buf[..slice.len()].copy_from_slice(slice);
        let vec = K::load_encoded(simd, &buf[..w]);
        let valid = <K::Vec<S> as SimdBase<S>>::Mask::from_bitmask(simd, (1u64 << slice.len()) - 1);
        valid.select(vec, max_v)
    }

    #[inline(always)]
    fn store_partial(vec: K::Vec<S>, dst: &mut [K]) {
        let w = K::lanes::<S>();
        if dst.len() >= w {
            K::store_decoded::<S>(vec, &mut dst[..w]);
        } else if !dst.is_empty() {
            let mut buf = [dst[0]; 16];
            K::store_decoded::<S>(vec, &mut buf[..w]);
            dst.copy_from_slice(&buf[..dst.len()]);
        }
    }

    /// Sorts up to `4 * w` keys in registers using encoded total-order values.
    #[inline(always)]
    fn sort_up_to_4w(&self, simd: S, slice: &mut [K]) {
        let n = slice.len();
        let w = K::lanes::<S>();
        if n < 2 {
            return;
        }
        let max_v = K::Vec::<S>::splat(simd, K::max_lane::<S>());
        if n <= w {
            let v = self.sort_vec(Self::load_padded(simd, slice, max_v));
            Self::store_partial(v, slice);
        } else if n <= 2 * w {
            let a = self.sort_vec(K::load_encoded(simd, &slice[..w]));
            let b = self.sort_vec(Self::load_padded(simd, &slice[w..], max_v));
            let (r0, r1) = self.merge_2(a, b);
            K::store_decoded::<S>(r0, &mut slice[..w]);
            Self::store_partial(r1, &mut slice[w..]);
        } else {
            let v0 = self.sort_vec(K::load_encoded(simd, &slice[..w]));
            let v1 = self.sort_vec(K::load_encoded(simd, &slice[w..2 * w]));
            let v2 = self.sort_vec(Self::load_padded(simd, &slice[2 * w..n.min(3 * w)], max_v));
            let v3 = if n > 3 * w {
                self.sort_vec(Self::load_padded(simd, &slice[3 * w..], max_v))
            } else {
                max_v
            };
            let (a0, a1) = self.merge_2(v0, v1);
            let (b0, b1) = if n > 3 * w {
                self.merge_2(v2, v3)
            } else {
                (v2, max_v)
            };
            let [r0, r1, r2, r3] = self.merge_4(a0, a1, b0, b1);
            K::store_decoded::<S>(r0, &mut slice[..w]);
            K::store_decoded::<S>(r1, &mut slice[w..2 * w]);
            Self::store_partial(r2, &mut slice[2 * w..n.min(3 * w)]);
            if n > 3 * w {
                Self::store_partial(r3, &mut slice[3 * w..]);
            }
        }
    }
}

#[inline(never)]
fn try_sort_tiny<K: RadixKey>(keys: &mut [K]) -> bool {
    dispatch!(Level::new(), simd => sort_tiny_with(simd, keys))
}

#[inline(always)]
fn sort_tiny_with<S: Simd, K: RadixKey>(simd: S, keys: &mut [K]) -> bool {
    let w = K::lanes::<S>();
    if !bitonic_supported::<S, K>(simd) || keys.len() > 4 * w {
        return false;
    }
    BitonicMasks::<S, K>::new(simd).sort_up_to_4w(simd, keys);
    true
}

/// Repairs MSD-partitioned keys from `src` directly into `dst` for every bucket
/// of length `<= 3`, then finishes small outlier buckets in place via bitonic
/// networks. Returns the largest outlier length handled (`Some(cap)`), or `None`
/// without modifying `dst` when ineligible.
#[inline]
pub(crate) fn finish_msd_k3<K: RadixKey>(
    src: &[K],
    dst: &mut [K],
    outliers: &[(u16, u16)],
) -> Option<usize> {
    (src.len() >= SIMD_MIN && src.len() == dst.len())
        .then(|| finish_msd_k3_simd(src, dst, outliers))
        .flatten()
}

#[inline(never)]
fn finish_msd_k3_simd<K: RadixKey>(
    src: &[K],
    dst: &mut [K],
    outliers: &[(u16, u16)],
) -> Option<usize> {
    dispatch!(Level::new(), simd => finish_msd_k3_with(simd, src, dst, outliers))
}

/// Streams a fixed 3-phase odd-even network (`K = 3`) across `2 * w` windows
/// directly from `src` into `dst` in [`MSD_STREAMS`] independent streams, then
/// repairs stream seams, the tail, and any recorded outlier buckets `<= 4 * w`.
/// Any bucket of length `<= 3` fits inside at least one window and finishes in
/// three odd-even steps, so the streaming loop runs a constant instruction count
/// independent of the tile's maximum bucket size.
#[inline(always)]
fn finish_msd_k3_with<S: Simd, K: RadixKey>(
    simd: S,
    src: &[K],
    dst: &mut [K],
    outliers: &[(u16, u16)],
) -> Option<usize> {
    let (w, len) = (K::lanes::<S>(), src.len());
    if !msd_supported::<S, K>(simd) || len < 2 * w || len != dst.len() {
        return None;
    }
    let max_v = K::Vec::<S>::splat(simd, K::max_lane::<S>());
    let lane0 = K::Vec::<S>::from_fn(simd, |i| <K::Vec<S> as SimdBase<S>>::Element::from(i == 0))
        .simd_ne(<K::Vec<S> as SimdBase<S>>::Element::from(false));
    macro_rules! sort_pair_k3 {
        ($a:expr, $b:expr) => {{
            let (even, odd) = ($a).deinterleave($b);
            let (e, o) = (even.min(odd), even.max(odd));
            let e_next = e.slide::<1>(max_v);
            let odd = o.min(e_next);
            let even = lane0.select(e, o.max(e_next).rotate_elements_right::<1>());
            let (even, odd) = (even.min(odd), even.max(odd));
            even.interleave(odd)
        }};
    }
    macro_rules! repair_dst {
        ($win:expr) => {{
            let win = $win;
            let (lo, hi) = sort_pair_k3!(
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
            *slot = K::load_encoded(simd, &src[i * seg..i * seg + w]);
        }
        let mut off = w;
        while off < seg {
            for (i, slot) in carry.iter_mut().enumerate() {
                let s = i * seg + off;
                let (lo, hi) = sort_pair_k3!(*slot, K::load_encoded(simd, &src[s..s + w]));
                K::store_decoded::<S>(lo, &mut dst[s - w..s]);
                *slot = hi;
            }
            off += w;
        }
        for (i, &slot) in carry.iter().enumerate() {
            K::store_decoded::<S>(slot, &mut dst[(i + 1) * seg - w..(i + 1) * seg]);
        }
        for i in 1..MSD_STREAMS {
            repair_dst!(&mut dst[i * seg - w..i * seg + w]);
        }
        pos = MSD_STREAMS * seg;
    }
    if pos < len {
        dst[pos..len].copy_from_slice(&src[pos..len]);
        let mut p = pos.saturating_sub(w);
        while p + 2 * w <= len {
            repair_dst!(&mut dst[p..p + 2 * w]);
            p += w;
        }
        if p + w != len {
            repair_dst!(&mut dst[len - 2 * w..len]);
        }
    }
    if !outliers.is_empty() && bitonic_supported::<S, K>(simd) {
        let masks = BitonicMasks::<S, K>::new(simd);
        let cap = 4 * w;
        for &(start, count) in outliers {
            let (start, count) = (start as usize, count as usize);
            if count <= cap {
                masks.sort_up_to_4w(simd, &mut dst[start..start + count]);
            }
        }
        Some(cap)
    } else {
        Some(usize::from(MSD_K3_CAP))
    }
}

/// Sorts `keys` stably by insertion (or register bitonic network on small leaves).
pub(crate) fn finish_insertion<K: RadixKey>(keys: &mut [K]) {
    if keys.len() < 2 {
        return;
    }
    if (TINY_SIMD_MIN..=TINY_SIMD_MAX).contains(&keys.len()) && try_sort_tiny(keys) {
        return;
    }
    // Every slice the scan sees is a suffix of `keys`, so a short pass never
    // reaches the vector kernel and skips dispatch.
    if keys.len() < SIMD_MIN {
        crate::engine::order::finish_insertion(keys, &mut Direct, crate::engine::order::by_key);
        return;
    }
    finish_insertion_simd(keys);
}

// Keep `dispatch!` (and its non-target-feature fallback arm) out of short-input
// callers such as `refine_with_tile_bytes`.
#[inline(never)]
fn finish_insertion_simd<K: RadixKey>(keys: &mut [K]) {
    dispatch!(Level::new(), simd => crate::engine::order::finish_insertion(keys, &mut Direct, |values, _| first_inversion_with(simd, values)));
}

/// Sorts `keys` stably by insertion within `budget` swaps, dispatched once.
///
/// Returns the number of swaps, or `None` when the budget is exhausted; in
/// that case `keys` is a stable permutation of its input.
pub(crate) fn insertion_sort<K: RadixKey>(keys: &mut [K], budget: usize) -> Option<usize> {
    if keys.len() < SIMD_MIN {
        return crate::engine::order::insertion_loop(
            keys,
            budget,
            &mut Direct,
            crate::engine::order::by_key,
        );
    }
    insertion_sort_simd(keys, budget)
}

#[inline(never)]
fn insertion_sort_simd<K: RadixKey>(keys: &mut [K], budget: usize) -> Option<usize> {
    dispatch!(Level::new(), simd => crate::engine::order::insertion_loop(keys, budget, &mut Direct, |values, _| first_inversion_with(simd, values)))
}

/// Converts per-bucket counts to per-bucket starts in place, returning the
/// largest bucket count observed before prefixing.
///
/// The scalar loop is a dependent chain of one add per bucket; a vector
/// prefix sum shortens the chain to log2(lanes) adds per lane group while
/// tracking the maximum count with one SIMD max per chunk.
/// Counting passes bound the total count by `u16::MAX`, so every start fits.
pub(crate) fn prefix_sum(counts: &mut [u16]) -> u16 {
    dispatch!(Level::new(), simd => prefix_sum_with(simd, counts))
}

/// Converts per-bucket counts to starts in place while recording `(start, count)`
/// for every bucket whose count exceeds [`MSD_K3_CAP`]. Returns `(largest, total_outliers)`.
/// When `total_outliers > outliers.len()`, only the first `outliers.len()` entries
/// are written and the caller falls back to full bucket finishing.
pub(crate) fn prefix_sum_and_outliers(
    counts: &mut [u16],
    outliers: &mut [(u16, u16)],
) -> (u16, usize) {
    dispatch!(Level::new(), simd => prefix_sum_and_outliers_with(simd, counts, outliers))
}

#[inline(always)]
fn prefix_sum_and_outliers_with<S: Simd>(
    simd: S,
    counts: &mut [u16],
    outliers: &mut [(u16, u16)],
) -> (u16, usize) {
    const SHIFT1: [u8; 16] = [0xFF, 0xFF, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
    const SHIFT2: [u8; 16] = [0xFF, 0xFF, 0xFF, 0xFF, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const SHIFT4: [u8; 16] = [
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 1, 2, 3, 4, 5, 6, 7,
    ];
    const LAST: [u8; 16] = [
        14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15,
    ];
    let shift1 = u8x16::<S>::from_slice(simd, &SHIFT1);
    let shift2 = u8x16::<S>::from_slice(simd, &SHIFT2);
    let shift4 = u8x16::<S>::from_slice(simd, &SHIFT4);
    let last = u8x16::<S>::from_slice(simd, &LAST);
    let cap_v = u16x8::<S>::splat(simd, MSD_K3_CAP);
    let mut carry = u16x8::<S>::splat(simd, 0);
    let mut max_vec = u16x8::<S>::splat(simd, 0);
    let mut out_len = 0usize;
    let out_cap = outliers.len();
    let (chunks, remainder) = counts.as_chunks_mut::<8>();
    for chunk in chunks {
        let raw = u16x8::<S>::from_slice(simd, chunk);
        max_vec = max_vec.max(raw);
        let gt_mask = raw.simd_gt(cap_v).to_bitmask();
        let mut scan = raw + raw.swizzle_dyn_precise(shift1);
        scan = scan + scan.swizzle_dyn_precise(shift2);
        scan = scan + scan.swizzle_dyn_precise(shift4);
        let starts = scan.swizzle_dyn_precise(shift1) + carry;
        starts.store_slice(chunk);
        carry += scan.swizzle_dyn_precise(last);
        if gt_mask != 0 {
            let mut bits = gt_mask;
            let raw_arr = raw.to_array();
            while bits != 0 {
                let lane = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if out_len < out_cap {
                    outliers[out_len] = (chunk[lane], raw_arr[lane]);
                }
                out_len += 1;
            }
        }
    }
    let mut largest = max_vec.reduce_max();
    let mut offset = carry.to_array()[0];
    for slot in remainder {
        let count = *slot;
        largest = largest.max(count);
        if count > MSD_K3_CAP {
            if out_len < out_cap {
                outliers[out_len] = (offset, count);
            }
            out_len += 1;
        }
        *slot = offset;
        offset = offset.wrapping_add(count);
    }
    (largest, out_len)
}

#[inline(always)]
fn prefix_sum_with<S: Simd>(simd: S, counts: &mut [u16]) -> u16 {
    const SHIFT1: [u8; 16] = [0xFF, 0xFF, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
    const SHIFT2: [u8; 16] = [0xFF, 0xFF, 0xFF, 0xFF, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const SHIFT4: [u8; 16] = [
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 1, 2, 3, 4, 5, 6, 7,
    ];
    const LAST: [u8; 16] = [
        14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15,
    ];
    let shift1 = u8x16::<S>::from_slice(simd, &SHIFT1);
    let shift2 = u8x16::<S>::from_slice(simd, &SHIFT2);
    let shift4 = u8x16::<S>::from_slice(simd, &SHIFT4);
    let last = u8x16::<S>::from_slice(simd, &LAST);
    let mut carry = u16x8::<S>::splat(simd, 0);
    let mut max_vec = u16x8::<S>::splat(simd, 0);
    let (chunks, remainder) = counts.as_chunks_mut::<8>();
    for chunk in chunks {
        let raw = u16x8::<S>::from_slice(simd, chunk);
        max_vec = max_vec.max(raw);
        let mut scan = raw + raw.swizzle_dyn_precise(shift1);
        scan = scan + scan.swizzle_dyn_precise(shift2);
        scan = scan + scan.swizzle_dyn_precise(shift4);
        let starts = scan.swizzle_dyn_precise(shift1) + carry;
        starts.store_slice(chunk);
        carry += scan.swizzle_dyn_precise(last);
    }
    let mut largest = max_vec.reduce_max();
    let mut offset = carry.to_array()[0];
    for slot in remainder {
        let count = *slot;
        largest = largest.max(count);
        *slot = offset;
        offset = offset.wrapping_add(count);
    }
    largest
}

/// Confirms ascending direct keys after an already encoded predecessor.
// Keep short scalar suffixes in the caller; see
// docs/design/evidence.md#shared-ordered-finishing-controls.
#[inline]
pub(crate) fn confirm_ascending<K: RadixKey>(values: &[K], previous: K::Encoded) -> bool {
    if values.len() < SIMD_MIN {
        return crate::engine::order::confirm_ascending(values, &mut Direct, previous);
    }
    previous <= values[0].encode() && first_inversion(values).is_none()
}

/// Offset of the first adjacent pair that descends in key order.
pub(crate) fn first_inversion<K: RadixKey>(values: &[K]) -> Option<usize> {
    dispatch!(Level::new(), simd => first_inversion_with(simd, values))
}

/// Scan under an already dispatched backend.
#[inline(always)]
fn first_inversion_with<S: Simd, K: RadixKey>(simd: S, values: &[K]) -> Option<usize> {
    if values.len() < SIMD_MIN {
        return crate::engine::order::by_key(values, &mut Direct);
    }
    let peel = PEEL.min(values.len() - 1);
    if let Some(index) = crate::engine::order::by_key(&values[..=peel], &mut Direct) {
        return Some(index);
    }
    scan_pairs(simd, &values[peel..]).map(|offset| offset + peel)
}

/// One scan for every direct encoding, using explicit fearless SIMD pairs.
#[inline(always)]
fn scan_pairs<S: Simd, K: RadixKey>(simd: S, values: &[K]) -> Option<usize> {
    let lanes = K::lanes::<S>();
    if lanes == 1 {
        return crate::engine::order::by_key(values, &mut Direct);
    }
    let pairs = values.len().saturating_sub(1);
    let block_len = 4 * lanes;
    let mut index = 0;
    while index + block_len <= pairs {
        // Combine four native comparison masks in SIMD registers so ordered
        // blocks pay one bitmask extraction without recomputing on a hit.
        // Write the four calls directly instead of `array::from_fn`, which
        // crosses a non-target-feature boundary and drops AVX2 inlining.
        let block = &values[index..=index + block_len];
        let m0 = K::pair_gt(simd, &block[..lanes], &block[1..1 + lanes]);
        let m1 = K::pair_gt(
            simd,
            &block[lanes..2 * lanes],
            &block[lanes + 1..2 * lanes + 1],
        );
        let m2 = K::pair_gt(
            simd,
            &block[2 * lanes..3 * lanes],
            &block[2 * lanes + 1..3 * lanes + 1],
        );
        let m3 = K::pair_gt(
            simd,
            &block[3 * lanes..4 * lanes],
            &block[3 * lanes + 1..4 * lanes + 1],
        );
        if ((m0 | m1) | (m2 | m3)).to_bitmask() != 0 {
            let masks = [m0, m1, m2, m3];
            for (vector, &mask) in masks.iter().enumerate() {
                let bits = mask.to_bitmask();
                if bits != 0 {
                    return Some(index + vector * lanes + bits.trailing_zeros() as usize);
                }
            }
        }
        index += block_len;
    }
    while index + lanes <= pairs {
        let bits = K::pair_gt(
            simd,
            &values[index..index + lanes],
            &values[index + 1..index + 1 + lanes],
        )
        .to_bitmask();
        if bits != 0 {
            return Some(index + bits.trailing_zeros() as usize);
        }
        index += lanes;
    }
    while index < pairs {
        if values[index].encode() > values[index + 1].encode() {
            return Some(index);
        }
        index += 1;
    }
    None
}

macro_rules! integer_key {
    ($($ty:ty),* $(,)?) => {$(
        impl SimdKey for $ty {
            type Vec<S: Simd> = <Self as SimdIntElement>::Native<S>;
            #[inline(always)] fn lanes<S: Simd>() -> usize { Self::Vec::<S>::LEN }
            #[inline(always)] fn max_lane<S: Simd>() -> Self { Self::MAX }
            #[inline(always)]
            fn load_encoded<S: Simd>(simd: S, slice: &[Self]) -> Self::Vec<S> {
                Self::Vec::<S>::from_slice(simd, slice)
            }
            #[inline(always)]
            fn store_decoded<S: Simd>(vec: Self::Vec<S>, slice: &mut [Self]) {
                vec.store_slice(slice);
            }
        }
    )*};
}
integer_key!(u8, u16, u32, u64, i8, i16, i32, i64);

macro_rules! pointer_key {
    ($(($ptr:ty, $fixed:ty)),* $(,)?) => {$(
        impl SimdKey for $ptr {
            type Vec<S: Simd> = <$fixed as SimdKey>::Vec<S>;
            #[inline(always)] fn lanes<S: Simd>() -> usize { <$fixed as SimdKey>::lanes::<S>() }
            #[inline(always)] fn max_lane<S: Simd>() -> $fixed { <$fixed as SimdKey>::max_lane::<S>() }
            #[inline(always)]
            fn load_encoded<S: Simd>(simd: S, slice: &[Self]) -> Self::Vec<S> {
                const { assert!(size_of::<$ptr>() == size_of::<$fixed>() && align_of::<$ptr>() == align_of::<$fixed>()) }
                // SAFETY: pointer-sized integers have the same size, alignment,
                // signed/two's-complement bit validity and shared-borrow
                // lifetimes as the selected fixed-width integer.
                let slice = unsafe {
                    core::slice::from_raw_parts(slice.as_ptr().cast::<$fixed>(), slice.len())
                };
                <$fixed as SimdKey>::load_encoded(simd, slice)
            }
            #[inline(always)]
            fn store_decoded<S: Simd>(vec: Self::Vec<S>, slice: &mut [Self]) {
                const { assert!(size_of::<$ptr>() == size_of::<$fixed>() && align_of::<$ptr>() == align_of::<$fixed>()) }
                // SAFETY: same layout, alignment, bit validity and exclusive
                // borrow lifetime as `$fixed`.
                let slice = unsafe {
                    core::slice::from_raw_parts_mut(slice.as_mut_ptr().cast::<$fixed>(), slice.len())
                };
                <$fixed as SimdKey>::store_decoded::<S>(vec, slice);
            }
        }
    )*};
}
#[cfg(target_pointer_width = "64")]
pointer_key!((usize, u64), (isize, i64));
#[cfg(target_pointer_width = "32")]
pointer_key!((usize, u32), (isize, i32));
#[cfg(target_pointer_width = "16")]
pointer_key!((usize, u16), (isize, i16));

macro_rules! float_key {
    ($(($f:ty, $u:ty)),* $(,)?) => {$(
        impl SimdKey for $f {
            type Vec<S: Simd> = <<Self as SimdFloatElement>::Native<S> as SimdFloat<S>>::Bits;
            #[inline(always)] fn lanes<S: Simd>() -> usize { <Self as SimdFloatElement>::Native::<S>::LEN }
            #[inline(always)] fn max_lane<S: Simd>() -> $u { <$u>::MAX }
            #[inline(always)]
            fn load_encoded<S: Simd>(simd: S, slice: &[Self]) -> Self::Vec<S> {
                let sign: Self::Vec<S> = ((1 as $u) << (<$u>::BITS - 1)).simd_into(simd);
                let zero: Self::Vec<S> = (0 as $u).simd_into(simd);
                let bits = <Self as SimdFloatElement>::Native::<S>::from_slice(simd, slice).to_bits();
                // The sign is zero or one; subtraction expands it to
                // zero or all ones, preserving total_cmp including NaN bits.
                bits ^ ((zero - (bits >> (<$u>::BITS - 1))) | sign)
            }
            #[inline(always)]
            fn store_decoded<S: Simd>(vec: Self::Vec<S>, slice: &mut [Self]) {
                let simd = vec.token();
                let sign: Self::Vec<S> = ((1 as $u) << (<$u>::BITS - 1)).simd_into(simd);
                let one: Self::Vec<S> = (1 as $u).simd_into(simd);
                // Encoded non-negatives have sign bit 1 (invert sign only);
                // encoded negatives have sign bit 0 (invert all bits).
                let bits = vec ^ (((vec >> (<$u>::BITS - 1)) - one) | sign);
                <Self as SimdFloatElement>::Native::<S>::from_bits(bits).store_slice(slice);
            }
        }
    )*};
}
float_key!((f32, u32), (f64, u64));

macro_rules! scalar_key {
    (NonZero: $($ty:ty),* $(,)?) => { $(scalar_key!(core::num::NonZero<$ty>);)* };
    (bytes: $($n:literal),* $(,)?) => { $(scalar_key!([u8; $n]);)* };
    ($($ty:ty),* $(,)?) => {$(
        impl SimdKey for $ty {
            type Vec<S: Simd> = S::u64s;
        }
    )*};
}
scalar_key!(bool, char, u128, i128);
scalar_key!(NonZero: u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize);
scalar_key!(bytes: 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);
#[cfg(not(any(
    target_pointer_width = "16",
    target_pointer_width = "32",
    target_pointer_width = "64"
)))]
scalar_key!(usize, isize);

macro_rules! tuple_simd_key {
    (@step [$($head:ident),+]; $last:ident $(, $rest:ident)*) => {
        impl<$($head: SimdKey,)+ $last: SimdKey> SimdKey for ($($head,)+ $last) {
            type Vec<S: Simd> = S::u64s;
        }
        tuple_simd_key!(@step [$($head,)+ $last]; $($rest),*);
    };
    (@step [$($head:ident),+];) => {};
}
tuple_simd_key!(@step [A]; B, C, D, E, F, G, H, I, J, K, L, M, N, O, P);

impl<K: RadixKey> SimdKey for core::cmp::Reverse<K> {
    type Vec<S: Simd> = K::Vec<S>;
    #[inline(always)]
    fn lanes<S: Simd>() -> usize {
        K::lanes::<S>()
    }
    #[inline(always)]
    fn max_lane<S: Simd>() -> <Self::Vec<S> as SimdBase<S>>::Element {
        K::max_lane::<S>()
    }

    #[inline(always)]
    fn load_encoded<S: Simd>(simd: S, slice: &[Self]) -> Self::Vec<S> {
        // SAFETY: Reverse<K> is repr(transparent) over K.
        let slice = unsafe { core::slice::from_raw_parts(slice.as_ptr().cast::<K>(), slice.len()) };
        // Bitwise complement strictly reverses unsigned, two's-complement
        // signed, and encoded-float order, and is its own inverse.
        !K::load_encoded(simd, slice)
    }

    #[inline(always)]
    fn store_decoded<S: Simd>(vec: Self::Vec<S>, slice: &mut [Self]) {
        // SAFETY: Reverse<K> is repr(transparent) over K.
        let slice =
            unsafe { core::slice::from_raw_parts_mut(slice.as_mut_ptr().cast::<K>(), slice.len()) };
        K::store_decoded::<S>(!vec, slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_sorted_scans<K: RadixKey>(mut values: Vec<K>) {
        use crate::engine::key::Unsigned;
        if let Some(first) = values.first() {
            assert!(confirm_ascending(&values, first.encode()));
            if let Some(larger) = values.iter().find(|value| value.encode() > first.encode()) {
                assert!(!confirm_ascending(&values, larger.encode()));
            }
        }
        for level in msd_levels() {
            // Reuse the scan fixtures for SIMD finishing's encoded load/store,
            // including exact float bits, scalar keys and nested Reverse.
            let (w, supported) = msd_info::<K>(level);
            let mut partitioned = values.clone();
            for bucket in partitioned.chunks_mut(usize::from(MSD_K3_CAP)) {
                bucket.reverse();
            }
            check_msd_k3(level, &partitioned, &[], supported && values.len() >= 2 * w);
            // Exercise register bitonic tiny sort on slices up to 4 * w.
            let tiny_len = values.len().min(4 * w);
            if tiny_len >= 2 {
                let mut tiny = values[..tiny_len].to_vec();
                tiny.reverse();
                let handled = dispatch!(level, simd => sort_tiny_with(simd, &mut tiny));
                let expect_tiny = dispatch!(level, simd => bitonic_supported::<_, K>(simd));
                assert_eq!(handled, expect_tiny, "level={level:?} len={tiny_len}");
                if handled {
                    assert_eq!(
                        tiny.iter()
                            .map(|k| k.encode().to_u128())
                            .collect::<Vec<_>>(),
                        values[..tiny_len]
                            .iter()
                            .map(|k| k.encode().to_u128())
                            .collect::<Vec<_>>(),
                    );
                }
            }
        }
        for level in [Level::baseline(), Level::new()] {
            assert_eq!(
                dispatch!(level, simd => first_inversion_with(simd, &values)),
                None
            );
            assert_eq!(first_inversion(&values), None);
            for index in 0..values.len().saturating_sub(1) {
                // Native tests move an inversion through every pair. Miri
                // keeps the peel, both 32- and 64-pair block edges and last
                // tail pair, for every encoding, backend and Reverse wrapper.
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
                    dispatch!(level, simd => first_inversion_with(simd, &values)),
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
            // One long slice reaches even a 64-pair vector plus its scalar tail.
            &[0, 1, 97]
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
                    check_sorted_scans(values);
                }
            )*};
        }
        check!(
            u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
        );
        macro_rules! check_reverse {
            ($($ty:ty),*) => {$(
                for &length in lengths {
                    let mut seed = 43u64;
                    let mut values: Vec<$ty> = (0..length).map(|_| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        seed as $ty
                    }).collect();
                    values.sort();
                    check_sorted_scans(values.iter().rev().copied().map(core::cmp::Reverse).collect());
                    check_sorted_scans(values.into_iter().map(|key| core::cmp::Reverse(core::cmp::Reverse(key))).collect());
                }
            )*};
        }
        check_reverse!(
            u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
        );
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
                K::lanes::<S>()
            }
            for level in [Level::baseline(), Level::new()] {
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
            &[0, 1, 97]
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
                    check_sorted_scans(
                        values
                            .into_iter()
                            .map(|key| core::cmp::Reverse(core::cmp::Reverse(key)))
                            .collect(),
                    );
                }
            }};
        }
        check!(f32, u32);
        check!(f64, u64);
    }

    #[test]
    fn earliest_of_multiple_inversions() {
        for level in [Level::baseline(), Level::new()] {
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
                    dispatch!(level, simd => first_inversion_with(simd, &keys)),
                    Some(first),
                    "level={level:?} first={first} later={later}"
                );
                let keys: Vec<_> = keys
                    .into_iter()
                    .map(|key| core::cmp::Reverse(!key))
                    .collect();
                assert_eq!(
                    dispatch!(level, simd => first_inversion_with(simd, &keys)),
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
                for level in [Level::baseline(), Level::new()] {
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
        use crate::engine::key::{ByKey, Extract};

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
                    ByKey(|key: &K| *key).insertion_sort(&mut scalar, budget),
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
                (K::lanes::<S>(), msd_supported::<S, K>(simd))
            }
            info::<_, K>(simd)
        })
    }

    fn check_msd_k3<K: RadixKey>(level: Level, src: &[K], outliers: &[(u16, u16)], eligible: bool) {
        use crate::engine::key::Unsigned;
        let encoded = |keys: &[K]| {
            keys.iter()
                .map(|k| k.encode().to_u128())
                .collect::<Vec<_>>()
        };
        let mut expected = encoded(src);
        if eligible {
            expected.sort();
        }
        let mut dst = src.to_vec();
        let result = dispatch!(level, simd => finish_msd_k3_with(simd, src, &mut dst, outliers));
        assert_eq!(
            result.is_some(),
            eligible,
            "level={level:?} len={} outliers={}",
            src.len(),
            outliers.len()
        );
        // Scalar encoding is bijective, including NaN payloads and signed zeros.
        if eligible {
            assert_eq!(encoded(&dst), expected);
        } else {
            assert_eq!(encoded(&dst), encoded(src));
        }
    }

    #[test]
    fn finish_msd_boundaries() {
        // Window geometry is independent of encoding; the scan fixtures above
        // exercise the individual encodings. Keep ordinary and wide lane counts.
        fn check<K: RadixKey>(make: impl Fn(usize) -> K) {
            for level in msd_levels() {
                let (w, supported) = msd_info::<K>(level);
                let lengths = [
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
                ];
                for len in lengths {
                    for bucket_len in [1usize, 2, 3] {
                        let mut keys: Vec<K> = (0..len).map(&make).collect();
                        for bucket in keys.chunks_mut(bucket_len) {
                            bucket.reverse();
                        }
                        check_msd_k3(level, &keys, &[], supported && len >= 2 * w);
                    }
                }
                if supported {
                    let len = 10 * w + 3;
                    let seg = (len / (4 * w)) * w;
                    // A worst-case 3-record bucket crosses every stream seam
                    // and tail boundary, at both starting parities.
                    for seam in [seg, 2 * seg, 3 * seg, 4 * seg, 4 * seg + w, len - w] {
                        for parity in [0, 1] {
                            let start = seam.saturating_sub(1 + parity);
                            let mut keys: Vec<K> = (0..len).map(&make).collect();
                            keys[start..(start + 3).min(len)].reverse();
                            check_msd_k3(level, &keys, &[], true);
                        }
                    }
                    // Mixed-size tail plus an outlier bucket sorted via bitonic network.
                    let mut mixed: Vec<K> = (0..len).map(&make).collect();
                    mixed[..3].reverse();
                    mixed[4 * seg + 2..(4 * seg + 5).min(len)].reverse();
                    let bitonic = dispatch!(level, simd => bitonic_supported::<_, K>(simd));
                    if bitonic {
                        let out_start = 4;
                        let out_len = (w + 3).min(len - out_start);
                        mixed[out_start..out_start + out_len].reverse();
                        check_msd_k3(level, &mixed, &[(out_start as u16, out_len as u16)], true);
                    } else {
                        check_msd_k3(level, &mixed, &[], true);
                    }
                }
            }
        }
        check(|i| i as u32);
        check(|i| i as u64);
        check(|i| (i / 8) as u8);
        let short = [2u32; SIMD_MIN - 1];
        let mut short_dst = short;
        assert!(finish_msd_k3(&short, &mut short_dst, &[]).is_none());
        assert_eq!(short_dst, short);
        let wide = [3u128; SIMD_MIN];
        let mut wide_dst = wide;
        assert!(finish_msd_k3(&wide, &mut wide_dst, &[]).is_none());
        assert_eq!(wide_dst, wide);
    }

    #[test]
    fn prefix_sum_outliers() {
        for length in [0, 1, 7, 8, 16, 257] {
            let counts: Vec<u16> = (0..length).map(|i| ((i * 5) % 6) as u16).collect();
            let mut expected_starts = Vec::with_capacity(length);
            let mut expected_outliers = Vec::new();
            let mut offset = 0u16;
            let mut expected_max = 0u16;
            for &c in &counts {
                expected_max = expected_max.max(c);
                if c > MSD_K3_CAP {
                    expected_outliers.push((offset, c));
                }
                expected_starts.push(offset);
                offset = offset.wrapping_add(c);
            }
            for level in msd_levels() {
                let mut actual = counts.clone();
                let mut out_buf = vec![(0u16, 0u16); length];
                let (largest, total) = dispatch!(
                    level,
                    simd => prefix_sum_and_outliers_with(simd, &mut actual, &mut out_buf)
                );
                assert_eq!(actual, expected_starts);
                assert_eq!(largest, expected_max);
                assert_eq!(total, expected_outliers.len());
                assert_eq!(&out_buf[..total], expected_outliers.as_slice());
            }
        }
    }
}
