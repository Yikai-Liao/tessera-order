// SPDX-License-Identifier: BSD-2-Clause

//! Cached-key sorting and single-pass stable distribution.
//!
//! Encoded keys are collected once in input order, revealing upfront whether
//! the slice already ascends, descends, or fits one stable tile or block
//! distribution before falling back to packed index permutation.

use super::{
    block,
    key::{Extract, KeyDigit, PackedDigit, PackedKey, RadixKey, Unsigned},
    refine,
    thresholds::TILE_BYTES,
    tile,
    workspace::Workspace,
};
use alloc::vec::Vec;
use core::mem::MaybeUninit;
#[cfg(test)]
mod tests;

/// Sequential replay of pre-encoded keys aligned with `0..values.len()`.
#[derive(Clone)]
struct SliceKeys<'a, V> {
    keys: &'a [V],
    index: usize,
}

// SAFETY: `keys` is an immutable slice of `values.len()` pre-encoded keys.
// Single-pass tile counting resets `index = 0` before both histogram and
// scatter, and single-pass block scatter visits `0..values.len()` once in
// order, so re-evaluation is deterministic and panic-free without allocating a
// bucket-ID cache. `DIRECT` remains `None` so payload records are preserved.
unsafe impl<T, V: Unsigned> Extract<T> for SliceKeys<'_, V> {
    const DETERMINISTIC: bool = true;
    type Value = V;

    #[inline(always)]
    fn key(&mut self, _record: &T) -> V {
        let key = self.keys[self.index];
        self.index += 1;
        key
    }
}

/// Evaluates `key` at most once per record in input order and stably sorts
/// `values` using the narrowest sufficient movement path.
pub(crate) fn sort_cached<T, K: RadixKey>(values: &mut [T], mut key: impl FnMut(&T) -> K) {
    let len = values.len();
    if len < 2 || size_of::<T>() == 0 {
        return;
    }
    // Any key panic unwinds here before any record moves.
    let mut keys: Vec<K::Encoded> = Vec::with_capacity(len);
    let first = key(&values[0]).encode();
    keys.push(first);
    let mut previous = first;
    let mut varying = 0u128;
    let mut ascending = true;
    let mut descending = true;
    let mut strict_desc = true;
    for record in &values[1..] {
        let current = key(record).encode();
        keys.push(current);
        varying |= (current ^ first).to_u128();
        ascending &= previous <= current;
        descending &= previous >= current;
        strict_desc &= previous > current;
        previous = current;
    }
    if ascending {
        return;
    }
    if descending {
        if !strict_desc {
            let mut start = 0;
            while start < len {
                let run_key = keys[start];
                let mut end = start + 1;
                while end < len && keys[end] == run_key {
                    end += 1;
                }
                if end - start > 1 {
                    values[start..end].reverse();
                }
                start = end;
            }
        }
        drop(keys);
        values.reverse();
        return;
    }

    let ones = varying.count_ones() as usize;
    let tile_len = tile::capacity::<T>(TILE_BYTES);
    if len <= tile_len && ones <= tile::MAX_DIGIT_BUCKETS.ilog2() as usize {
        let digit = PackedDigit::from_mask(varying);
        let mut extractor = SliceKeys {
            keys: &keys,
            index: 0,
        };
        let mut workspace = Workspace::new();
        let mut counts = MaybeUninit::uninit();
        if let Some(window) = digit.as_window() {
            workspace.tile.counting_passes_with(
                values,
                &[window],
                &mut counts,
                &mut extractor,
                |ext| ext.index = 0,
            );
        } else {
            workspace.tile.counting_passes_with(
                values,
                &[digit],
                &mut counts,
                &mut extractor,
                |ext| ext.index = 0,
            );
        }
        return;
    }

    if ones <= block::MAX_RADIX_BITS {
        let digit = PackedDigit::from_mask(varying);
        let mut extractor = SliceKeys {
            keys: &keys,
            index: 0,
        };
        let mut workspace = Workspace::new();
        if let Some(window) = digit.as_window() {
            block::partition(
                values,
                window.width,
                KeyDigit::new(&mut extractor, window.shift),
                &mut workspace.block,
                &mut |_, _, _, _| {},
            );
        } else {
            block::partition(
                values,
                digit.width,
                PackedKey::new(&mut extractor, digit),
                &mut workspace.block,
                &mut |_, _, _, _| {},
            );
        }
        return;
    }

    refine::order_cached_indices(values, keys, varying);
}

/// Stably distributes at least two sized records by one fallible callback
/// digit, exercised by `distribution/tests.rs` to verify single-pass tile and
/// block unwind recovery.
#[cfg(test)]
fn distribute<T, K: RadixKey>(
    values: &mut [T],
    shift: usize,
    width: usize,
    category: impl FnMut(&T) -> K,
) {
    use super::key::{ByKey, Digit};
    let (mut extractor, mut workspace) = (ByKey(category), Workspace::new());
    assert!((1..=block::MAX_RADIX_BITS).contains(&width));
    debug_assert!(values.len() >= 2 && size_of::<T>() != 0);
    if values.len() <= tile::capacity::<T>(TILE_BYTES) {
        let mut counts = MaybeUninit::uninit();
        workspace.tile.counting_passes(
            values,
            &[Digit { shift, width }],
            &mut counts,
            &mut extractor,
        );
    } else {
        block::partition(
            values,
            width,
            KeyDigit::new(&mut extractor, shift),
            &mut workspace.block,
            &mut |_, _, _, _| {},
        );
    }
}
