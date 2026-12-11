// SPDX-License-Identifier: BSD-2-Clause

use super::*;
use crate::engine::key::Direct;
use alloc::vec::Vec;
#[test]
fn sampled_keys_cover_short_inputs_and_top_buckets() {
    for len in [1, 7, 8, 9, 63, 127, 128, 129, 1024] {
        let records: Vec<u64> = (0..len).map(|index| (index * 7919) as u64).collect();
        let sample = KeySample::collect(&records, &mut Direct);
        assert_eq!(sample.1, len.min(KEY_SAMPLE_LEN));
        if len <= KEY_SAMPLE_LEN {
            let mut expected = records.clone();
            expected.sort_unstable();
            assert_eq!(&sample.0[..sample.1], expected);
        }
        for width in 1..=MAX_SPLIT_BITS {
            let digit = Digit {
                shift: 24 - width,
                width,
            };
            let mut buckets: Vec<_> = sample.0[..sample.1]
                .iter()
                .map(|key| key & digit.mask::<u64>())
                .collect();
            buckets.sort_unstable();
            buckets.dedup();
            assert_eq!(sample.occupancy(digit.mask::<u64>()), buckets.len());
        }
    }
}

#[test]
fn locally_ordered_nodes_keep_the_initial_split_width() {
    // Neighbouring records share their top digit. A sample of adjacent
    // keys would under-count occupancy and widen past what it can test.
    let records: Vec<u64> = (0..65536).collect();
    let sample = KeySample::collect(&records, &mut Direct);
    assert!(matches!(
        choose_split(records.len(), 8, 1, 16, 0xffff, 512, &sample),
        NodePlan::Digit(Digit { width: 8, .. })
    ));
}

#[test]
fn bimodal_nodes_pack_two_runs_and_sparse_multirun_keeps_contiguous_width() {
    // Two clusters 2^63 apart, each uniform over 2^40 keys: pack the top
    // bit with the highest 7 varying lower bits into one 8-bit two-run pass.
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
    assert_eq!(core::mem::size_of::<NodePlan<u64>>(), 24);
    assert!(matches!(
        choose_split(records.len(), 8, 1, 64, varying, 512, &sample),
        NodePlan::Packed(runs)
            if runs.high() == Digit { shift: 63, width: 1 }
                && runs.low() == Digit { shift: 33, width: 7 }
    ));

    // More than two runs within the split width cannot be packed into two
    // runs and must not widen across interior constant bits.
    let sparse = (1u128 << 63) | (1u128 << 40) | (1u128 << 20);
    assert!(matches!(
        choose_split(records.len(), 8, 1, 64, sparse, 512, &sample),
        NodePlan::Digit(Digit { width: 8, .. })
    ));
    assert!(matches!(
        complete_split::<u64>((0xfu128 << 60) | 0xf),
        Some(NodePlan::Packed(runs)) if runs.width() == 8
    ));
    assert!(complete_split::<u64>(sparse).is_none());
}

#[test]
fn large_nodes_keep_full_radix_width_without_starvation() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let records: Vec<u64> = (0..128)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        })
        .collect();
    let sample = KeySample::collect(&records, &mut Direct);
    for (bytes, tile_len) in [(8usize, 8192usize), (128, 512)] {
        assert!(matches!(
            choose_split(
                1_000_000_000,
                bytes,
                8,
                64,
                u64::MAX as u128,
                tile_len,
                &sample
            ),
            NodePlan::Digit(Digit { width: 8..=12, .. })
        ));
        assert!(matches!(
            choose_split(
                1_000_000_000,
                bytes,
                1,
                64,
                u64::MAX as u128,
                tile_len,
                &sample
            ),
            NodePlan::Digit(Digit { width: 4..=12, .. })
        ));
    }
}
