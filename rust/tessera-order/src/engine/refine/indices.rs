// SPDX-License-Identifier: BSD-2-Clause

//! Stable permutations for index output and cached-key record movement.

use super::{
    ALL, Order, Sorter, Workspace, bit_len, finish_ordered, insertion_probe, probe_order,
    resolve_varying, spans::SourceOrder, tile_capacity,
};
use crate::engine::{
    key::{Direct, Extract, Indexed, PrefixWords, Unsigned},
    thresholds::TILE_BYTES,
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
    match spans {
        Some(order) => order.apply(values),
        None => apply_cycles(values, indices),
    }
}

pub(super) struct Prefix {
    pub(super) bits: usize,
    shift: usize,
    pub(super) top: u128,
    pub(super) rem: u128,
}

impl Prefix {
    pub(super) fn new(len: usize, varying: u128, use_spare: bool) -> Self {
        let bits = bit_len((len - 1) as u128);
        let spare = usize::BITS as usize - bits;
        if !use_spare || varying == 0 {
            return Self {
                bits,
                shift: 0,
                top: 0,
                rem: varying,
            };
        }
        let top = bit_len(varying);
        let shift = top - (top - varying.trailing_zeros() as usize).min(spare);
        Self {
            bits,
            shift,
            top: varying >> shift,
            rem: varying & ((1u128 << shift) - 1),
        }
    }
    #[inline(always)]
    pub(super) fn pack(&self, key: u128, idx: usize) -> usize {
        if self.top == 0 {
            idx
        } else {
            (((key >> self.shift) & self.top) as usize) << self.bits | idx
        }
    }
}

fn order_indices<T, E: Extract<T>>(
    values: &[T],
    mut ext: E,
    rec_bytes: usize,
    indices: &mut Vec<usize>,
) -> Option<SourceOrder> {
    let len = values.len();
    indices.clear();
    if len < 2 {
        indices.extend(0..len);
        return None;
    }
    let tile_len = tile_capacity::<usize>(TILE_BYTES);
    let sampled = probe_order(values, &mut ext);
    let varying = match resolve_varying(values, sampled, E::KEY_MASK, &mut ext) {
        Ok(v) => v,
        Err(ord) => {
            indices.extend(0..len);
            finish_ordered(indices, ord, &mut Indexed(values, ext));
            return None;
        }
    };
    if len <= tile_len {
        indices.extend(0..len);
        let mut idx = Indexed(values, ext);
        if sampled != Order::Unsorted || !insertion_probe(indices, &mut idx, tile_len) {
            Workspace::new().tile.sort(indices, varying, &mut idx);
        }
        return None;
    }
    if let Some(order) = SourceOrder::for_node(values, varying, ALL, &mut ext, rec_bytes) {
        return Some(order);
    }
    let shift = bit_len(varying)
        .saturating_sub(8)
        .max(varying.trailing_zeros() as usize);
    let lower = varying & ((1u128 << shift) - 1);
    let p = Prefix::new(len, lower, len.div_ceil(BANDS) > BANDS);
    let ends = scatter_indices(
        values,
        indices,
        |r| ext.key(r).to_u128(),
        shift,
        |k, s| p.pack(k, s),
    );
    if lower == 0 {
        return None;
    }
    let mut ws = Workspace::new();
    let (mut idx, mut pext, mut start) = (Indexed(values, ext), PrefixWords(p.bits), 0);
    for end in ends {
        if end > start {
            let band = &mut indices[start..end];
            if p.top != 0 {
                Sorter(&mut ws, &mut pext, tile_len).sort_child(band, p.top, ALL);
                Sorter(&mut ws, &mut idx, tile_len).refine_ties(band, p.bits, p.rem);
            } else {
                Sorter(&mut ws, &mut idx, tile_len).sort_child(band, p.rem, ALL);
            }
            start = end;
        }
    }
    None
}

fn scatter_indices<T>(
    records: &[T],
    words: &mut Vec<usize>,
    mut key: impl FnMut(&T) -> u128,
    shift: usize,
    pack: impl Fn(u128, usize) -> usize,
) -> [usize; BANDS] {
    let (len, band) = (records.len(), |k: u128| usize::from((k >> shift) as u8));
    let mut ends = [0; BANDS];
    records.iter().for_each(|r| ends[band(key(r))] += 1);
    let (mut start, mut next) = (0, ends);
    for (c, e) in next.iter_mut().zip(&mut ends) {
        (*c, start) = (start, start + *e);
        *e = start;
    }
    words.reserve(len);
    let out = &mut words.spare_capacity_mut()[..len];
    for (src, r) in records.iter().enumerate() {
        let enc = key(r);
        let slot = &mut next[band(enc)];
        out[*slot].write(pack(enc, src));
        *slot += 1;
    }
    assert!(next == ends, "inconsistent radix partition");
    // SAFETY: `next == ends` proves every slot in `0..len` was written once.
    unsafe { words.set_len(len) };
    ends
}

fn apply_cycles<T>(values: &mut [T], mut indices: Vec<usize>) {
    let (len, base) = (values.len(), values.as_mut_ptr());
    assert_eq!(indices.len(), len);
    for start in 0..len {
        let mut src = core::mem::replace(&mut indices[start], start);
        if src == start {
            continue;
        }
        assert!(src < len);
        // SAFETY: `indices` is a verified permutation of `0..len`; rotates one cycle.
        unsafe {
            let (held, mut pos) = (base.add(start).read(), start);
            loop {
                core::ptr::copy_nonoverlapping(base.add(src), base.add(pos), 1);
                (pos, src) = (src, core::mem::replace(&mut indices[src], src));
                if src == start {
                    base.add(pos).write(held);
                    break;
                }
                assert!(src < len && src != pos);
            }
        }
    }
}
