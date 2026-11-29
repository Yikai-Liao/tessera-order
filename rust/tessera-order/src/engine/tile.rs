// SPDX-License-Identifier: BSD-2-Clause

//! Bounded tile finishing owns scratch layout, cached classification and restoration.
//! Callers supply records, remaining variation and an extractor; raw pass pointers
//! and the live-copy guard never cross this boundary. The private leaf planner
//! consumes this module's cursor limits without depending on node execution.

mod plan;

use crate::engine::key::{self, Digit, Extract, Unsigned};
use crate::engine::order::scan_varying_bits;
use crate::engine::thresholds::{MAX_CURSOR_BYTES, MAX_TILE_RECORDS, insertion_limit};
use alloc::vec::Vec;
use core::mem::MaybeUninit;
use plan::{TilePlan, plan_tile};

/// Positions and cached bucket IDs used by tile passes.
pub(crate) type Cursor = u16;

/// Largest power-of-two table fitting the cursor budget.
pub(super) const MAX_DIGIT_BUCKETS: usize =
    1 << (MAX_CURSOR_BYTES / core::mem::size_of::<Cursor>()).ilog2();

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
/// the cursor representation. Larger nodes keep ordinary descendant tiles.
#[cfg(feature = "rayon")]
pub(super) fn finishing_capacity<T>(len: usize, ordinary: usize) -> usize {
    if len <= capacity::<T>(FINISH_TILE_BYTES) {
        ordinary.max(len)
    } else {
        ordinary
    }
}

/// Reusable record scratch; each sort restores its complete record set before return.
pub(super) struct Scratch<T>(Vec<MaybeUninit<T>>);

/// One stable counting pass: histogram, prefix sum, then scatter from `source`
/// to `destination`. Returns the size of the largest bucket.
///
/// Without `E::DIRECT`, the histogram stores each record's bucket and the scatter
/// reads it back, so a key function that changes its answer cannot send two
/// records to one slot. Otherwise the scatter recomputes the key.
///
/// # Safety
///
/// - `0 < len <= Cursor::MAX`.
/// - `source` holds `len` initialized records; `destination` has `len`
///   writable slots in a separate allocation.
/// - `cursor` has `MAX_DIGIT_BUCKETS` writable `Cursor` slots.
/// - Without `E::DIRECT`, `bucket_ids` has `len` aligned `Cursor` slots
///   disjoint from both record buffers and the cursor table.
/// - If `key` panics, `destination` holds a partial copy that must be neither
///   read nor dropped.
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
    // SAFETY: the caller supplies initialized source records, disjoint writable
    // output and cursor/cache storage as specified by this function's contract.
    unsafe {
        let mask = digit.mask::<E::Value>();
        let shift = E::Value::from_usize(digit.shift);
        let buckets = 1usize << digit.width;
        for slot in 0..buckets {
            // SAFETY: the caller guarantees room for `buckets` entries.
            *cursor.add(slot) = 0;
        }
        for index in 0..len {
            // SAFETY: the caller guarantees `len` initialized records.
            let key = extractor.key(&*source.add(index));
            let bucket = ((key & mask) >> shift).to_usize();
            if E::DIRECT.is_none() {
                // SAFETY: the caller supplies len aligned Cursor slots.
                *bucket_ids.add(index) = bucket as Cursor;
            }
            // SAFETY: the digit mask keeps the index below `buckets`, and no bucket
            // can hold more than `len <= Cursor::MAX` records.
            *cursor.add(bucket) += 1;
        }
        // SAFETY: the caller guarantees `buckets` writable cursor slots.
        let starts = core::slice::from_raw_parts_mut(cursor, buckets);
        let largest = crate::engine::portable_simd::prefix_sum(starts);
        for index in 0..len {
            let record = source.add(index);
            let bucket = if E::DIRECT.is_some() {
                // Only sealed library encoders use the uncached path; their
                // classification is deterministic and cannot panic.
                ((extractor.key(&*record) & mask) >> shift).to_usize()
            } else {
                // SAFETY: histogram initialized every cached classification before
                // any record was copied. Scatter runs no user code on this path.
                *bucket_ids.add(index) as usize
            };
            let slot = *cursor.add(bucket);
            *cursor.add(bucket) = slot.wrapping_add(1);
            // SAFETY: cached classifications or deterministic sealed encoders
            // give disjoint output intervals that initialize every output slot
            // strictly below `len`.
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
        let simd_msd = len >= crate::engine::portable_simd::SIMD_MIN
            && E::DIRECT.is_some_and(|direct| (direct.can_finish_msd)());
        match plan_tile::<T>(len, varying, simd_msd) {
            TilePlan::Insertion => extractor.finish_insertion(records),
            TilePlan::Msd(digit) => {
                self.partition_tile::<_>(records, digit, varying, extractor);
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

    /// Distributes a tile by a validated category extractor in one cached pass.
    /// No order/variation probe or recursive finishing evaluates it again.
    pub(super) fn distribute<E: Extract<T>>(
        &mut self,
        records: &mut [T],
        radix: usize,
        extractor: &mut E,
    ) {
        assert!((1..=MAX_DIGIT_BUCKETS.ilog2() as usize).contains(&radix));
        debug_assert!(records.len() <= MAX_TILE_RECORDS);
        let mut counts = MaybeUninit::<[Cursor; MAX_DIGIT_BUCKETS]>::uninit();
        self.counting_passes(
            records,
            &[Digit {
                shift: 0,
                width: radix,
            }],
            &mut counts,
            extractor,
        );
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
            let varying = scan_varying_bits(records, candidate, extractor);
            self.sort::<_>(records, varying, extractor);
        } else {
            extractor.finish_insertion(records);
        }
    }

    /// Reserves `len` scratch records and, when bucket IDs are cached, `len`
    /// aligned `Cursor` slots after them.
    ///
    /// Returns the scratch records and the ID slots, or a null ID pointer when
    /// classification is not cached.
    fn reserve_scratch<E: Extract<T>>(&mut self, len: usize) -> (*mut T, *mut Cursor) {
        // Cached IDs share the record allocation, without another allocation
        // or zero initialization.
        if E::DIRECT.is_none() {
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
        let ids = if E::DIRECT.is_none() {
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
    ///
    /// The records end in the tile, also when a key function panics. `cursor`
    /// then holds each bucket's end for the first digit.
    // Keep `counting_passes` inlined into its callers so single-pass MSD and
    // two-pass LSD retain their specialized control flow without extra spills.
    // Counter and placement evidence: docs/design/evidence.md#landed-with-open-losses.
    #[inline(always)]
    fn counting_passes<E: Extract<T>>(
        &mut self,
        records: &mut [T],
        digits: &[Digit],
        cursor: &mut MaybeUninit<[Cursor; MAX_DIGIT_BUCKETS]>,
        extractor: &mut E,
    ) -> Cursor {
        let len = records.len();
        debug_assert!(len <= MAX_TILE_RECORDS);
        let (scratch, bucket_ids) = self.reserve_scratch::<E>(len);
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
            // scratch tail. Extract guarantees safe
            // re-evaluation whenever classification caching is disabled.
            largest = unsafe {
                counting_pass::<T, E>(
                    guard.source,
                    destination,
                    len,
                    digit,
                    cursor,
                    bucket_ids,
                    extractor,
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
        let largest = if let Some(direct) = E::DIRECT
            && len >= crate::engine::portable_simd::SIMD_MIN
            && (direct.can_finish_msd)()
        {
            const OUTLIER_CAP: usize = 512;
            let mut outliers = MaybeUninit::<[(Cursor, Cursor); OUTLIER_CAP]>::uninit();
            let (scratch, _) = self.reserve_scratch::<E>(len);
            let cursor = counts.as_mut_ptr().cast::<Cursor>();
            let buckets = 1usize << digit.width;
            let mask = digit.mask::<E::Value>();
            let shift = E::Value::from_usize(digit.shift);
            // SAFETY: `counts` has `MAX_DIGIT_BUCKETS >= buckets` slots, `records`
            // has `len` initialized elements, `scratch` is disjoint with `len`
            // writable slots, and `E::DIRECT` guarantees deterministic panic-free
            // key extraction over sealed `Copy` keys.
            let (largest, out_count) = unsafe {
                for slot in 0..buckets {
                    *cursor.add(slot) = 0;
                }
                let src = records.as_ptr();
                for index in 0..len {
                    let key = extractor.key(&*src.add(index));
                    let bucket = ((key & mask) >> shift).to_usize();
                    *cursor.add(bucket) += 1;
                }
                let starts = core::slice::from_raw_parts_mut(cursor, buckets);
                let out_slice = core::slice::from_raw_parts_mut(
                    outliers.as_mut_ptr().cast::<(Cursor, Cursor)>(),
                    OUTLIER_CAP,
                );
                let (largest, out_count) =
                    crate::engine::portable_simd::prefix_sum_and_outliers(starts, out_slice);
                for index in 0..len {
                    let record = src.add(index);
                    let bucket = ((extractor.key(&*record) & mask) >> shift).to_usize();
                    let slot = *cursor.add(bucket);
                    *cursor.add(bucket) = slot.wrapping_add(1);
                    core::ptr::write(scratch.add(slot as usize), core::ptr::read(record));
                }
                (largest, out_count)
            };
            if largest <= 1 {
                // SAFETY: `scratch` holds all `len` initialized records disjoint from `records`.
                unsafe {
                    core::ptr::copy_nonoverlapping(scratch, records.as_mut_ptr(), len);
                }
                return;
            }
            if out_count <= OUTLIER_CAP {
                // SAFETY: `scratch` holds `len` initialized records disjoint from `records`,
                // and `prefix_sum_and_outliers` initialized `outliers[..out_count]`.
                let (scratch_slice, out_slice) = unsafe {
                    (
                        core::slice::from_raw_parts(scratch, len),
                        core::slice::from_raw_parts(
                            outliers.as_ptr().cast::<(Cursor, Cursor)>(),
                            out_count,
                        ),
                    )
                };
                if let Some(handled_cap) = (direct.finish_msd_k3)(scratch_slice, records, out_slice)
                {
                    if largest as usize > handled_cap {
                        let candidate = varying & !digit.mask::<E::Value>().to_u128();
                        for &(start, count) in out_slice {
                            let (start, count) = (start as usize, count as usize);
                            if count > handled_cap {
                                self.finish_child::<_>(
                                    &mut records[start..start + count],
                                    candidate,
                                    extractor,
                                );
                            }
                        }
                    }
                    return;
                }
            }
            // SAFETY: `scratch` holds all `len` initialized records disjoint from `records`.
            unsafe {
                core::ptr::copy_nonoverlapping(scratch, records.as_mut_ptr(), len);
            }
            largest
        } else {
            let largest = self.counting_passes(records, &[digit], &mut counts, extractor);
            if largest <= 1 {
                return;
            }
            largest
        };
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
            for len in [0, ordinary, ordinary + 1, limit, limit + 1] {
                let expected = if len <= limit {
                    ordinary.max(len)
                } else {
                    ordinary
                };
                assert_eq!(finishing_capacity::<T>(len, ordinary), expected);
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
        // Alignment after odd-sized records is independent of table width.
        // Miri keeps the cached scatter and tail padding with a small table;
        // native tests also initialize and scan the wide cursor prefix.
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
        scratch.partition_tile::<_>(
            &mut records,
            Digit { shift: 0, width },
            u128::from(mask),
            &mut key,
        );
        assert_eq!(records, expected);
    }
}
