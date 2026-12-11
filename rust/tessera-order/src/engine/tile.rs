// SPDX-License-Identifier: BSD-2-Clause

//! Bounded tile planning and finishing: scratch layout, cached classification and restoration.

use crate::engine::{
    key::{self, Digit, Extract, Unsigned},
    order,
    refine::{TieSink, finish_sorted_ties},
    thresholds::{MAX_CURSOR_BYTES, MAX_TILE_RECORDS, insertion_limit},
};
use alloc::vec::Vec;
use core::{mem::MaybeUninit, ptr};

pub(crate) type Cursor = u16;
pub(super) const MAX_DIGIT_BUCKETS: usize = 1 << (MAX_CURSOR_BYTES / size_of::<Cursor>()).ilog2();
const MAX_TILE_DIGIT_BITS: usize = MAX_DIGIT_BUCKETS.ilog2() as usize;
#[cfg(feature = "rayon")]
const FINISH_TILE_BYTES: usize = 1024 * 1024;

pub(in crate::engine) enum TilePlan {
    Insertion,
    Msd(Digit),
    Lsd { digits: [Digit; 2], passes: usize },
}

pub(in crate::engine) fn top_window(remaining: u128, width: usize) -> (Digit, u128) {
    let high = remaining.ilog2() as usize;
    let window = u128::MAX << (high + 1).saturating_sub(width);
    let low = (remaining & window).trailing_zeros() as usize;
    (Digit::new(low, high - low + 1), window)
}

pub(in crate::engine) fn plan_digits(
    varying: u128,
    width: usize,
    len: usize,
    simd_msd: bool,
) -> TilePlan {
    let (high, window) = top_window(varying, width);
    let remaining = varying & !window;
    if remaining == 0 {
        return TilePlan::Lsd {
            digits: [high; 2],
            passes: 1,
        };
    }
    let (low, _) = top_window(remaining, 128);
    if low.width > width {
        return TilePlan::Msd(high);
    }
    let (mut digits, mut slots) = ([high, low], (1 << high.width) + (1 << low.width));
    for hw in 1..high.width {
        let (h, win) = top_window(varying, hw);
        let (l, _) = top_window(varying & !win, 128);
        if l.width <= width {
            let cost = (1usize << h.width) + (1usize << l.width);
            if cost < slots {
                (digits, slots) = ([h, l], cost);
            }
        }
    }
    if simd_msd && (1usize << high.width) >= len && slots > (1usize << high.width) {
        TilePlan::Msd(high)
    } else {
        TilePlan::Lsd { digits, passes: 2 }
    }
}

#[inline]
fn plan_tile<T>(len: usize, varying: u128, simd_msd: bool) -> TilePlan {
    if len <= insertion_limit::<T>() {
        return TilePlan::Insertion;
    }
    let widest = (len.saturating_mul(size_of::<T>()) / size_of::<Cursor>())
        .max(1)
        .ilog2() as usize;
    let width = widest
        .min(len.max(1).ilog2() as usize + 2)
        .clamp(6, MAX_TILE_DIGIT_BITS);
    plan_digits(varying, width, len, simd_msd)
}

pub(super) fn capacity<T>(tile_bytes: usize) -> usize {
    (tile_bytes / size_of::<T>().max(1)).clamp(1, MAX_TILE_RECORDS)
}

#[cfg(feature = "rayon")]
pub(super) fn finishing_capacity<T>(len: usize, candidate: u128, ordinary: usize) -> usize {
    let fits = len <= capacity::<T>(FINISH_TILE_BYTES)
        && (len <= 2 * MAX_DIGIT_BUCKETS
            || candidate == 0
            || !matches!(plan_tile::<T>(len, candidate, false), TilePlan::Msd(_)));
    if fits { ordinary.max(len) } else { ordinary }
}

pub(super) struct Scratch<T>(Vec<MaybeUninit<T>>);

#[inline]
unsafe fn counting_pass<T, E: Extract<T>>(
    source: *const T,
    destination: *mut T,
    len: usize,
    digit: Digit,
    cursor: *mut Cursor,
    bucket_ids: *mut Cursor,
    extractor: &mut E,
) -> Cursor {
    // SAFETY: caller provides initialized `source`, disjoint `destination`, and valid `cursor`/`bucket_ids`.
    unsafe {
        let mask = digit.mask::<E::Value>();
        let (shift, buckets) = (E::Value::from_usize(digit.shift), 1usize << digit.width);
        ptr::write_bytes(cursor, 0, buckets);
        for i in 0..len {
            let b = ((extractor.key(&*source.add(i)) & mask) >> shift).to_usize();
            if !E::PURE_KEY {
                *bucket_ids.add(i) = b as Cursor;
            }
            *cursor.add(b) += 1;
        }
        let s = core::slice::from_raw_parts_mut(cursor, buckets);
        let largest = crate::engine::portable_simd::prefix_sum(s);
        for i in 0..len {
            let rec = source.add(i);
            let b = if E::PURE_KEY {
                ((extractor.key(&*rec) & mask) >> shift).to_usize()
            } else {
                *bucket_ids.add(i) as usize
            };
            let slot = *cursor.add(b);
            *cursor.add(b) = slot.wrapping_add(1);
            ptr::write(destination.add(slot as usize), ptr::read(rec));
        }
        largest
    }
}

impl<T> Scratch<T> {
    pub(super) fn new() -> Self {
        Self(Vec::new())
    }

    pub(super) fn sort<E: Extract<T>, S: TieSink<T>>(
        &mut self,
        records: &mut [T],
        varying: u128,
        ext: &mut E,
        ties: &mut S,
    ) {
        let len = records.len();
        if len < 2 {
            return;
        }
        if varying == 0 {
            return ties.finish_equal(records);
        }
        let msd = const { !S::ACTIVE }
            && E::DIRECT.and_then(|d| d.msd).is_some_and(|f| {
                (crate::engine::portable_simd::SIMD_MIN..=1usize << MAX_TILE_DIGIT_BITS)
                    .contains(&len)
                    && f(records, 0)
            });
        match plan_tile::<T>(len, varying, msd) {
            TilePlan::Insertion => {
                order::finish_insertion(records, ext);
                finish_sorted_ties(records, ext, ties);
            }
            TilePlan::Msd(digit) => self.partition_tile::<_, _>(records, digit, varying, ext, ties),
            TilePlan::Lsd { digits, passes } => {
                if const { !S::ACTIVE } && key::try_count_window::<T, E>(records, varying, false) {
                    return;
                }
                let largest = self.lsd_passes(records, &digits[..passes], ext) as usize;
                if const { S::ACTIVE } && (passes > 1 || largest >= 2) {
                    finish_sorted_ties(records, ext, ties);
                }
            }
        }
    }

    #[inline(never)]
    pub(super) fn lsd_passes<E: Extract<T>>(
        &mut self,
        r: &mut [T],
        d: &[Digit],
        ext: &mut E,
    ) -> Cursor {
        let mut c = MaybeUninit::<[Cursor; MAX_DIGIT_BUCKETS]>::uninit();
        self.counting_passes(r, d, c.as_mut_ptr().cast(), ext)
    }

    pub(super) fn finish_child<E: Extract<T>, S: TieSink<T>>(
        &mut self,
        records: &mut [T],
        candidate: u128,
        ext: &mut E,
        ties: &mut S,
    ) {
        if records.len() < 2 {
            return;
        }
        if candidate == 0 {
            return ties.finish_equal(records);
        }
        if records.len() > insertion_limit::<T>() {
            self.sort::<_, _>(
                records,
                order::scan_varying_bits(records, candidate, ext),
                ext,
                ties,
            );
        } else {
            order::finish_insertion(records, ext);
            finish_sorted_ties(records, ext, ties);
        }
    }

    fn reserve_scratch<E: Extract<T>>(&mut self, len: usize) -> (*mut T, *mut Cursor) {
        let tail = if E::PURE_KEY {
            0
        } else {
            (len * size_of::<Cursor>() + align_of::<Cursor>() - 1).div_ceil(size_of::<T>())
        };
        let req = len.checked_add(tail).expect("tile scratch overflow");
        if self.0.capacity() < req {
            self.0.reserve_exact(req - self.0.len());
        }
        if self.0.len() < len {
            // SAFETY: `capacity() >= req >= len` and `MaybeUninit<T>` needs no initialization.
            unsafe { self.0.set_len(len) };
        }
        let base = self.0.as_mut_ptr().cast::<T>();
        let ids = if !E::PURE_KEY {
            // SAFETY: capacity holds `len` records plus aligned `Cursor` tail.
            unsafe {
                let p = base.add(len).cast::<u8>();
                p.add(p.align_offset(align_of::<Cursor>())).cast::<Cursor>()
            }
        } else {
            ptr::null_mut()
        };
        (base, ids)
    }

    #[inline(always)]
    fn counting_passes<E: Extract<T>>(
        &mut self,
        records: &mut [T],
        digits: &[Digit],
        cur: *mut Cursor,
        ext: &mut E,
    ) -> Cursor {
        let len = records.len();
        let (mut dest, ids) = self.reserve_scratch::<E>(len);
        let tile = records.as_mut_ptr();
        let mut guard = RestoreTile {
            tile,
            len,
            source: tile,
        };
        let mut largest = 0;
        for &d in digits.iter().rev() {
            // SAFETY: `guard.source` and `dest` are disjoint `len`-record buffers.
            largest = unsafe { counting_pass::<T, E>(guard.source, dest, len, d, cur, ids, ext) };
            core::mem::swap(&mut guard.source, &mut dest);
        }
        largest
    }

    #[inline(always)]
    fn partition_tile<E: Extract<T>, S: TieSink<T>>(
        &mut self,
        records: &mut [T],
        digit: Digit,
        varying: u128,
        ext: &mut E,
        ties: &mut S,
    ) {
        if digit.width <= 9 {
            self.partition_with::<512, E, S>(records, digit, varying, ext, ties);
        } else {
            self.partition_with::<MAX_DIGIT_BUCKETS, E, S>(records, digit, varying, ext, ties);
        }
    }

    #[inline(never)]
    fn partition_with<const N: usize, E: Extract<T>, S: TieSink<T>>(
        &mut self,
        records: &mut [T],
        digit: Digit,
        varying: u128,
        ext: &mut E,
        ties: &mut S,
    ) {
        let mut counts = MaybeUninit::<[Cursor; N]>::uninit();
        let largest =
            self.counting_passes(records, &[digit], counts.as_mut_ptr().cast(), ext) as usize;
        if largest <= 1
            || (const { !S::ACTIVE }
                && E::DIRECT
                    .and_then(|d| d.msd)
                    .is_some_and(|f| f(records, largest)))
        {
            return;
        }
        if largest <= insertion_limit::<T>() {
            order::finish_insertion(records, ext);
            finish_sorted_ties(records, ext, ties);
            return;
        }
        let (candidate, mut start) = (varying & !digit.mask::<E::Value>().to_u128(), 0);
        // SAFETY: `counting_passes` initialized `1 << digit.width` cursor ends.
        let ends = unsafe {
            core::slice::from_raw_parts(counts.as_ptr().cast::<Cursor>(), 1usize << digit.width)
        };
        for &end in ends {
            let end = end as usize;
            if end > start + 1 {
                self.finish_child::<_, _>(&mut records[start..end], candidate, ext, ties);
            }
            start = end;
        }
    }
}

struct RestoreTile<T> {
    tile: *mut T,
    len: usize,
    source: *mut T,
}

impl<T> Drop for RestoreTile<T> {
    fn drop(&mut self) {
        if self.source != self.tile {
            // SAFETY: `source` holds the live records in disjoint scratch.
            unsafe { ptr::copy_nonoverlapping(self.source, self.tile, self.len) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::key::ByKey;

    #[test]
    #[cfg(feature = "rayon")]
    fn finishing_capacity_bounds_the_whole_child() {
        fn check<T>() {
            let ordinary = capacity::<T>(crate::engine::thresholds::TILE_BYTES);
            let limit = capacity::<T>(FINISH_TILE_BYTES);
            let msd_limit = limit.min(2 * MAX_DIGIT_BUCKETS);
            for len in [
                0,
                ordinary,
                ordinary + 1,
                msd_limit,
                msd_limit + 1,
                limit,
                limit + 1,
            ] {
                let expected_flat = if len <= limit {
                    ordinary.max(len)
                } else {
                    ordinary
                };
                assert_eq!(finishing_capacity::<T>(len, 0xff, ordinary), expected_flat);
                let expected_msd = if len <= msd_limit {
                    ordinary.max(len)
                } else {
                    ordinary
                };
                assert_eq!(
                    finishing_capacity::<T>(len, u64::MAX as u128, ordinary),
                    expected_msd
                );
            }
        }
        check::<u64>();
        check::<[u8; 128]>();
    }

    #[test]
    fn terminal_tiles_keep_the_omitted_key_half_without_scratch() {
        fn check<const SHIFT: usize>() {
            let mask = 255u128 << SHIFT;
            let base = 0x73a5_491b_c621_d8e0_2b93_a3f7_1d05_0000u128 & !mask;
            let mut records: Vec<_> = (0..129)
                .map(|index| base | (((index * 37) as u128) << SHIFT & mask))
                .collect();
            let mut expected = records.clone();
            expected.sort();
            let mut scratch = Scratch::new();
            scratch.sort(&mut records, mask, &mut key::Direct, &mut ());
            assert_eq!(records, expected);
            assert!(
                scratch.0.is_empty(),
                "terminal keys should not be scattered"
            );
        }
        check::<0>();
        check::<64>();
    }

    #[test]
    fn changing_keys_finish_tile() {
        let len = if cfg!(miri) { 193 } else { 1000 };
        let mut records: Vec<_> = (0..len).collect();
        let mut scratch = Scratch::new();
        let mut calls = 0;
        let mut changed = false;
        let constant_calls = 128 + records.len();
        let mut extractor = ByKey(|_: &u64| {
            assert!(calls < 12_000, "tile recursion did not make progress");
            let phase = calls % (constant_calls + 65);
            calls += 1;
            if phase < constant_calls || phase.is_multiple_of(2) {
                0
            } else {
                changed = true;
                u64::MAX
            }
        });
        scratch.sort::<_, _>(&mut records, u64::MAX as u128, &mut extractor, &mut ());
        assert!(changed, "fixture never supplied a varying key");
        records.sort_unstable();
        assert_eq!(records, (0..len).collect::<Vec<_>>());
    }

    fn check_narrowed_callback<const SHIFT: usize>() {
        for panic_at in [None, Some(33)] {
            let mut values: Vec<_> = (0..65).collect();
            let mut records: Vec<_> = values.iter_mut().enumerate().collect();
            let mut calls = 0u128;
            let mut key = ByKey(|_: &(usize, &mut usize)| {
                calls += 1;
                assert_ne!(Some(calls), panic_at);
                calls << SHIFT
            });
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Scratch::new().partition_tile::<_, _>(
                    &mut records,
                    Digit::new(SHIFT, 6),
                    63u128 << SHIFT,
                    &mut key,
                    &mut (),
                );
            }));
            assert_eq!(result.is_err(), panic_at.is_some());
            records.sort_by_key(|record| record.0);
            for (id, (original, value)) in records.iter_mut().enumerate() {
                assert_eq!(id, *original);
                assert_eq!(id, **value);
                **value += 65;
            }
            drop(records);
            assert_eq!(values, (65..130).collect::<Vec<_>>());
        }
    }

    #[test]
    fn narrowed_callbacks_preserve_borrowed_records() {
        check_narrowed_callback::<0>();
        check_narrowed_callback::<64>();
    }

    #[test]
    fn cache_tail_after_odd_records() {
        #[derive(Clone, Debug, PartialEq, Eq)]
        struct Odd([u8; 3]);
        let width = if cfg!(miri) { 6 } else { 14 };
        let mask = (1u16 << width) - 1;
        let mut records: Vec<_> = (0..65u16)
            .map(|id| {
                let bits = ((id * 251) & mask).to_le_bytes();
                Odd([bits[0], bits[1], id as u8])
            })
            .collect();
        let mut expected = records.clone();
        expected.sort_by_key(|x| u16::from_le_bytes([x.0[0], x.0[1]]));
        let mut scratch = Scratch::new();
        let mut key = ByKey(|x: &Odd| u16::from_le_bytes([x.0[0], x.0[1]]));
        scratch.partition_tile::<_, _>(
            &mut records,
            Digit::new(0, width),
            u128::from(mask),
            &mut key,
            &mut (),
        );
        assert_eq!(records, expected);
    }

    #[test]
    fn wide_gap_u128_digit_search_does_not_overflow_shift() {
        let varying = (1u128 << 122) | (1u128 << 115) | (1u128 << 4);
        assert!(matches!(
            plan_digits(varying, 10, 64, false),
            TilePlan::Lsd { passes: 2, .. }
        ));
    }
}
