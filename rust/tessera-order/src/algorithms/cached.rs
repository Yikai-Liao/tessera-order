// SPDX-License-Identifier: BSD-2-Clause

//! Sorting with one key evaluation per record.

use crate::engine::{self, RadixKey};

/// Sorts records by a key, evaluating the key function at most once per record
/// and keeping records with equal keys in input order.
///
/// Use this instead of [`crate::sort_by_key`] when `key` is expensive or must
/// not run twice for a record, as with [`slice::sort_by_cached_key`]. Records
/// of any type are moved, never cloned or dropped.
///
/// # Key function
///
/// On success, `key` is called exactly once per record, in input order, unless
/// `values` has fewer than two records or `T` is zero-sized, in which case it
/// is not called. The returned key for each record is used as-is; `key` need
/// not be repeatable.
///
/// # Panics
///
/// If `key` unwinds, the panic propagates with every original record still in
/// `values` exactly once, in an unspecified order. Changes made through
/// interior mutability remain visible; side effects are not rolled back.
/// Recovery does not call `key`.
///
/// # Memory
///
/// Caches every key, O(n) as in the standard library, also for ordered
/// inputs, whose order is known only once every key is evaluated. Keys that
/// differ only in a narrow bit set, such as category IDs, then move the
/// records once within the [`crate::sort_by_key`] scratch bound; other keys sort
/// source indices with [`crate::argsort`] workspace.
///
/// # Examples
///
/// ```
/// let mut words = ["delta", "Alpha", "charlie", "Bravo"];
/// let mut calls = 0;
/// tessera_order::sort_by_cached_key(&mut words, |word| {
///     calls += 1;
///     word.to_lowercase().as_bytes()[0]
/// });
/// assert_eq!(words, ["Alpha", "Bravo", "charlie", "delta"]);
/// assert_eq!(calls, 4);
/// ```
pub fn sort_by_cached_key<T, K, F>(values: &mut [T], key: F)
where
    K: RadixKey,
    F: FnMut(&T) -> K,
{
    engine::sort_cached(values, key);
}
