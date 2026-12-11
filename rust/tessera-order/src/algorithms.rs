// SPDX-License-Identifier: BSD-2-Clause

//! Public ordering operations over the private engine.
//!
//! These entry points choose the extractor or build the operation's index or
//! key buffer. Engine operations own their workspace and record recovery.

pub(super) mod bytes;
pub(super) mod cached;
#[cfg(feature = "rayon")]
pub(super) mod parallel;

use crate::engine::{self, ByKey, Direct, RadixKey, TieFn};
use alloc::vec::Vec;

/// Sorts keys in ascending order, keeping equal keys in input order.
///
/// The order is the encoded order documented on [`RadixKey`]: integers in their
/// usual order, floats as [`f64::total_cmp`], and [`Reverse`](core::cmp::Reverse)
/// keys descending.
///
/// # Memory
///
/// Allocates the scratch described in the [crate documentation](crate#memory)
/// and frees it before returning. Inputs that are already ordered or constant
/// do not allocate.
///
/// # Examples
///
/// ```
/// let mut values = [0.5f64, -0.0, f64::NAN, 0.0, -1.0];
/// tessera_order::sort(&mut values);
/// let bits: Vec<u64> = values.iter().map(|x| x.to_bits()).collect();
/// let expected = [-1.0f64, -0.0, 0.0, 0.5, f64::NAN].map(f64::to_bits);
/// assert_eq!(bits, expected);
/// ```
pub fn sort<K: RadixKey>(values: &mut [K]) {
    engine::sort::<K, _>(values, Direct);
}

/// Sorts records by a key, keeping records with equal keys in input order.
///
/// `key` maps a record to a [`RadixKey`]. Records of any type are moved, never
/// cloned or dropped, so `String`, `Box<T>` and `&mut T` records are fine.
///
/// # Key function
///
/// `key` may be called any number of times per record, in any order. It must
/// return the same key for a record throughout the call to obtain a stable
/// sorted result. Inconsistent keys may cause a panic or a return with the
/// result in unspecified order; either way every record remains in the slice.
///
/// # Panics
///
/// If `key` unwinds, the panic propagates after `values` again holds every
/// original record exactly once, in an unspecified order. Changes made
/// through interior mutability remain visible; side effects are not rolled
/// back. Recovery does not call `key`.
///
/// # Memory
///
/// As [`sort`], plus up to two bytes per tile record of cached bucket
/// IDs.
///
/// # Examples
///
/// ```
/// struct Row {
///     timestamp: i64,
///     name: String,
/// }
///
/// let mut rows = vec![
///     Row { timestamp: 30, name: "c".into() },
///     Row { timestamp: 10, name: "a".into() },
///     Row { timestamp: 30, name: "d".into() },
/// ];
/// tessera_order::sort_by_key(&mut rows, |row| row.timestamp);
/// let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
/// assert_eq!(names, ["a", "c", "d"]);
/// ```
pub fn sort_by_key<T, K, F>(values: &mut [T], key: F)
where
    K: RadixKey,
    F: FnMut(&T) -> K,
{
    engine::sort::<T, _>(values, ByKey(key));
}

/// Sorts records stably by a fixed-width prefix key, then invokes `tie` on
/// each contiguous equal-prefix run of at least two records.
///
/// Records in every `tie` band are already in stable input order. `tie` is not
/// called on singleton or empty groups, so unique prefixes finish in pure radix
/// time without invoking `tie`. Chain `sort_by_prefix`, [`sort_by_key`] or
/// [`crate::sort_by_bytes`] inside `tie` to sort arbitrarily wide multi-column
/// schemas, or call [`slice::sort_by`] as a fallback comparator on rare ties.
///
/// # Key and tie functions
///
/// `prefix` follows the repeatability and inconsistent-key rules of
/// [`sort_by_key`]. Under an inconsistent `prefix`, `tie` may receive arbitrary
/// disjoint sub-slices of length at least two.
///
/// # Panics
///
/// If either `prefix` or `tie` unwinds, every original record remains in
/// `values` exactly once (provided `tie` itself preserves slice elements on
/// unwind, as Tessera and standard library slice sorts do).
///
/// # Memory
///
/// Uses the workspace of [`sort_by_key`], plus any workspace `tie` allocates
/// for an equal-prefix band.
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
/// tessera_order::sort_by_prefix(
///     &mut events,
///     |e| e.0,
///     |ties| tessera_order::sort_by_key(ties, |e| e.1),
/// );
/// assert_eq!(
///     events,
///     [(1, 40, "x"), (2, 10, "a"), (2, 30, "b"), (2, 30, "c")]
/// );
/// ```
pub fn sort_by_prefix<T, K, P, F>(values: &mut [T], prefix: P, tie: F)
where
    K: RadixKey,
    P: FnMut(&T) -> K,
    F: FnMut(&mut [T]),
{
    engine::sort_with_ties::<T, _, _>(values, ByKey(prefix), TieFn(tie));
}

/// Returns the indices that would sort `values` by a fixed-width prefix key,
/// invoking `tie` on each contiguous equal-prefix index run of length at least
/// two without moving `values`.
///
/// Indices passed to `tie` lie in `0..values.len()` and enter in ascending
/// source-index order. Chain [`sort_by_key`], `sort_by_prefix` or
/// [`slice::sort_by`] on `ties: &mut [usize]` to order remaining fields stably.
/// To obtain a permutation of `0..values.len()`, `tie` must only permute the
/// indices in the slice it receives without overwriting, duplicating or
/// introducing other index values.
///
/// # Panics
///
/// If `prefix` or `tie` unwinds, the partial index output is discarded and
/// the panic propagates. Source records are never moved, and changes made
/// through interior mutability remain visible in `values`.
///
/// # Examples
///
/// ```
/// let events = [(2u128, 30u64), (1, 40), (2, 10), (2, 30)];
/// let idx = tessera_order::argsort_by_prefix(
///     &events,
///     |e| e.0,
///     |ties| tessera_order::sort_by_key(ties, |&i| events[i].1),
/// );
/// assert_eq!(idx, [1, 2, 0, 3]);
/// ```
#[must_use]
pub fn argsort_by_prefix<T, K, P, F>(values: &[T], prefix: P, tie: F) -> Vec<usize>
where
    K: RadixKey,
    P: FnMut(&T) -> K,
    F: FnMut(&mut [usize]),
{
    engine::argsort_with_ties(values, ByKey(prefix), TieFn(tie))
}

/// Renamed to [`sort`]; the contract is unchanged.
#[deprecated(since = "0.2.0", note = "renamed to `sort`")]
pub fn stable_sort<K: RadixKey>(values: &mut [K]) {
    sort(values);
}

/// Renamed to [`sort_by_key`]; the contract is unchanged.
#[deprecated(since = "0.2.0", note = "renamed to `sort_by_key`")]
pub fn stable_sort_by_key<T, K, F>(values: &mut [T], key: F)
where
    K: RadixKey,
    F: FnMut(&T) -> K,
{
    sort_by_key(values, key);
}

/// Returns the indices that would sort `values`, without moving them.
///
/// `numpy.argsort(kind="stable")`: `values[result[i]]` is the `i`th key of
/// [`sort`], and equal keys keep ascending index order. The O(n) index
/// result is output space; sorting it uses the sorting workspace in addition.
///
/// # Examples
/// ```
/// let values = [3u64, 1, 3, 2];
/// assert_eq!(tessera_order::argsort(&values), [1, 3, 0, 2]);
/// ```
#[must_use]
pub fn argsort<K: RadixKey>(values: &[K]) -> Vec<usize> {
    engine::argsort(values, Direct)
}

/// Returns the indices that would sort `values` by a key function.
///
/// Result and memory follow [`argsort`]; key calls follow
/// [`sort_by_key`]. If keys are inconsistent, the call may panic or
/// return a permutation of the source indices in an unspecified order.
///
/// # Panics
///
/// If `key` unwinds, the partial index output is discarded and the panic
/// propagates. The source records are never moved, and changes made through
/// interior mutability remain visible in `values`.
///
/// # Examples
/// ```
/// let rows = [(2u32, "first"), (1, "middle"), (2, "last")];
/// assert_eq!(tessera_order::argsort_by_key(&rows, |r| r.0), [1, 0, 2]);
/// ```
#[must_use]
pub fn argsort_by_key<T, K, F>(values: &[T], key: F) -> Vec<usize>
where
    K: RadixKey,
    F: FnMut(&T) -> K,
{
    engine::argsort(values, ByKey(key))
}

/// Places the record that [`sort`] would place at `index`, and
/// partitions the rest around it.
///
/// Like [`slice::select_nth_unstable`], with equal keys resolved as the stable sort
/// resolves them: the selected record is that sort's record at `index`, and the
/// two outer regions contain exactly its records before and after. Equal keys
/// retain their input order throughout the slice. Records with different
/// keys may appear in any order within a region. The workspace bound is
/// that of [`sort`].
///
/// # Panics
///
/// Panics if `index >= values.len()`, including on an empty slice, before
/// moving any records.
///
/// # Examples
/// ```
/// let mut values = [9u64, 3, 1, 7, 2];
/// let (before, selected, after) = tessera_order::select_nth(&mut values, 2);
/// assert_eq!(*selected, 3);
/// assert!(before.iter().all(|v| *v < 3));
/// assert!(after.iter().all(|v| *v > 3));
/// ```
pub fn select_nth<K: RadixKey>(values: &mut [K], index: usize) -> (&mut [K], &mut K, &mut [K]) {
    engine::select_nth(values, index, Direct)
}

/// Places the record that [`sort_by_key`] would place at `index`.
///
/// Result and memory follow [`select_nth`]; key calls follow
/// [`sort_by_key`]. If keys are inconsistent, the call may panic or
/// return without guarantees about which records occupy the three regions.
///
/// # Panics
///
/// Panics if `index >= values.len()`, including on an empty slice, before
/// calling `key` or moving any records. If `key` unwinds, the panic propagates
/// after all original records are back in `values` exactly once, in an
/// unspecified order. As with [`sort_by_key`], changes made through
/// interior mutability remain visible, and recovery does not call `key`.
pub fn select_nth_by_key<T, K, F>(
    values: &mut [T],
    index: usize,
    key: F,
) -> (&mut [T], &mut T, &mut [T])
where
    K: RadixKey,
    F: FnMut(&T) -> K,
{
    engine::select_nth(values, index, ByKey(key))
}
