// SPDX-License-Identifier: BSD-2-Clause

//! Stable permutations for index output and cached-key record movement.

use super::{
    Order, Requirement, Sorter, bit_len, finish_ordered, insertion_probe, probe_order,
    resolve_varying, spans::SourceOrder, tile_capacity,
};
use crate::engine::{
    key::{Direct, Extract, Indexed, PrefixWords, Unsigned},
    thresholds::TILE_BYTES,
    workspace::Workspace,
};
use alloc::vec::Vec;

const BANDS: usize = 1 << u8::BITS;

pub(crate) fn argsort<T, E: Extract<T>>(values: &[T], extractor: E) -> Vec<usize> {
    let mut indices = Vec::new();
    if let Some(order) = order_indices(values, extractor, size_of::<usize>(), &mut indices) {
        order.write_indices(&mut indices);
    }
    indices
}

pub(crate) fn order_by_cached_indices<T, V: Unsigned>(values: &mut [T], keys: Vec<V>) {
    let mut indices = Vec::new();
    let spans = order_indices(&keys, Direct, size_of::<T>(), &mut indices);
    drop(keys);
    if let Some(order) = spans {
        drop(indices);
        order.apply(values);
    } else {
        apply_cycles(values, indices);
    }
}

/// Fill `indices` with the stable permutation, or return source spans that
/// the caller can expand in the same buffer or apply directly to its records.
fn order_indices<T, E: Extract<T>>(
    values: &[T],
    mut extractor: E,
    record_bytes: usize,
    indices: &mut Vec<usize>,
) -> Option<SourceOrder> {
    let len = values.len();
    indices.clear();
    if len < 2 {
        indices.extend(0..len);
        return None;
    }
    let tile_len = tile_capacity::<usize>(TILE_BYTES);
    let sampled = probe_order(values, &mut extractor);
    let varying = match resolve_varying(values, sampled, E::KEY_MASK, &mut extractor) {
        Ok(varying) => varying,
        Err(order) => {
            indices.extend(0..len);
            let mut indexed = Indexed { values, extractor };
            finish_ordered(indices, order, &mut indexed);
            return None;
        }
    };
    if len <= tile_len {
        indices.extend(0..len);
        let mut indexed = Indexed { values, extractor };
        if sampled == Order::Unsorted && insertion_probe(indices, &mut indexed, tile_len) {
            return None;
        }
        Workspace::new().tile.sort(indices, varying, &mut indexed);
        return None;
    }
    if let Some(order) = SourceOrder::for_node(
        values,
        varying,
        Requirement::All,
        &mut extractor,
        record_bytes,
    ) {
        return Some(order);
    }
    let mut scratch = Workspace::new();
    let low = varying.trailing_zeros() as usize;
    let digit_shift = bit_len(varying).saturating_sub(u8::BITS as usize).max(low);
    let lower = varying & ((1u128 << digit_shift) - 1);
    let index_bits = bit_len((len - 1) as u128);
    let prefix_bits = if len.div_ceil(BANDS) <= BANDS {
        0
    } else {
        index_bits.min(usize::BITS as usize - index_bits)
    };
    let prefix_shift = bit_len(lower).saturating_sub(prefix_bits).max(low);
    let prefix_mask = lower >> prefix_shift;
    let ends = scatter_indices(
        values,
        indices,
        |r| extractor.key(r).to_u128(),
        digit_shift,
        |key, source| {
            if prefix_mask == 0 {
                source
            } else {
                ((key >> prefix_shift) as usize) << index_bits | source
            }
        },
    );
    if lower == 0 {
        return None;
    }
    let remaining = lower & ((1u128 << prefix_shift) - 1);
    let mut indexed = Indexed { values, extractor };
    let mut prefix_ext = PrefixWords(index_bits);
    let mut start = 0;
    for end in ends {
        if end == start {
            continue;
        }
        let band = &mut indices[start..end];
        start = end;
        if prefix_mask != 0 {
            Sorter {
                scratch: &mut scratch,
                extractor: &mut prefix_ext,
                tile_len,
            }
            .sort_child(band, prefix_mask, Requirement::All);
        }
        let mut sorter = Sorter {
            scratch: &mut scratch,
            extractor: &mut indexed,
            tile_len,
        };
        if prefix_mask == 0 {
            sorter.sort_child(band, remaining, Requirement::All);
        } else {
            sorter.refine_ties(band, index_bits, remaining);
        }
    }
    None
}

impl<E: Extract<usize>> Sorter<'_, usize, E> {
    /// Unmasks packed `[prefix | source_index]` tie runs in place and refines
    /// each tie group on the `remaining` lower key bits.
    #[inline]
    pub(super) fn refine_ties(&mut self, band: &mut [usize], bits: usize, remaining: u128) {
        let mask = usize::MAX >> (usize::BITS as usize - bits);
        for ties in band.chunk_by_mut(|a, b| *a >> bits == *b >> bits) {
            ties.iter_mut().for_each(|w| *w &= mask);
            self.sort_child(ties, remaining, Requirement::All);
        }
    }
}

/// Emit words into stable high-byte bands directly into uninitialized capacity,
/// verifying every cursor before exposing the initialized permutation.
fn scatter_indices<T>(
    records: &[T],
    words: &mut Vec<usize>,
    mut key: impl FnMut(&T) -> u128,
    shift: usize,
    pack: impl Fn(u128, usize) -> usize,
) -> [usize; BANDS] {
    let len = records.len();
    let band = |key: u128| usize::from((key >> shift) as u8);
    let mut ends = [0; BANDS];
    for record in records {
        ends[band(key(record))] += 1;
    }
    let mut start = 0;
    let mut next = ends;
    for (cursor, end) in next.iter_mut().zip(&mut ends) {
        *cursor = start;
        start += *end;
        *end = start;
    }
    words.reserve(len);
    let out = &mut words.spare_capacity_mut()[..len];
    for (source, record) in records.iter().enumerate() {
        let encoded = key(record);
        let slot = &mut next[band(encoded)];
        out[*slot].write(pack(encoded, source));
        *slot += 1;
    }
    assert!(next == ends, "inconsistent radix partition");
    // SAFETY: `ends` partitions `0..len` and `next` only incremented by 1 per
    // record, so `next == ends` proves every slot in `0..len` was initialized once.
    unsafe { words.set_len(len) };
    ends
}

/// Rotates each permutation cycle with one read and one write per moved record.
fn apply_cycles<T>(values: &mut [T], mut indices: Vec<usize>) {
    let len = values.len();
    assert_eq!(indices.len(), len);
    let base = values.as_mut_ptr();
    for start in 0..len {
        let mut src = core::mem::replace(&mut indices[start], start);
        if src == start {
            continue;
        }
        assert!(src < len);
        // SAFETY: `indices` is a verified permutation of `0..len`, no user code
        // runs during cycle rotation, and `pos != src` holds until `src == start`
        // closes the cycle and writes `held` into the final vacated slot.
        unsafe {
            let held = base.add(start).read();
            let mut pos = start;
            loop {
                core::ptr::copy_nonoverlapping(base.add(src), base.add(pos), 1);
                pos = src;
                src = core::mem::replace(&mut indices[pos], pos);
                if src == start {
                    base.add(pos).write(held);
                    break;
                }
                assert!(src < len && src != pos);
            }
        }
    }
}
