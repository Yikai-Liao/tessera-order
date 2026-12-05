// SPDX-License-Identifier: BSD-2-Clause

//! Stable permutations for index output and cached-key record movement.

use super::{
    Order, Requirement, Sorter, bit_len, finish_ordered, insertion_probe, probe_order,
    resolve_varying, spans::SourceOrder, tile_capacity,
};
use crate::engine::{
    key::{Direct, Extract, PackedDigit, PrefixWord, Unsigned},
    thresholds::TILE_BYTES,
    workspace::Workspace,
};
use alloc::vec::Vec;
use core::mem::{ManuallyDrop, MaybeUninit};

const MAX_BAND_BITS: usize = u8::BITS as usize;
const MAX_BANDS: usize = 1 << MAX_BAND_BITS;

/// Evaluates keys of immutable `values` through `usize` source indices.
pub(super) struct Indexed<'a, T, E> {
    pub values: &'a [T],
    pub extractor: E,
}

impl<T, E: Clone> Clone for Indexed<'_, T, E> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            values: self.values,
            extractor: self.extractor.clone(),
        }
    }
}

// SAFETY: `values` is an immutable slice and every index stored in an index
// permutation stays in `0..values.len()`. When `E::DETERMINISTIC` holds, `E`
// is deterministic and panic-free on `&values[*index]`, so tile scatter may
// recompute buckets without caching IDs. `DIRECT` remains `None` so distinct
// source indices with equal keys are never overwritten.
unsafe impl<T, E: Extract<T>> Extract<usize> for Indexed<'_, T, E> {
    const DETERMINISTIC: bool = E::DETERMINISTIC;
    type Value = E::Value;
    const KEY_MASK: u128 = E::KEY_MASK;

    #[inline(always)]
    fn key(&mut self, index: &usize) -> Self::Value {
        self.extractor.key(&self.values[*index])
    }
}

pub(crate) fn argsort<T, E: Extract<T>>(values: &[T], mut extractor: E) -> Vec<usize> {
    let len = values.len();
    assert!(len <= isize::MAX as usize / size_of::<usize>());
    if len < 2 {
        return (0..len).collect();
    }
    let tile_len = tile_capacity::<usize>(TILE_BYTES);
    let sampled = probe_order(values, &mut extractor);
    if len <= tile_len {
        if sampled == Order::Unsorted {
            let mut indices: Vec<usize> = (0..len).collect();
            let mut indexed = Indexed { values, extractor };
            if insertion_probe(&mut indices, &mut indexed, tile_len) {
                return indices;
            }
            let varying = indexed.extractor.scan_varying_bits(values, E::KEY_MASK);
            if varying != 0 {
                Workspace::new()
                    .tile
                    .sort(&mut indices, varying, &mut indexed);
            }
            return indices;
        }
        return match resolve_varying(values, sampled, E::KEY_MASK, &mut extractor) {
            Ok(varying) => {
                let mut indices: Vec<usize> = (0..len).collect();
                let mut indexed = Indexed { values, extractor };
                Workspace::new()
                    .tile
                    .sort(&mut indices, varying, &mut indexed);
                indices
            }
            Err(Order::Ascending) => (0..len).collect(),
            Err(Order::Descending { strict: true }) => (0..len).rev().collect(),
            Err(order) => {
                let mut indices: Vec<usize> = (0..len).collect();
                let mut indexed = Indexed { values, extractor };
                finish_ordered(&mut indices, order, &mut indexed);
                indices
            }
        };
    }

    let varying = match resolve_varying(values, sampled, E::KEY_MASK, &mut extractor) {
        Ok(varying) => varying,
        Err(Order::Ascending) => return (0..len).collect(),
        Err(Order::Descending { strict: true }) => return (0..len).rev().collect(),
        Err(order) => {
            let mut indices: Vec<usize> = (0..len).collect();
            let mut indexed = Indexed { values, extractor };
            finish_ordered(&mut indices, order, &mut indexed);
            return indices;
        }
    };

    if let Some(order) = SourceOrder::for_node(
        values,
        varying,
        Requirement::All,
        &mut extractor,
        size_of::<usize>(),
    ) {
        let mut indices = Vec::new();
        order.write_indices(&mut indices);
        return indices;
    }

    let plan = BandPlan::new(len, varying);
    let (mut indices, ends) = scatter_indices(values, &mut extractor, &plan);
    refine_bands(values, extractor, &mut indices, &ends, &plan, tile_len);
    indices
}

/// Orders `values` by pre-encoded `keys` whose non-zero `varying` mask is
/// already known and unordered. Drops `keys` as early as possible before
/// mutating `values`.
pub(crate) fn order_cached_indices<T, V: Unsigned>(values: &mut [T], keys: Vec<V>, varying: u128) {
    let len = values.len();
    assert!(len <= isize::MAX as usize / size_of::<usize>());
    debug_assert_eq!(keys.len(), len);
    let tile_len = tile_capacity::<usize>(TILE_BYTES);
    if len <= tile_len {
        let mut indices: Vec<usize> = (0..len).collect();
        Workspace::new().tile.sort(
            &mut indices,
            varying,
            &mut Indexed {
                values: &keys,
                extractor: Direct,
            },
        );
        drop(keys);
        apply_cycles(values, indices);
        return;
    }

    if let Some(order) = SourceOrder::for_node(
        &keys,
        varying,
        Requirement::All,
        &mut Direct,
        size_of::<T>(),
    ) {
        drop(keys);
        order.apply(values);
        return;
    }

    let plan = BandPlan::new(len, varying);
    let (mut indices, ends) = scatter_indices(&keys, &mut Direct, &plan);
    if plan.remaining == 0 {
        // Every varying bit is already captured in the band index and packed
        // word prefix; release `keys` before band refinement and cycle moves.
        drop(keys);
        refine_bands::<u8, Direct>(&[], Direct, &mut indices, &ends, &plan, tile_len);
    } else {
        refine_bands(&keys, Direct, &mut indices, &ends, &plan, tile_len);
        drop(keys);
    }
    apply_cycles(values, indices);
}

struct BandPlan {
    band_digit: PackedDigit,
    index_bits: usize,
    prefix_shift: usize,
    prefix_cap: usize,
    prefix_varying: u128,
    remaining: u128,
}

impl BandPlan {
    fn new(len: usize, varying: u128) -> Self {
        let band_bits = (varying.count_ones() as usize).clamp(1, MAX_BAND_BITS);
        let band_digit = PackedDigit::top_bits(varying, band_bits);
        let lower = varying & !band_digit.mask;
        let index_bits = bit_len((len - 1) as u128);
        let spare_bits = usize::BITS as usize - index_bits;
        if lower == 0 || spare_bits == 0 {
            return Self {
                band_digit,
                index_bits,
                prefix_shift: 0,
                prefix_cap: 0,
                prefix_varying: 0,
                remaining: lower,
            };
        }
        let high = bit_len(lower);
        let low = lower.trailing_zeros() as usize;
        let prefix_bits = (high - low).min(spare_bits);
        let prefix_shift = high - prefix_bits;
        let prefix_cap = (1usize << prefix_bits) - 1;
        let prefix_varying = (lower >> prefix_shift) & (prefix_cap as u128);
        let remaining = lower & ((1u128 << prefix_shift) - 1);
        Self {
            band_digit,
            index_bits,
            prefix_shift,
            prefix_cap,
            prefix_varying,
            remaining,
        }
    }

    #[inline(always)]
    fn pack<V: Unsigned>(&self, key: V, source: usize) -> usize {
        if self.prefix_varying == 0 {
            source
        } else {
            let prefix =
                key.wrapping_shr_u32(self.prefix_shift as u32).to_usize() & self.prefix_cap;
            (prefix << self.index_bits) | source
        }
    }
}

/// Refines scattered high-band slices using `PrefixWord` and, if any low bits
/// remain below the packed prefix, `Indexed` tie refinement.
fn refine_bands<T, E: Extract<T>>(
    values: &[T],
    extractor: E,
    indices: &mut [usize],
    ends: &[usize; MAX_BANDS],
    plan: &BandPlan,
    tile_len: usize,
) {
    if plan.prefix_varying == 0 && plan.remaining == 0 {
        return;
    }
    let bands = 1usize << plan.band_digit.width;
    let mut scratch = Workspace::new();
    let mut prefix_ext = PrefixWord::new(plan.index_bits);
    let mut indexed = Indexed { values, extractor };
    let mut start = 0;
    for &end in &ends[..bands] {
        if end == start {
            continue;
        }
        let band = &mut indices[start..end];
        start = end;
        if plan.prefix_varying != 0 {
            Sorter {
                scratch: &mut scratch,
                extractor: &mut prefix_ext,
                tile_len,
            }
            .sort_child(band, plan.prefix_varying, Requirement::All);
            Sorter {
                scratch: &mut scratch,
                extractor: &mut indexed,
                tile_len,
            }
            .refine_ties(band, plan.index_bits, plan.remaining);
        } else {
            Sorter {
                scratch: &mut scratch,
                extractor: &mut indexed,
                tile_len,
            }
            .sort_child(band, plan.remaining, Requirement::All);
        }
    }
}

impl<E: Extract<usize>> Sorter<'_, usize, E> {
    /// Unmasks packed `[prefix | source_index]` tie runs in place and refines
    /// multi-element ties on the `remaining` lower key bits.
    #[inline]
    pub(super) fn refine_ties(&mut self, band: &mut [usize], bits: usize, remaining: u128) {
        let mask = usize::MAX >> (usize::BITS as usize - bits);
        if remaining == 0 {
            for word in band {
                *word &= mask;
            }
            return;
        }
        let len = band.len();
        let mut i = 0;
        while i < len {
            let word = band[i];
            let prefix = word >> bits;
            band[i] = word & mask;
            let mut j = i + 1;
            if j < len && (band[j] >> bits) == prefix {
                loop {
                    band[j] &= mask;
                    j += 1;
                    if j == len || (band[j] >> bits) != prefix {
                        break;
                    }
                }
                self.sort_child(&mut band[i..j], remaining, Requirement::All);
            }
            i = j;
        }
    }
}

/// Emits packed words directly into uninitialized capacity of `Vec<usize>`
/// across `1 << plan.band_digit.width` bands. Verifies every cursor against the
/// histogram ends before exposing initialized length.
fn scatter_indices<T, E: Extract<T>>(
    records: &[T],
    extractor: &mut E,
    plan: &BandPlan,
) -> (Vec<usize>, [usize; MAX_BANDS]) {
    let len = records.len();
    let bands = 1usize << plan.band_digit.width;
    let digit = plan.band_digit;
    let mut sub = [[0usize; MAX_BANDS]; 4];
    let (chunks, tail) = records.as_chunks::<4>();
    for chunk in chunks {
        sub[0][digit.extract(extractor.key(&chunk[0]))] += 1;
        sub[1][digit.extract(extractor.key(&chunk[1]))] += 1;
        sub[2][digit.extract(extractor.key(&chunk[2]))] += 1;
        sub[3][digit.extract(extractor.key(&chunk[3]))] += 1;
    }
    for record in tail {
        sub[0][digit.extract(extractor.key(record))] += 1;
    }
    let mut ends = [0usize; MAX_BANDS];
    let mut next = [0usize; MAX_BANDS];
    let mut cursor = 0;
    for b in 0..bands {
        let count = sub[0][b] + sub[1][b] + sub[2][b] + sub[3][b];
        next[b] = cursor;
        cursor += count;
        ends[b] = cursor;
    }
    let mut words = Vec::<usize>::with_capacity(len);
    {
        let out: &mut [MaybeUninit<usize>] = &mut words.spare_capacity_mut()[..len];
        for (source, record) in records.iter().enumerate() {
            let encoded = extractor.key(record);
            let slot = &mut next[digit.extract(encoded)];
            out[*slot].write(plan.pack(encoded, source));
            *slot += 1;
        }
    }
    assert!(
        next[..bands] == ends[..bands],
        "inconsistent radix partition"
    );
    // SAFETY: `ends[bands - 1] == len`, each `next[b]` started at the previous
    // band's end and advanced only by `+ 1` per write, and `next[..bands] ==
    // ends[..bands]` proves every slot in `0..len` was written exactly once.
    unsafe {
        words.set_len(len);
    }
    (words, ends)
}

/// Restores the lifted cycle leader on normal completion or unwind.
struct CycleHole<T> {
    held: ManuallyDrop<T>,
    hole: *mut T,
}

impl<T> Drop for CycleHole<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `hole` is the sole vacated slot in `values`, and `held` owns
        // the record lifted at the start of the cycle.
        unsafe {
            self.hole.write(ManuallyDrop::take(&mut self.held));
        }
    }
}

/// Permutes `values` in linear time with one record move per non-fixed slot.
fn apply_cycles<T>(values: &mut [T], mut indices: Vec<usize>) {
    let len = values.len();
    assert_eq!(indices.len(), len);
    let base = values.as_mut_ptr();
    for start in 0..len {
        let mut source = indices[start];
        indices[start] = start;
        if source == start {
            continue;
        }
        // SAFETY: `start < len`. Lifting `values[start]` leaves `start` as the
        // sole vacated slot; each step verifies `source < len` and that `source`
        // has not already been vacated (`indices[source] != source`), moves
        // `values[source]` into `guard.hole`, and advances `guard.hole` to
        // `source` before `CycleHole::drop` places the lifted leader.
        unsafe {
            let mut guard = CycleHole {
                held: ManuallyDrop::new(base.add(start).read()),
                hole: base.add(start),
            };
            while source != start {
                assert!(source < len && indices[source] != source);
                let src_ptr = base.add(source);
                core::ptr::copy_nonoverlapping(src_ptr, guard.hole, 1);
                guard.hole = src_ptr;
                source = core::mem::replace(&mut indices[source], source);
            }
            drop(guard);
        }
    }
}
