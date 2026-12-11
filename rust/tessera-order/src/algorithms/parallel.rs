// SPDX-License-Identifier: BSD-2-Clause

//! Rayon sorting entry points and their record and extractor bounds.

use crate::engine::{self, ByKey, Direct, ParTie, RadixKey};
use alloc::vec::Vec;

/// Sorts keys stably through the Rayon entry point.
///
/// Available with the `rayon` feature. Ordering and stability are the same as
/// [`crate::sort`], including floats and [`Reverse`](core::cmp::Reverse).
/// Small inputs and one-thread pools use the serial engine; large inputs
/// partition the root and sort completed buckets across Rayon's current pool.
///
/// # Memory
///
/// For pool width `P`, auxiliary space is O(P√n) for fixed record size and
/// key width. Root scratch and directories use O(√(nP)). Up to the fixed root
/// fan-out R of 4096 finishers can retain serial scratch, including suspended
/// callbacks; checked-out and pooled allocations both count. Whole-child tiles
/// have bounded byte and cursor capacity, independent of n. Direct counting
/// uses O(PR) histogram storage. No contiguous n-record output or private bucket
/// staging is allocated. Rayon runtime storage and thread stacks are separate.
///
/// # Examples
///
/// ```
/// let mut keys = [42u64, 7, 19, 7, 3];
/// tessera_order::par_sort(&mut keys);
/// assert_eq!(keys, [3, 7, 7, 19, 42]);
/// ```
pub fn par_sort<K: RadixKey>(values: &mut [K]) {
    engine::par_sort::<K, _>(values, Direct);
}

/// Sorts records stably by a key through the Rayon entry point.
///
/// Available with the `rayon` feature. Ordering, stability and record
/// preservation are the same as [`crate::sort_by_key`]. Records need
/// `Send`, but do not need `Sync`, `Copy`, `Clone`, `Default` or `Ord`. Small
/// inputs and one-thread pools use the serial engine.
///
/// # Key function
///
/// `key` must implement `Fn + Sync` so Rayon jobs can borrow it concurrently.
/// It does not need `Send` or `Clone`. It may run concurrently, any number of
/// times per record and in any order. The key must stay the same for each
/// record throughout the call to obtain a stable sorted result. Inconsistent
/// keys may cause a panic or leave the result's order unspecified, with every
/// record still present exactly once.
///
/// # Panics
///
/// If `key` unwinds, the same record preservation and lack of rollback as for
/// [`crate::sort_by_key`] apply, including changes through interior mutability.
/// Other tasks may still call `key`, but all tasks join and every record is
/// restored before the panic reaches the caller. If multiple tasks panic,
/// which panic propagates is unspecified.
///
/// # Memory
///
/// Uses the same O(P√n) auxiliary-space bound as [`par_sort`] for
/// pool width `P` and fixed record size and key width. Reentrant callbacks can
/// retain serial scratch for up to the fixed root fan-out, not just `P` buckets.
/// A nested public call owns its own scratch; suspended outer buffers remain
/// charged to the outer call.
///
/// # Examples
///
/// ```
/// use core::cmp::Reverse;
///
/// let mut rows = [(2u32, "first"), (1, "middle"), (2, "last")];
/// tessera_order::par_sort_by_key(&mut rows, |row| Reverse(row.0));
/// assert_eq!(rows, [(2, "first"), (2, "last"), (1, "middle")]);
/// ```
pub fn par_sort_by_key<T, K, F>(values: &mut [T], key: F)
where
    T: Send,
    K: RadixKey,
    F: Fn(&T) -> K + Sync,
{
    engine::par_sort::<T, _>(values, ByKey(&key));
}

/// Returns the indices that would sort `values` in ascending order, using
/// Rayon's current pool without moving `values`.
///
/// Available with the `rayon` feature. Result order and tie resolution match
/// [`crate::argsort`]: equal keys keep ascending source-index order. Small
/// inputs and one-thread pools use the serial engine.
///
/// # Memory
///
/// Allocates the O(n) index output plus the same O(P√n) auxiliary workspace
/// bound as [`par_sort`]. No second n-record staging buffer is allocated.
///
/// # Examples
///
/// ```
/// let values = [3u64, 1, 3, 2];
/// assert_eq!(tessera_order::par_argsort(&values), [1, 3, 0, 2]);
/// ```
#[must_use]
pub fn par_argsort<K: RadixKey>(values: &[K]) -> Vec<usize> {
    engine::par_argsort(values, Direct)
}

/// Returns the indices that would sort `values` by a key function, using
/// Rayon's current pool without moving `values`.
///
/// Available with the `rayon` feature. Result order and tie resolution match
/// [`crate::argsort_by_key`]. Source records are shared across workers and need
/// `Sync`, not `Send`, `Copy`, `Clone`, `Default` or `Ord`.
///
/// # Key function
///
/// `key` must implement `Fn + Sync` and may run concurrently, any number of
/// times per record and in any order. Consistent keys produce the exact stable
/// permutation; inconsistent keys may cause a panic or return a permutation of
/// `0..values.len()` in an unspecified order.
///
/// # Panics
///
/// If `key` unwinds, all tasks join, the partial index output is discarded and
/// the panic propagates. Source records are never moved, and changes made
/// through interior mutability remain visible in `values`.
///
/// # Memory
///
/// Allocates the O(n) index output plus the same O(P√n) auxiliary workspace
/// bound as [`par_sort_by_key`].
///
/// # Examples
///
/// ```
/// let rows = [(2u32, "first"), (1, "middle"), (2, "last")];
/// assert_eq!(tessera_order::par_argsort_by_key(&rows, |r| r.0), [1, 0, 2]);
/// ```
#[must_use]
pub fn par_argsort_by_key<T, K, F>(values: &[T], key: F) -> Vec<usize>
where
    T: Sync,
    K: RadixKey,
    F: Fn(&T) -> K + Sync,
{
    engine::par_argsort(values, ByKey(&key))
}

/// Sorts records stably in parallel by a fixed-width prefix key, then invokes
/// `tie` on each contiguous equal-prefix run of at least two records.
///
/// Available with the `rayon` feature. Records in every `tie` band enter in
/// stable input order, and disjoint equal-prefix bands may run `tie`
/// concurrently across Rayon's current pool.
///
/// # Key, tie and panic contracts
///
/// Both `prefix` and `tie` implement `Fn + Sync`. If either unwinds, all
/// concurrent tasks join and every original record is restored to `values`
/// exactly once before the panic propagates (provided `tie` preserves its band
/// slice on unwind).
///
/// # Examples
///
/// ```
/// let mut events = [
///     (2u128, 30u64, "b"),
///     (1, 40, "x"),
///     (2, 10, "a"),
///     (2, 30, "c"),
/// ];
/// tessera_order::par_sort_by_prefix(
///     &mut events,
///     |e| e.0,
///     |ties| tessera_order::par_sort_by_key(ties, |e| e.1),
/// );
/// assert_eq!(
///     events,
///     [(1, 40, "x"), (2, 10, "a"), (2, 30, "b"), (2, 30, "c")]
/// );
/// ```
pub fn par_sort_by_prefix<T, K, P, F>(values: &mut [T], prefix: P, tie: F)
where
    T: Send,
    K: RadixKey,
    P: Fn(&T) -> K + Sync,
    F: Fn(&mut [T]) + Sync,
{
    engine::par_sort_with_ties::<T, _, _>(values, ByKey(&prefix), ParTie(&tie));
}

/// Returns the indices that would sort `values` in parallel by a fixed-width
/// prefix key, invoking `tie` on each contiguous equal-prefix index run of
/// length at least two without moving `values`.
///
/// Available with the `rayon` feature. Indices passed to `tie` lie in
/// `0..values.len()` and enter in ascending source-index order; disjoint tie
/// bands may run concurrently across Rayon's current pool.
///
/// # Key, tie and panic contracts
///
/// Both `prefix` and `tie` implement `Fn + Sync`. To obtain a permutation of
/// `0..values.len()`, `tie` must only permute the indices in the slice it
/// receives without overwriting, duplicating or introducing other index values.
/// If `prefix` or `tie` unwinds, all concurrent tasks join, the partial index
/// output is discarded and the panic propagates. Source records are never
/// moved, and changes made through interior mutability remain visible in
/// `values`.
///
/// # Examples
///
/// ```
/// let events = [(2u128, 30u64), (1, 40), (2, 10), (2, 30)];
/// let idx = tessera_order::par_argsort_by_prefix(
///     &events,
///     |e| e.0,
///     |ties| tessera_order::par_sort_by_key(ties, |&i| events[i].1),
/// );
/// assert_eq!(idx, [1, 2, 0, 3]);
/// ```
#[must_use]
pub fn par_argsort_by_prefix<T, K, P, F>(values: &[T], prefix: P, tie: F) -> Vec<usize>
where
    T: Sync,
    K: RadixKey,
    P: Fn(&T) -> K + Sync,
    F: Fn(&mut [usize]) + Sync,
{
    engine::par_argsort_with_ties(values, ByKey(&prefix), ParTie(&tie))
}

/// Renamed to [`par_sort`]; the contract is unchanged.
#[deprecated(since = "0.2.0", note = "renamed to `par_sort`")]
pub fn par_stable_sort<K: RadixKey>(values: &mut [K]) {
    par_sort(values);
}

/// Renamed to [`par_sort_by_key`]; the contract is unchanged.
#[deprecated(since = "0.2.0", note = "renamed to `par_sort_by_key`")]
pub fn par_stable_sort_by_key<T, K, F>(values: &mut [T], key: F)
where
    T: Send,
    K: RadixKey,
    F: Fn(&T) -> K + Sync,
{
    par_sort_by_key(values, key);
}
