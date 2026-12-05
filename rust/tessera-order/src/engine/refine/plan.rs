// SPDX-License-Identifier: BSD-2-Clause

//! Node partition decisions from key variation, bounded samples and work estimates.
//! The executor receives a complete decision, not sample layout or cost-model steps.

use crate::engine::block;
use crate::engine::key::{Digit, Extract, PackedDigit, Unsigned, bit_len};

/// Initial split width; also the block engine's tuned width.
const SPLIT_BITS: usize = 8;

/// Split fan-out is bounded by the block engine's widest digit.
const MAX_SPLIT_BITS: usize = block::MAX_RADIX_BITS;

/// Bounded sample shared by equality and digit-occupancy decisions.
pub(super) const KEY_SAMPLE_LEN: usize = 128;
/// A value occupying this fraction of the sample merits an equality partition.
const MODE_SHARE_DENOMINATOR: usize = 4;

/// The record that a nonempty node of `len` records samples for `stratum`.
///
/// Each of the first `min(len, KEY_SAMPLE_LEN)` equal strata contributes one
/// record. A golden-ratio offset within each stratum avoids aliasing with
/// periodic input, and locally ordered keys still yield independent
/// observations.
pub(super) fn sample_index(len: usize, stratum: usize) -> usize {
    let stride = len / len.min(KEY_SAMPLE_LEN);
    // A fixed-point fraction times `stride` stays below `stride`.
    let fraction = (stratum as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    stratum * stride + ((u128::from(fraction) * stride as u128) >> 64) as usize
}

/// Sorted sampled keys, independent of the digit currently being considered.
/// This is advisory evidence only: execution still scans actual child variation.
struct KeySample<V> {
    keys: [V; KEY_SAMPLE_LEN],
    len: usize,
}

impl<V: Unsigned> KeySample<V> {
    /// Reads one key per stratum of a nonempty input, then sorts them.
    fn collect<T, E: Extract<T, Value = V>>(records: &[T], extractor: &mut E) -> Self {
        let len = records.len().min(KEY_SAMPLE_LEN);
        let mut sample = Self {
            keys: [V::from_usize(0); KEY_SAMPLE_LEN],
            len,
        };
        for (stratum, key) in sample.keys[..len].iter_mut().enumerate() {
            *key = extractor.key(&records[sample_index(records.len(), stratum)]);
        }
        sample.keys[..len].sort_unstable();
        sample
    }

    /// Finds a sufficiently frequent complete key, not merely a repeated digit.
    fn mode(&self) -> Option<V> {
        self.keys[..self.len]
            .chunk_by(|a, b| a == b)
            .max_by_key(|run| run.len())
            .filter(|run| run.len() * MODE_SHARE_DENOMINATOR >= self.len)
            .map(|run| run[0])
    }

    /// Counts occupied top-digit buckets without a radix-sized bitmap.
    /// Above and between the selected varying bits keys are constant, so sorted
    /// sample projections remain monotonically ordered.
    fn top_digit_occupancy(&self, digit: PackedDigit) -> usize {
        self.keys[..self.len]
            .chunk_by(|a, b| digit.extract(*a) == digit.extract(*b))
            .count()
    }
}

/// Chooses an initial width over actual varying bits targeting half-tile
/// children, then widens concentrated distributions while floor scratch stays
/// within four times the input size (preventing 4,096-bucket L2 thrash on
/// medium 64k nodes while allowing 1,024-bucket one-pass splits on signed floats).
fn choose_split_digit<V: Unsigned>(
    len: usize,
    record_bytes: usize,
    varying: u128,
    tile_len: usize,
    sample: &KeySample<V>,
) -> PackedDigit {
    let total_bits = varying.count_ones() as usize;
    let tile_records = tile_len.max(64);
    let target = (tile_records / 2).max(1);
    let children = (len / target).max(2);
    let bits = (children - 1).ilog2() + 1;
    // Wider fan-out increased page/TLB pressure in the 10M measurements.
    let mut width = (bits as usize).clamp(3, SPLIT_BITS).min(total_bits).max(1);
    let floors = block::block_floors(record_bytes);

    // Widen a concentrated top digit until sampled occupancy meets the child
    // target or a quarter of the buckets, keeping `2 * 2^wider * floors <= 4 * len`.
    while width < total_bits && width + 2 <= MAX_SPLIT_BITS {
        let wider = (width + 2).min(total_bits);
        if (1usize << wider).saturating_mul(floors) > 2usize.saturating_mul(len) {
            break;
        }
        let probe = PackedDigit::top_bits(varying, width);
        let occ = sample.top_digit_occupancy(probe);
        if occ >= children || occ * 4 >= (1usize << width) {
            break;
        }
        if (1usize << width) > 4 * sample.len && occ * 2 >= sample.len {
            break;
        }
        width = wider;
    }
    PackedDigit::top_bits(varying, width)
}

/// Returns the two runs the top varying bit already holds, as the end of the
/// first run and whether it holds the bit.
///
/// Unordered inputs reject within the first few records; long ordered prefixes
/// (`sorted_tail`, `bimodal`) scan 64 native keys per branch without
/// re-evaluating keys.
fn two_runs<T, E: Extract<T>>(
    records: &[T],
    bit_pos: usize,
    extractor: &mut E,
) -> Option<(usize, bool)> {
    if records.is_empty() {
        return None;
    }
    let bit = E::Value::from_usize(1) << E::Value::from_usize(bit_pos);
    let zero = E::Value::from_usize(0);
    let first = (extractor.key(&records[0]) & bit) != zero;
    let early = records.len().min(8);
    let mut boundary = None;
    for (idx, record) in records[1..early].iter().enumerate() {
        if ((extractor.key(record) & bit) != zero) != first {
            boundary = Some(1 + idx);
            break;
        }
    }
    let mut pos = if let Some(b) = boundary { b + 1 } else { early };
    if boundary.is_none() {
        while pos < records.len() {
            let end = (pos + 64).min(records.len());
            let mut mask64 = 0u64;
            for (j, record) in records[pos..end].iter().enumerate() {
                let held = (extractor.key(record) & bit) != zero;
                mask64 |= u64::from(held != first) << j;
            }
            if mask64 != 0 {
                let off = mask64.trailing_zeros() as usize;
                let rem = end - pos - off;
                if (mask64 >> off) != (u64::MAX >> (64 - rem)) {
                    return None;
                }
                boundary = Some(pos + off);
                pos = end;
                break;
            }
            pos = end;
        }
    }
    let boundary = boundary?;
    while pos < records.len() {
        let end = (pos + 64).min(records.len());
        let mut wrong = 0u64;
        for (j, record) in records[pos..end].iter().enumerate() {
            let held = (extractor.key(record) & bit) != zero;
            wrong |= u64::from(held == first) << j;
        }
        if wrong != 0 {
            return None;
        }
        pos = end;
    }
    Some((boundary, first))
}

/// A node's partition decision, consumed by either execution path.
/// Contiguous windows keep the lean [`Digit`] classifier; gapped or sparse bit
/// sets use [`PackedDigit`].
pub(super) enum NodePlan<V> {
    Equal(V),
    Runs { boundary: usize, set: bool },
    Digit(Digit),
    Packed(PackedDigit),
}

impl<V> NodePlan<V> {
    fn from_packed(packed: PackedDigit) -> Self {
        match packed.as_window() {
            Some(digit) => Self::Digit(digit),
            None => Self::Packed(packed),
        }
    }
}

/// One digit that covers every remaining difference leaves finished buckets,
/// so no sample or run check can select a cheaper partition.
pub(super) fn complete_digit(varying: u128) -> Option<PackedDigit> {
    (varying != 0 && (varying.count_ones() as usize) <= SPLIT_BITS)
        .then(|| PackedDigit::from_mask(varying))
}

/// Chooses a partition for a nonconstant node larger than its tile budget.
pub(super) fn plan_node<T, E: Extract<T>>(
    records: &[T],
    varying: u128,
    tile_len: usize,
    extractor: &mut E,
) -> NodePlan<E::Value> {
    if let Some(packed) = complete_digit(varying) {
        return NodePlan::from_packed(packed);
    }
    let sample = (records.len() >= 4 * tile_len).then(|| KeySample::collect(records, extractor));
    if let Some(equal) = sample.as_ref().and_then(KeySample::mode) {
        return NodePlan::Equal(equal);
    }
    let top = bit_len(varying);
    if let Some((boundary, set)) = two_runs(records, top - 1, extractor) {
        NodePlan::Runs { boundary, set }
    } else {
        let sample = sample.unwrap_or_else(|| KeySample::collect(records, extractor));
        if records.len() >= 2 * tile_len
            && let Some(equal) = sample.mode()
        {
            return NodePlan::Equal(equal);
        }
        NodePlan::from_packed(choose_split_digit(
            records.len(),
            core::mem::size_of::<T>(),
            varying,
            tile_len,
            &sample,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::key::Direct;
    use alloc::vec::Vec;
    #[test]
    fn sampled_keys_cover_short_inputs_and_top_buckets() {
        for len in [1, 7, 8, 9, 63, 127, 128, 129, 1024] {
            let records: Vec<u64> = (0..len).map(|index| (index * 7919) as u64).collect();
            let sample = KeySample::collect(&records, &mut Direct);
            assert_eq!(sample.len, len.min(KEY_SAMPLE_LEN));
            if len <= KEY_SAMPLE_LEN {
                let mut expected = records.clone();
                expected.sort_unstable();
                assert_eq!(&sample.keys[..sample.len], expected);
            }
            for width in 1..=MAX_SPLIT_BITS {
                let digit = Digit {
                    shift: 24 - width,
                    width,
                };
                let mut buckets: Vec<_> = sample.keys[..sample.len]
                    .iter()
                    .map(|key| key & digit.mask::<u64>())
                    .collect();
                buckets.sort_unstable();
                buckets.dedup();
                assert_eq!(
                    sample.top_digit_occupancy(PackedDigit::from_mask(digit.mask::<u128>())),
                    buckets.len()
                );
            }
        }
    }

    #[test]
    fn locally_ordered_nodes_keep_the_initial_split_width() {
        // Neighbouring records share their top digit. A sample of adjacent
        // keys would under-count occupancy and widen past what it can test.
        let records: Vec<u64> = (0..65536).collect();
        let sample = KeySample::collect(&records, &mut Direct);
        assert_eq!(
            choose_split_digit(records.len(), 8, 0xffff, 512, &sample).width,
            8
        );
    }

    #[test]
    fn concentrated_windows_pack_varying_bits_without_empty_buckets() {
        // Two clusters 2^63 apart, each uniform over 2^40 keys: packing the top
        // varying bits skips the 23 constant bits between bit 63 and bit 39 so
        // an 8-bit split populates all 256 buckets without widening.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let records: Vec<u64> = (0..65536)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & (1 << 63)) | (state & ((1 << 40) - 1))
            })
            .collect();
        let varying = (1u128 << 63) | ((1 << 40) - 1);
        let sample = KeySample::collect(&records, &mut Direct);
        let chosen = choose_split_digit(records.len(), 8, varying, 512, &sample);
        assert_eq!(chosen.width, 8);
        assert_eq!(chosen.mask, (1u128 << 63) | (0x7fu128 << 33));
    }
}
