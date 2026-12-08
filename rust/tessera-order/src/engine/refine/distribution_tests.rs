// SPDX-License-Identifier: BSD-2-Clause

//! Recovery when a category callback unwinds during stable distribution.

use crate::engine::unwind;

fn distribute<T>(values: &mut [T], mut predicate: impl FnMut(&T) -> bool) {
    super::distribute(values, 0, 1, |record| !predicate(record));
}

#[test]
fn tile_and_block_failures_restore_owned_and_borrowed_records() {
    // 65 records fit a tile; 129 exceed its byte capacity and scatter through
    // blocks. Both retain failures before/after a block boundary under Miri.
    for len in [65, 129] {
        for failure in [1, 32, 33, len / 2, len] {
            let (drops, mut records) = unwind::Drops::records(len, |id| [id as u8; 512]);
            let mut calls = 0;
            let outcome = unwind::catch(|| {
                distribute(&mut records, |r| {
                    assert_eq!(r.id, calls);
                    calls += 1;
                    assert_ne!(calls, failure, "predicate failed");
                    r.id % 3 == 0
                })
            });
            assert!(outcome.is_err());
            assert_eq!(calls, failure, "classifier ran during recovery");
            drops.assert_live(&records);
            assert!(records.iter().all(|r| r.value == [r.id as u8; 512]));
            drops.assert_dropped(records);
        }
    }
    let mut values: Vec<_> = (0..129).collect();
    // Padding forces borrowed records through blocks without a large Miri input.
    let mut records: Vec<_> = values
        .iter_mut()
        .enumerate()
        .map(|(id, value)| (id, value, [0u8; 512]))
        .collect();
    let mut calls = 0;
    assert!(
        unwind::catch(|| distribute(&mut records, |_| {
            calls += 1;
            assert_ne!(calls, 33);
            calls % 2 == 0
        }))
        .is_err()
    );
    records.sort_by_key(|r| r.0);
    for (id, (original, value, _padding)) in records.iter_mut().enumerate() {
        assert_eq!(*original, id);
        assert_eq!(**value, id);
        **value += 129;
    }
    drop(records);
    assert_eq!(values, (129..258).collect::<Vec<_>>());
}
