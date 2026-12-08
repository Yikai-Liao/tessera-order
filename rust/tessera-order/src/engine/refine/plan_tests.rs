// SPDX-License-Identifier: BSD-2-Clause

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
