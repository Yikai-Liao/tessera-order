// SPDX-License-Identifier: BSD-2-Clause

//! Bounded tile finishing owns scratch layout, cached classification and restoration.
//! Callers supply records, remaining variation and an extractor; raw pass pointers
//! and the live-copy guard never cross this boundary. The private leaf planner
//! consumes this module's cursor limits without depending on node execution.

pub(in crate::engine) mod plan;

use crate::engine::key::{self, Digit, Extract, PackedDigit, Unsigned};
use crate::engine::thresholds::{MAX_CURSOR_BYTES, MAX_TILE_RECORDS, insertion_limit};
use alloc::vec::Vec;
use core::mem::MaybeUninit;
use plan::{TilePlan, plan_tile};

/// Positions and cached bucket IDs used by tile passes.
pub(crate) type Cursor = u16;

/// Largest power-of-two table fitting the cursor budget.
pub(super) const MAX_DIGIT_BUCKETS: usize =
    1 << (MAX_CURSOR_BYTES / core::mem::size_of::<Cursor>()).ilog2();

/// Stack scratch budget for tiny radix leaves, avoiding global-allocator traffic
/// on short tiles (`<= 2 KiB`, e.g. 48–256 scalar keys or 48–128 keyed rows).
const INLINE_SCRATCH_BYTES: usize = 2048;

type InlineScratch = [u128; INLINE_SCRATCH_BYTES / core::mem::size_of::<u128>()];

/// Converts a byte budget once into the record capacity used by every route.
/// A tile holds at least one record and all its cursors must fit in Cursor.
pub(super) fn capacity<T>(tile_bytes: usize) -> usize {
    (tile_bytes / core::mem::size_of::<T>().max(1)).clamp(1, MAX_TILE_RECORDS)
}

/// Record-byte budget for finishing a complete parallel child as one tile.
/// Retains the largest former staged-tile allowance without tying capacity to
/// record width, root length, fan-out or a movement strategy.
#[cfg(feature = "rayon")]
const FINISH_TILE_BYTES: usize = 1024 * 1024;

/// Enlarges capacity only when the whole child fits both the byte budget and
/// the cursor representation, and — when finishing needs recursive MSD — fits
/// the `2 * MAX_DIGIT_BUCKETS` admission heuristic derived from the maximum
/// cursor-table size. Flat 1–2 pass LSD children (contiguous or packed) stay
/// eligible up to `FINISH_TILE_BYTES`.
#[cfg(feature = "rayon")]
pub(super) fn finishing_capacity<T>(len: usize, candidate: u128, ordinary: usize) -> usize {
    let max_len = capacity::<T>(FINISH_TILE_BYTES);
    if len <= max_len {
        let width = plan::tile_digit_bits(len, core::mem::size_of::<T>());
        let fits = len <= 2 * MAX_DIGIT_BUCKETS
            || candidate == 0
            || (candidate.count_ones() as usize) <= 2 * width
            || !matches!(plan_tile::<T>(len, candidate, false), TilePlan::Msd(_));
        if fits {
            return ordinary.max(len);
        }
    }
    ordinary
}

/// Reusable record scratch; each sort restores its complete record set before return.
pub(super) struct Scratch<T>(Vec<MaybeUninit<T>>);

pub(in crate::engine) trait TileDigit: Copy {
    fn width(self) -> usize;
    fn bucket<V: Unsigned>(self, key: V) -> usize;
}

impl TileDigit for Digit {
    #[inline(always)]
    fn width(self) -> usize {
        self.width
    }

    #[inline(always)]
    fn bucket<V: Unsigned>(self, key: V) -> usize {
        key.wrapping_shr_u32(self.shift as u32).to_usize() & ((1usize << self.width) - 1)
    }
}

impl TileDigit for PackedDigit {
    #[inline(always)]
    fn width(self) -> usize {
        self.width
    }

    #[inline(always)]
    fn bucket<V: Unsigned>(self, key: V) -> usize {
        self.extract(key)
    }
}

/// One stable counting pass: histogram, prefix sum, then scatter from `source`
/// to `destination`. Returns the size of the largest bucket.
///
/// Without `E::DETERMINISTIC`, the histogram stores each record's bucket and
/// the scatter reads it back, so a key function that changes its answer cannot
/// send two records to one slot. Otherwise the scatter recomputes the key.
///
/// # Safety
///
/// - `0 < len <= Cursor::MAX`.
/// - `source` holds `len` initialized records; `destination` has `len`
///   writable slots in a separate allocation.
/// - `cursor` has `MAX_DIGIT_BUCKETS` writable `Cursor` slots.
/// - Without `E::DETERMINISTIC`, `bucket_ids` has `len` aligned `Cursor` slots
///   disjoint from both record buffers and the cursor table.
/// - If `key` panics, `destination` holds a partial copy that must be neither
///   read nor dropped.
#[inline]
unsafe fn counting_pass<T, E: Extract<T>, D: TileDigit>(
    source: *const T,
    destination: *mut T,
    len: usize,
    digit: D,
    (cursor, bucket_ids): (*mut Cursor, *mut Cursor),
    extractor: &mut E,
    mut reset_pass: impl FnMut(&mut E),
) -> Cursor {
    // SAFETY: the caller supplies initialized source records, disjoint writable
    // output and cursor/cache storage as specified by this function's contract.
    unsafe {
        let buckets = 1usize << digit.width();
        reset_pass(extractor);
        if buckets * 4 <= MAX_DIGIT_BUCKETS && len >= 16 {
            // Four independent sub-histograms inside the existing stack cursor
            // buffer break store-to-load forwarding stalls on repeated keys.
            core::ptr::write_bytes(cursor, 0, 4 * buckets);
            let c0 = cursor;
            let c1 = cursor.add(buckets);
            let c2 = cursor.add(2 * buckets);
            let c3 = cursor.add(3 * buckets);
            let mut index = 0;
            let unrolled = len & !3;
            while index < unrolled {
                let b0 = digit.bucket(extractor.key(&*source.add(index)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index) = b0 as Cursor;
                }
                *c0.add(b0) += 1;

                let b1 = digit.bucket(extractor.key(&*source.add(index + 1)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index + 1) = b1 as Cursor;
                }
                *c1.add(b1) += 1;

                let b2 = digit.bucket(extractor.key(&*source.add(index + 2)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index + 2) = b2 as Cursor;
                }
                *c2.add(b2) += 1;

                let b3 = digit.bucket(extractor.key(&*source.add(index + 3)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index + 3) = b3 as Cursor;
                }
                *c3.add(b3) += 1;
                index += 4;
            }
            while index < len {
                let b = digit.bucket(extractor.key(&*source.add(index)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index) = b as Cursor;
                }
                *c0.add(b) += 1;
                index += 1;
            }
            let all = core::slice::from_raw_parts_mut(cursor, 4 * buckets);
            let (s01, s23) = all.split_at_mut(2 * buckets);
            let (s0, s1) = s01.split_at_mut(buckets);
            let (s2, s3) = s23.split_at_mut(buckets);
            for (((a, &b), &c), &d) in s0.iter_mut().zip(s1.iter()).zip(s2.iter()).zip(s3.iter()) {
                *a = a.wrapping_add(b).wrapping_add(c.wrapping_add(d));
            }
        } else if buckets * 2 <= MAX_DIGIT_BUCKETS && len >= 16 {
            core::ptr::write_bytes(cursor, 0, 2 * buckets);
            let c0 = cursor;
            let c1 = cursor.add(buckets);
            let mut index = 0;
            let unrolled = len & !1;
            while index < unrolled {
                let b0 = digit.bucket(extractor.key(&*source.add(index)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index) = b0 as Cursor;
                }
                *c0.add(b0) += 1;

                let b1 = digit.bucket(extractor.key(&*source.add(index + 1)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index + 1) = b1 as Cursor;
                }
                *c1.add(b1) += 1;
                index += 2;
            }
            if index < len {
                let b = digit.bucket(extractor.key(&*source.add(index)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index) = b as Cursor;
                }
                *c0.add(b) += 1;
            }
            let all = core::slice::from_raw_parts_mut(cursor, 2 * buckets);
            let (s0, s1) = all.split_at_mut(buckets);
            for (a, &b) in s0.iter_mut().zip(s1.iter()) {
                *a = a.wrapping_add(b);
            }
        } else {
            core::ptr::write_bytes(cursor, 0, buckets);
            for index in 0..len {
                let b = digit.bucket(extractor.key(&*source.add(index)));
                if !E::DETERMINISTIC {
                    *bucket_ids.add(index) = b as Cursor;
                }
                *cursor.add(b) += 1;
            }
        }
        // SAFETY: the caller guarantees `buckets` writable cursor slots.
        let starts = core::slice::from_raw_parts_mut(cursor, buckets);
        let largest = crate::engine::portable_simd::prefix_sum(starts);
        reset_pass(extractor);
        for index in 0..len {
            let record = source.add(index);
            let bucket = if E::DETERMINISTIC {
                digit.bucket(extractor.key(&*record))
            } else {
                // SAFETY: histogram initialized every cached classification before
                // any record was copied. Scatter runs no user code on this path.
                *bucket_ids.add(index) as usize
            };
            let slot = *cursor.add(bucket);
            *cursor.add(bucket) = slot.wrapping_add(1);
            // SAFETY: cached classifications or deterministic extractors give
            // disjoint output intervals that initialize every output slot `< len`.
            core::ptr::write(destination.add(slot as usize), core::ptr::read(record));
        }
        largest
    }
}

impl<T> Scratch<T> {
    /// Creates empty storage without allocating.
    pub(super) fn new() -> Self {
        Self(Vec::new())
    }

    /// Stably sorts a cursor-bounded slice, restoring its records on key panic.
    pub(super) fn sort<E: Extract<T>>(
        &mut self,
        records: &mut [T],
        varying: u128,
        extractor: &mut E,
    ) {
        let len = records.len();
        debug_assert!(len <= MAX_TILE_RECORDS);
        if len < 2 || varying == 0 {
            return;
        }
        let simd_msd = len >= crate::engine::portable_simd::SIMD_MIN && extractor.can_finish_msd();
        match plan_tile::<T>(len, varying, simd_msd) {
            TilePlan::Insertion => extractor.finish_insertion(records),
            TilePlan::Msd(digit) => {
                // When contiguous windows exceed two passes only because constant
                // bits stretch the span (`sparse_digits`), pack the varying bits
                // into one or two flat LSD passes instead of recursive MSD.
                let width = plan::tile_digit_bits(len, core::mem::size_of::<T>());
                let ones = varying.count_ones() as usize;
                if ones <= 2 * width
                    && matches!(plan_tile::<T>(len, varying, false), TilePlan::Msd(_))
                {
                    let mut counts = MaybeUninit::<[Cursor; MAX_DIGIT_BUCKETS]>::uninit();
                    if ones <= width {
                        let packed = PackedDigit::from_mask(varying);
                        self.counting_passes(records, &[packed], &mut counts, extractor);
                    } else {
                        let hi = PackedDigit::top_bits(varying, ones / 2);
                        let lo = PackedDigit::from_mask(varying ^ hi.mask);
                        self.counting_passes(records, &[hi, lo], &mut counts, extractor);
                    }
                } else {
                    self.partition_tile::<_>(records, digit, varying, extractor);
                }
            }
            TilePlan::Lsd { digits, passes } => {
                // A terminal digit can count interchangeable keys without scratch.
                let digit = digits[0];
                if passes == 1
                    && key::try_count_window::<T, E>(records, digit.shift, digit.width, false)
                {
                    return;
                }
                let mut counts = MaybeUninit::<[Cursor; MAX_DIGIT_BUCKETS]>::uninit();
                self.counting_passes(records, &digits[..passes], &mut counts, extractor);
            }
        }
    }

    /// Finishes a cursor-bounded child within `candidate`. Insertion-sized
    /// children skip the variation scan; node and tile partitions share this rule.
    pub(super) fn finish_child<E: Extract<T>>(
        &mut self,
        records: &mut [T],
        candidate: u128,
        extractor: &mut E,
    ) {
        debug_assert!(records.len() <= MAX_TILE_RECORDS);
        if candidate == 0 || records.len() < 2 {
            return;
        }
        if records.len() > insertion_limit::<T>() {
            let varying = extractor.scan_varying_bits(records, candidate);
            self.sort::<_>(records, varying, extractor);
        } else {
            extractor.finish_insertion(records);
        }
    }

    /// Reserves `len` scratch records and, when bucket IDs are cached, `len`
    /// aligned `Cursor` slots after them.
    fn reserve_scratch<E: Extract<T>>(&mut self, len: usize) -> (*mut T, *mut Cursor) {
        if !E::DETERMINISTIC {
            let bytes = core::mem::size_of::<T>();
            let extra = (len * core::mem::size_of::<Cursor>() + core::mem::align_of::<Cursor>()
                - 1)
            .div_ceil(bytes);
            let required = len
                .checked_add(extra)
                .expect("tile scratch capacity overflow");
            if self.0.capacity() < required {
                self.0.reserve_exact(required - self.0.len());
            }
        }
        if self.0.len() < len {
            self.0.reserve_exact(len - self.0.len());
            self.0.resize_with(len, MaybeUninit::<T>::uninit);
        }
        let records = self.0.as_mut_ptr().cast::<T>();
        let ids = if !E::DETERMINISTIC {
            // SAFETY: capacity includes len records followed by 2*len+1 bytes.
            // The allocation includes worst-case alignment padding after records.
            unsafe {
                let start = records.add(len).cast::<u8>();
                start
                    .add(start.align_offset(core::mem::align_of::<Cursor>()))
                    .cast::<Cursor>()
            }
        } else {
            core::ptr::null_mut()
        };
        (records, ids)
    }

    /// Runs one stable counting pass per digit, the last digit first, and
    /// returns the largest bucket of the first digit.
    #[inline(always)]
    pub(super) fn counting_passes<E: Extract<T>, D: TileDigit>(
        &mut self,
        records: &mut [T],
        digits: &[D],
        cursor: &mut MaybeUninit<[Cursor; MAX_DIGIT_BUCKETS]>,
        extractor: &mut E,
    ) -> Cursor {
        self.counting_passes_with(records, digits, cursor, extractor, |_| {})
    }

    /// [`Self::counting_passes`] with an explicit pass-reset hook for sequential
    /// slice-backed extractors (`distribution.rs`).
    #[inline(always)]
    pub(super) fn counting_passes_with<E: Extract<T>, D: TileDigit>(
        &mut self,
        records: &mut [T],
        digits: &[D],
        cursor: &mut MaybeUninit<[Cursor; MAX_DIGIT_BUCKETS]>,
        extractor: &mut E,
        mut reset_pass: impl FnMut(&mut E),
    ) -> Cursor {
        let len = records.len();
        debug_assert!(len <= MAX_TILE_RECORDS);
        // Declare `inline` before `guard` so `RestoreTile::drop` copies records
        // back before `inline` leaves scope on return or unwind.
        let mut inline = MaybeUninit::<InlineScratch>::uninit();
        let record_bytes = len.saturating_mul(core::mem::size_of::<T>());
        let needed_bytes = if E::DETERMINISTIC {
            record_bytes
        } else {
            record_bytes
                .saturating_add(core::mem::align_of::<Cursor>() - 1)
                .saturating_add(len.saturating_mul(core::mem::size_of::<Cursor>()))
        };
        let (scratch, bucket_ids) = if self.0.capacity() == 0
            && core::mem::align_of::<T>() <= core::mem::align_of::<InlineScratch>()
            && needed_bytes <= INLINE_SCRATCH_BYTES
        {
            let base = inline.as_mut_ptr().cast::<u8>();
            let scratch = base.cast::<T>();
            let ids = if !E::DETERMINISTIC {
                // SAFETY: `needed_bytes <= INLINE_SCRATCH_BYTES` reserves `len`
                // records plus worst-case `Cursor` alignment padding and `len` IDs
                // inside the same `inline` allocation.
                unsafe {
                    let start = base.add(record_bytes);
                    start
                        .add(start.align_offset(core::mem::align_of::<Cursor>()))
                        .cast::<Cursor>()
                }
            } else {
                core::ptr::null_mut()
            };
            (scratch, ids)
        } else {
            self.reserve_scratch::<E>(len)
        };
        let cursor = cursor.as_mut_ptr().cast::<Cursor>();
        let tile = records.as_mut_ptr();
        let mut guard = RestoreTile {
            tile,
            len,
            source: tile,
        };
        let mut destination = scratch;
        let mut largest = 0;
        for &digit in digits.iter().rev() {
            // SAFETY: scratch and tile are disjoint len-slot buffers, and the
            // guard's source holds the records. Cached IDs use the reserved
            // tail. Extract::DETERMINISTIC guarantees safe re-evaluation
            // whenever classification caching is disabled.
            largest = unsafe {
                counting_pass::<T, E, D>(
                    guard.source,
                    destination,
                    len,
                    digit,
                    (cursor, bucket_ids),
                    extractor,
                    &mut reset_pass,
                )
            };
            // Only a completed pass makes its output the live record set.
            core::mem::swap(&mut guard.source, &mut destination);
        }
        largest
    }

    /// Partitions a tile through scratch, then finishes each bucket.
    fn partition_tile<E: Extract<T>>(
        &mut self,
        records: &mut [T],
        digit: Digit,
        varying: u128,
        extractor: &mut E,
    ) {
        let len = records.len();
        let mut counts = MaybeUninit::<[Cursor; MAX_DIGIT_BUCKETS]>::uninit();
        let largest = self.counting_passes(records, &[digit], &mut counts, extractor);
        if largest <= 1 || extractor.finish_msd(records, largest as usize) {
            return;
        }
        // With insertion-sized buckets, whole-tile insertion has the same inversion
        // count as separate bucket sorts and skips the boundary walk.
        if largest as usize <= insertion_limit::<T>() {
            extractor.finish_insertion(records);
            return;
        }
        // Read boundaries from the completed cursors; recomputing them from keys
        // measured 48% slower when there was roughly one bucket per record.
        let candidate = varying & !digit.mask::<E::Value>().to_u128();
        // SAFETY: a completed pass initialized exactly this cursor prefix.
        let ends = unsafe {
            core::slice::from_raw_parts(counts.as_ptr().cast::<Cursor>(), 1usize << digit.width)
        };
        let mut start = 0;
        for &end in ends {
            let end = end as usize;
            debug_assert!(start <= end && end <= len);
            if end > start + 1 {
                self.finish_child::<_>(&mut records[start..end], candidate, extractor);
            }
            start = end;
        }
    }
}

/// Tracks which buffer holds the records of a tile between counting passes.
///
/// `source` points at the records written by the last completed pass, either
/// the tile itself or scratch. On drop, including during a key-function panic,
/// records in scratch are copied back so the tile again owns all of them.
struct RestoreTile<T> {
    tile: *mut T,
    len: usize,
    source: *mut T,
}

impl<T> Drop for RestoreTile<T> {
    fn drop(&mut self) {
        if self.source != self.tile {
            // SAFETY: source holds initialized records in scratch; tile holds
            // Copy values or stale non-Copy bytes. The allocations do not overlap.
            unsafe {
                core::ptr::copy_nonoverlapping(self.source, self.tile, self.len);
            }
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
            scratch.sort(
                &mut records,
                255,
                &mut key::KeyHalf::<_, SHIFT>(key::Direct),
            );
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
    fn sparse_digit_tiles_finish_in_packed_lsd_passes() {
        let mask = 0x5555_5555_5555_5555u64 >> 8; // 28 alternating varying bits
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let len = if cfg!(miri) { 97 } else { 4096 };
        let mut rows: Vec<(u64, usize)> = (0..len)
            .map(|id| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                (state & mask, id)
            })
            .collect();
        let mut expected = rows.clone();
        expected.sort_by_key(|r| r.0);
        Scratch::new().sort(
            &mut rows,
            u128::from(mask),
            &mut ByKey(|r: &(u64, usize)| r.0),
        );
        assert_eq!(rows, expected);
    }

    #[test]
    fn changing_keys_finish_tile() {
        // Keep a late varying witness after 128 constant child-scan keys.
        // Miri must retain that suffix, not just exceed the insertion leaf.
        let len = if cfg!(miri) { 193 } else { 1000 };
        let mut records: Vec<_> = (0..len).collect();
        let mut scratch = Scratch::new();
        let mut calls = 0;
        let mut changed = false;
        // Each histogram puts all records in one bucket. The following child
        // scan reintroduces every bit, including the consumed partition digit.
        // Tiles do not sample; the 128-key delay tests a late scan witness.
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
        scratch.sort::<_>(&mut records, u64::MAX as u128, &mut extractor);
        assert!(changed, "fixture never supplied a varying key");
        records.sort_unstable();
        assert_eq!(records, (0..len).collect::<Vec<_>>());
    }

    /// Narrowing must retain callback caching through both scatter and recovery.
    fn check_narrowed_callback<const SHIFT: usize>() {
        for panic_at in [None, Some(33)] {
            let mut values: Vec<_> = (0..65).collect();
            let mut records: Vec<_> = values.iter_mut().enumerate().collect();
            let mut calls = 0u128;
            let key = ByKey(|_: &(usize, &mut usize)| {
                calls += 1;
                assert_ne!(Some(calls), panic_at);
                calls << SHIFT
            });
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Scratch::new().partition_tile::<_>(
                    &mut records,
                    Digit { shift: 0, width: 6 },
                    63,
                    &mut crate::engine::key::KeyHalf::<_, SHIFT>(key),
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
        // Cover both inline stack scratch (65 records) and heap scratch (700 records).
        let lengths: &[usize] = if cfg!(miri) { &[65, 520] } else { &[65, 700] };
        let width = if cfg!(miri) { 6 } else { 14 };
        let mask = (1u16 << width) - 1;
        for &len in lengths {
            let mut records: Vec<_> = (0..len as u16)
                .map(|id| {
                    let bits = (id.wrapping_mul(251) & mask).to_le_bytes();
                    Odd([bits[0], bits[1], id as u8])
                })
                .collect();
            let mut expected = records.clone();
            expected.sort_by_key(|x| u16::from_le_bytes([x.0[0], x.0[1]]));
            let mut scratch = Scratch::new();
            let mut key = ByKey(|x: &Odd| u16::from_le_bytes([x.0[0], x.0[1]]));
            scratch.partition_tile::<_>(
                &mut records,
                Digit { shift: 0, width },
                u128::from(mask),
                &mut key,
            );
            assert_eq!(records, expected);
        }
    }
}
