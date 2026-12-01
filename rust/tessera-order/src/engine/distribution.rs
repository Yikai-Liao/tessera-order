// SPDX-License-Identifier: BSD-2-Clause

//! A single stable distribution for cached-key sorting. No order probe or
//! recursive finishing may interrupt the forward replay of cached digits.

use super::{
    block,
    key::{ByKey, Digit, KeyDigit, RadixKey},
    thresholds::TILE_BYTES,
    tile,
    workspace::Workspace,
};
use core::mem::MaybeUninit;
#[cfg(test)]
mod tests;

/// Largest category count one distribution moves, derived from block fan-out,
/// tile table capacity and category-ID storage.
pub(crate) const MAX_PARTITION_BUCKETS: usize = {
    let mut limit = 1usize << u16::BITS;
    if 1usize << block::MAX_RADIX_BITS < limit {
        limit = 1usize << block::MAX_RADIX_BITS;
    }
    if tile::MAX_DIGIT_BUCKETS < limit {
        limit = tile::MAX_DIGIT_BUCKETS;
    }
    limit
};

/// Stably distributes at least two sized records by the `width`-bit window at
/// `shift` of `category`, evaluating it once per record in input order.
/// Cached-key sorting relies on that order to replay keys by call count.
///
/// An extractor panic propagates after every record is restored to `values`,
/// in unspecified order.
pub(crate) fn distribute<T, K: RadixKey>(
    values: &mut [T],
    shift: usize,
    width: usize,
    category: impl FnMut(&T) -> K,
) {
    // ByKey retains category IDs; direct-key scatter may evaluate the key again.
    let (mut extractor, mut workspace) = (ByKey(category), Workspace::new());
    assert!((1..=MAX_PARTITION_BUCKETS.ilog2() as usize).contains(&width));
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
