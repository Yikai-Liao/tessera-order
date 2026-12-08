// SPDX-License-Identifier: BSD-2-Clause

use super::*;
use crate::engine::key::{ByKey, Extract, Unsigned};
fn key_digit<T, E: Extract<T> + Clone + Send>(
    mut e: E,
    sh: usize,
) -> impl FnMut(&T) -> usize + Clone + Send {
    let s = E::Value::from_usize(sh);
    move |r| (e.key(r) >> s).to_usize()
}
use crate::engine::unwind::{Drops, Tracked};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn deferred_owned_and_callback_panic_preserve_records() {
    for panic in [false, true] {
        let mut rows: Vec<_> = (0..293u64)
            .map(|i| ((i * 73) % 64, alloc::format!("row {i}")))
            .collect();
        let mut expected = rows.clone();
        let result = unwind::catch(|| {
            let pending = std::sync::Mutex::new(None::<&mut [(u64, String)]>);
            partition_sharded::<{ !cfg!(miri) }, _>(
                &mut rows,
                2,
                key_digit(ByKey(|row: &(u64, alloc::string::String)| row.0), 4),
                &mut Buffers::new(),
                3,
                7,
                Some(&|_, _, child| {
                    assert!(!panic, "callback panic");
                    let mut pending = pending.lock().unwrap();
                    if let Some(previous) = pending.take() {
                        previous.sort_by_key(|row| row.0);
                    }
                    *pending = Some(child);
                }),
            );
            if let Some(previous) = pending.into_inner().unwrap() {
                previous.sort_by_key(|row| row.0);
            }
        });
        assert_eq!(result.is_err(), panic);
        if panic {
            expected.sort();
            rows.sort();
        } else {
            expected.sort_by_key(|row| row.0);
        }
        assert_eq!(rows, expected);
    }
}

#[test]
fn owned_shard_panic_restores() {
    let len = if cfg!(miri) { 19 } else { 97 };
    for fail in (0..len).chain([usize::MAX]) {
        let (drops, mut rows) = Drops::records(len, |id| ((id * 37 + 11) % 16) as u64);
        let result = unwind::catch(|| {
            partition_sharded::<{ !cfg!(miri) }, _>(
                &mut rows,
                3,
                key_digit(
                    ByKey(|row: &Tracked<u64>| {
                        assert_ne!(row.id, fail, "injected key panic");
                        row.value
                    }),
                    0,
                ),
                &mut Buffers::new(),
                4,
                5,
                None,
            );
        });
        assert_eq!(result.is_err(), fail != usize::MAX);
        drops.assert_live(&rows);
        drops.assert_dropped(rows);
    }
}

#[test]
fn exclusive_shards_preserve_records() {
    let len = if cfg!(miri) { 23 } else { 113 };
    for inconsistent in [false, true] {
        let mut backing: Vec<_> = (0..len).collect();
        let mut records: Vec<_> = backing.iter_mut().enumerate().collect();
        let calls = AtomicUsize::new(0);
        partition_sharded::<{ !cfg!(miri) }, _>(
            &mut records,
            3,
            key_digit(
                ByKey(|row: &(usize, &mut usize)| {
                    let call = calls.fetch_add(1, Ordering::Relaxed);
                    (if inconsistent {
                        call ^ row.0
                    } else {
                        row.0 * 37
                    }) as u64
                }),
                0,
            ),
            &mut Buffers::new(),
            4,
            5,
            None,
        );
        let mut ids = Vec::new();
        for (id, record) in records {
            assert_eq!(id, *record);
            *record += 1;
            ids.push(id);
        }
        ids.sort_unstable();
        assert_eq!(ids, (0..len).collect::<Vec<_>>());
        assert_eq!(backing, (1..=len).collect::<Vec<_>>());
    }
}

#[test]
fn deferred_exclusive_is_stable() {
    let len = if cfg!(miri) { 53 } else { 293 };
    let mut backing: Vec<_> = (0..len).collect();
    let mut rows: Vec<_> = backing
        .iter_mut()
        .enumerate()
        .map(|(id, r)| (((id * 73) % 64) as u64, id, r))
        .collect();
    let mut expected: Vec<_> = rows.iter().map(|r| (r.0, r.1)).collect();
    expected.sort_by_key(|r| r.0);
    let pending = std::sync::Mutex::new(None::<&mut [(u64, usize, &mut usize)]>);
    let callbacks = AtomicUsize::new(0);
    partition_sharded::<{ !cfg!(miri) }, _>(
        &mut rows,
        2,
        key_digit(ByKey(|r: &(u64, usize, &mut usize)| r.0), 4),
        &mut Buffers::new(),
        3,
        7,
        Some(&|_, _, child| {
            callbacks.fetch_add(1, Ordering::Relaxed);
            let mut pending = pending.lock().unwrap();
            if let Some(previous) = pending.take() {
                previous.sort_by_key(|r| r.0);
            }
            *pending = Some(child);
        }),
    );
    if let Some(previous) = pending.into_inner().unwrap() {
        previous.sort_by_key(|r| r.0);
    }
    assert!(callbacks.load(Ordering::Relaxed) >= 2);
    assert_eq!(
        rows.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(),
        expected
    );
    for (_, id, r) in rows {
        assert_eq!(*r, id);
        *r += 1;
    }
    assert_eq!(backing, (1..=len).collect::<Vec<_>>());
}

#[test]
fn callback_panic_restores_exclusive() {
    for consume_saved in [false, true] {
        let len = if cfg!(miri) { 53 } else { 293 };
        let mut backing: Vec<_> = (0..len).collect();
        let mut rows: Vec<_> = backing
            .iter_mut()
            .enumerate()
            .map(|(id, r)| (((id * 73) % 64) as u64, id, r))
            .collect();
        let callbacks = AtomicUsize::new(0);
        let consumed = AtomicUsize::new(0);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let pending = std::sync::Mutex::new(None::<&mut [(u64, usize, &mut usize)]>);
            partition_sharded::<{ !cfg!(miri) }, _>(
                &mut rows,
                2,
                key_digit(ByKey(|r: &(u64, usize, &mut usize)| r.0), 4),
                &mut Buffers::new(),
                3,
                7,
                Some(&|_, _, child| {
                    let mut pending = pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let position = callbacks.fetch_add(1, Ordering::Relaxed);
                    if position == 1 {
                        if consume_saved && let Some(previous) = pending.take() {
                            previous.sort_by_key(|r| r.0);
                            consumed.fetch_add(previous.len(), Ordering::Relaxed);
                        }
                        assert_eq!(pending.is_none(), consume_saved);
                        drop(pending);
                        panic!("second callback with saved or consumed exclusive bucket");
                    }
                    if position == 0 {
                        *pending = Some(child);
                    }
                }),
            );
        }));
        assert!(result.is_err());
        assert!(callbacks.load(Ordering::Relaxed) >= 2);
        assert_eq!(consumed.load(Ordering::Relaxed) > 0, consume_saved);
        let mut ids = Vec::new();
        for (_, id, r) in rows {
            assert_eq!(*r, id);
            *r += 1;
            ids.push(id);
        }
        ids.sort_unstable();
        assert_eq!(ids, (0..len).collect::<Vec<_>>());
        assert_eq!(backing, (1..=len).collect::<Vec<_>>());
    }
}
