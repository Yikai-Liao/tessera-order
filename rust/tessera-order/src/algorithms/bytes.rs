// SPDX-License-Identifier: BSD-2-Clause

//! Variable-length byte and string slice ordering via 15-byte + length `u128` prefixes.
//!
//! Each radix pass packs up to 15 payload bytes at `offset` in big-endian order above one
//! clamped tail-length byte `min(tail.len(), 16)` in bits `0..8` of a `u128`. Any two byte
//! slices with `tail.len() <= 15` have equal `u128` encodings if and only if their tails are
//! byte-for-byte equal, so equal-prefix bands of short slices finish in O(1) without
//! comparisons. Bands with `tail.len() >= 16` share one continuation planner (`plan_continuation`)
//! and one iterative work stack (`run_work_stack`), skipping shared common prefixes across each
//! band and switching after a bounded recursion depth to O(√n) iterative scheduling.

use alloc::vec::Vec;
use core::{cell::RefCell, ops::Range};

const PREFIX_BYTES: usize = 15;
const LEAF_CAP: usize = 64;
const MAX_RECURSIVE_PASSES: usize = 16;

#[inline(always)]
fn byte_prefix(bytes: &[u8], offset: usize) -> u128 {
    let tail = bytes.get(offset..).unwrap_or(&[]);
    if let Some((head, _)) = tail.split_first_chunk::<16>() {
        return (u128::from_be_bytes(*head) & !0xff) | 16;
    }
    let mut buf = [0u8; 16];
    buf[..tail.len()].copy_from_slice(tail);
    buf[PREFIX_BYTES] = tail.len() as u8;
    u128::from_be_bytes(buf)
}

#[inline]
fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let (ac, ar) = a[..n].as_chunks::<8>();
    let (bc, br) = b[..n].as_chunks::<8>();
    for (i, (x, y)) in ac.iter().zip(bc).enumerate() {
        let diff = u64::from_be_bytes(*x) ^ u64::from_be_bytes(*y);
        if diff != 0 {
            return i * 8 + (diff.leading_zeros() as usize / 8);
        }
    }
    ac.len() * 8 + ar.iter().zip(br).take_while(|(x, y)| x == y).count()
}

trait ByteBackend<Item> {
    fn bytes<'a>(&'a self, item: &'a Item) -> &'a [u8];
    fn is_sorted_from(&self, slice: &[Item], offset: usize) -> bool;
    fn finish_leaf(&self, band: &mut [Item], next_offset: usize);

    #[inline(always)]
    fn prefix(&self, item: &Item, offset: usize) -> u128 {
        byte_prefix(self.bytes(item), offset)
    }
}

struct RecordBytes<'c, F>(&'c RefCell<F>);

impl<T, F: FnMut(&T) -> &[u8]> ByteBackend<T> for RecordBytes<'_, F> {
    #[inline(always)]
    fn bytes<'a>(&'a self, item: &'a T) -> &'a [u8] {
        (*self.0.borrow_mut())(item)
    }

    #[inline]
    fn is_sorted_from(&self, slice: &[T], offset: usize) -> bool {
        let f = &mut *self.0.borrow_mut();
        slice
            .windows(2)
            .all(|w| f(&w[0]).get(offset..).unwrap_or(&[]) <= f(&w[1]).get(offset..).unwrap_or(&[]))
    }

    #[inline]
    fn finish_leaf(&self, band: &mut [T], next_offset: usize) {
        if self.is_sorted_from(band, next_offset) {
            return;
        }
        let f = &mut *self.0.borrow_mut();
        band.sort_by(|a, b| {
            let ka = f(a).get(next_offset..).unwrap_or(&[]);
            let kb = f(b).get(next_offset..).unwrap_or(&[]);
            ka.cmp(kb)
        });
    }
}

struct IndexBytes<'v, 'c, T, F>(&'v [T], &'c RefCell<F>);

impl<T, F: FnMut(&T) -> &[u8]> ByteBackend<usize> for IndexBytes<'_, '_, T, F> {
    #[inline(always)]
    fn bytes<'a>(&'a self, &idx: &'a usize) -> &'a [u8] {
        (*self.1.borrow_mut())(&self.0[idx])
    }

    #[inline]
    fn is_sorted_from(&self, slice: &[usize], offset: usize) -> bool {
        let f = &mut *self.1.borrow_mut();
        slice.windows(2).all(|w| {
            let ka = f(&self.0[w[0]]).get(offset..).unwrap_or(&[]);
            let kb = f(&self.0[w[1]]).get(offset..).unwrap_or(&[]);
            (ka, w[0]) <= (kb, w[1])
        })
    }

    #[inline]
    fn finish_leaf(&self, band: &mut [usize], next_offset: usize) {
        let f = &mut *self.1.borrow_mut();
        band.sort_unstable_by(|&a, &b| {
            let ka = f(&self.0[a]).get(next_offset..).unwrap_or(&[]);
            let kb = f(&self.0[b]).get(next_offset..).unwrap_or(&[]);
            ka.cmp(kb).then_with(|| a.cmp(&b))
        });
    }
}

#[cfg(feature = "rayon")]
struct ParRecordBytes<'f, F>(&'f F);

#[cfg(feature = "rayon")]
impl<T, F: Fn(&T) -> &[u8] + Sync> ByteBackend<T> for ParRecordBytes<'_, F> {
    #[inline(always)]
    fn bytes<'a>(&'a self, item: &'a T) -> &'a [u8] {
        (self.0)(item)
    }

    #[inline]
    fn is_sorted_from(&self, slice: &[T], offset: usize) -> bool {
        slice.windows(2).all(|w| {
            (self.0)(&w[0]).get(offset..).unwrap_or(&[])
                <= (self.0)(&w[1]).get(offset..).unwrap_or(&[])
        })
    }

    #[inline]
    fn finish_leaf(&self, band: &mut [T], next_offset: usize) {
        if self.is_sorted_from(band, next_offset) {
            return;
        }
        band.sort_by(|a, b| {
            let ka = (self.0)(a).get(next_offset..).unwrap_or(&[]);
            let kb = (self.0)(b).get(next_offset..).unwrap_or(&[]);
            ka.cmp(kb)
        });
    }
}

#[cfg(feature = "rayon")]
struct ParIndexBytes<'v, 'f, T, F>(&'v [T], &'f F);

#[cfg(feature = "rayon")]
impl<T: Sync, F: Fn(&T) -> &[u8] + Sync> ByteBackend<usize> for ParIndexBytes<'_, '_, T, F> {
    #[inline(always)]
    fn bytes<'a>(&'a self, &idx: &'a usize) -> &'a [u8] {
        (self.1)(&self.0[idx])
    }

    #[inline]
    fn is_sorted_from(&self, slice: &[usize], offset: usize) -> bool {
        slice.windows(2).all(|w| {
            let ka = (self.1)(&self.0[w[0]]).get(offset..).unwrap_or(&[]);
            let kb = (self.1)(&self.0[w[1]]).get(offset..).unwrap_or(&[]);
            (ka, w[0]) <= (kb, w[1])
        })
    }

    #[inline]
    fn finish_leaf(&self, band: &mut [usize], next_offset: usize) {
        band.sort_unstable_by(|&a, &b| {
            let ka = (self.1)(&self.0[a]).get(next_offset..).unwrap_or(&[]);
            let kb = (self.1)(&self.0[b]).get(next_offset..).unwrap_or(&[]);
            ka.cmp(kb).then_with(|| a.cmp(&b))
        });
    }
}

enum Continuation {
    Done,
    Leaf(usize),
    Next { offset: usize, stack: bool },
}

/// Single policy owner deciding whether an equal-prefix band is complete, finishes as a leaf,
/// recurses at the first differing byte offset, or transitions to the O(√n) iterative stack.
fn plan_continuation<Item, B: ByteBackend<Item>>(
    band: &[Item],
    offset: usize,
    parent_len: usize,
    depth: usize,
    leaf_cap: usize,
    backend: &B,
) -> Continuation {
    let first = backend.bytes(&band[0]);
    if first.len() <= offset + PREFIX_BYTES {
        return Continuation::Done;
    }
    let next = offset + PREFIX_BYTES;
    if band.len() <= leaf_cap {
        return Continuation::Leaf(next);
    }
    if offset > 0 && band.len() >= parent_len {
        // After pass 0, `plan_continuation` lands on the exact first differing byte across
        // the parent band, so any consistent key strictly shrinks every child tie band.
        return Continuation::Done;
    }
    let ref_tail = &first[next..];
    let mut lcp = ref_tail.len();
    let mut same_len = true;
    for item in &band[1..] {
        let tail = backend.bytes(item).get(next..).unwrap_or(&[]);
        same_len &= tail.len() == ref_tail.len();
        lcp = common_prefix_len(&ref_tail[..lcp], tail);
        if lcp == 0 {
            return Continuation::Next {
                offset: next,
                stack: depth + 1 >= MAX_RECURSIVE_PASSES,
            };
        }
    }
    if !same_len || lcp < ref_tail.len() {
        Continuation::Next {
            offset: next + lcp,
            stack: depth + 1 >= MAX_RECURSIVE_PASSES,
        }
    } else {
        Continuation::Done
    }
}

fn run_work_stack<Item, B: ByteBackend<Item>>(root: &mut [Item], init_offset: usize, backend: &B) {
    if backend.is_sorted_from(root, init_offset) {
        return;
    }
    let leaf_cap = root.len().isqrt().max(LEAF_CAP);
    let elem_size = size_of::<Item>();
    let base_addr = root.as_ptr().addr();
    let mut pending: Vec<(Range<usize>, usize)> = Vec::new();
    pending.push((0..root.len(), init_offset));
    while let Some((range, offset)) = pending.pop() {
        let slice = &mut root[range];
        let cur_len = slice.len();
        super::sort_by_prefix(
            slice,
            |item| backend.prefix(item, offset),
            |band| match plan_continuation(
                band,
                offset,
                cur_len,
                MAX_RECURSIVE_PASSES,
                leaf_cap,
                backend,
            ) {
                Continuation::Done => {}
                Continuation::Leaf(next) => backend.finish_leaf(band, next),
                Continuation::Next { offset: next, .. } => {
                    let start = (band.as_ptr().addr() - base_addr) / elem_size;
                    pending.push((start..start + band.len(), next));
                }
            },
        );
    }
}

fn continue_serial<Item, B: ByteBackend<Item>>(
    band: &mut [Item],
    offset: usize,
    parent_len: usize,
    depth: usize,
    backend: &B,
) {
    match plan_continuation(band, offset, parent_len, depth, LEAF_CAP, backend) {
        Continuation::Done => {}
        Continuation::Leaf(next) => backend.finish_leaf(band, next),
        Continuation::Next {
            offset: next,
            stack: false,
        } => {
            let cur_len = band.len();
            super::sort_by_prefix(
                band,
                |item| backend.prefix(item, next),
                |sub| continue_serial(sub, next, cur_len, depth + 1, backend),
            );
        }
        Continuation::Next {
            offset: next,
            stack: true,
        } => run_work_stack(band, next, backend),
    }
}

#[cfg(feature = "rayon")]
fn continue_parallel<Item, B>(
    band: &mut [Item],
    offset: usize,
    parent_len: usize,
    depth: usize,
    backend: &B,
) where
    Item: Send,
    B: ByteBackend<Item> + Sync,
{
    match plan_continuation(band, offset, parent_len, depth, LEAF_CAP, backend) {
        Continuation::Done => {}
        Continuation::Leaf(next) => backend.finish_leaf(band, next),
        Continuation::Next {
            offset: next,
            stack: false,
        } => {
            let cur_len = band.len();
            super::parallel::par_sort_by_prefix(
                band,
                |item| backend.prefix(item, next),
                |sub| continue_parallel(sub, next, cur_len, depth + 1, backend),
            );
        }
        Continuation::Next {
            offset: next,
            stack: true,
        } => run_work_stack(band, next, backend),
    }
}

/// Sorts byte-slice or UTF-8 string values in lexicographical byte order,
/// keeping equal values in input order.
///
/// Accepts any slice whose elements implement [`AsRef<[u8]>`], including `&str`,
/// `String`, `&[u8]`, `Vec<u8>`, `Cow<'_, str>` and `Box<[u8]>`. Because UTF-8
/// code-point order matches raw byte order, `&str` and `String` sort in their
/// standard [`Ord`] order without cloning or dropping elements.
///
/// # Memory
///
/// Uses the same O(√n) workspace bound as [`crate::sort_by_key`], with no
/// allocation when `values` is already ordered.
///
/// # Examples
///
/// ```
/// let mut words = ["tessera", "radix", "rad", "radix", ""];
/// tessera_order::sort_bytes(&mut words);
/// assert_eq!(words, ["", "rad", "radix", "radix", "tessera"]);
/// ```
pub fn sort_bytes<T: AsRef<[u8]>>(values: &mut [T]) {
    sort_by_bytes(values, T::as_ref);
}

/// Sorts records by a borrowed byte-slice key in lexicographical byte order,
/// keeping records with equal byte keys in input order.
///
/// # Key function and panics
///
/// Key evaluation, inconsistent-key guarantees and panic-unwind record
/// recovery follow [`crate::sort_by_key`].
///
/// # Memory
///
/// Uses the same O(√n) workspace bound as [`crate::sort_by_key`], with no
/// allocation when `values` is already in ascending byte-key order.
///
/// # Examples
///
/// ```
/// struct Entry {
///     path: String,
///     line: u32,
/// }
///
/// let mut entries = vec![
///     Entry { path: "/var/log/b".into(), line: 2 },
///     Entry { path: "/var/log/a".into(), line: 1 },
///     Entry { path: "/var/log/b".into(), line: 9 },
/// ];
/// tessera_order::sort_by_bytes(&mut entries, |e| e.path.as_bytes());
/// let ordered: Vec<(&str, u32)> = entries.iter().map(|e| (e.path.as_str(), e.line)).collect();
/// assert_eq!(ordered, [("/var/log/a", 1), ("/var/log/b", 2), ("/var/log/b", 9)]);
/// ```
pub fn sort_by_bytes<T, F>(values: &mut [T], mut key: F)
where
    F: FnMut(&T) -> &[u8],
{
    let len = values.len();
    if len < 2 {
        return;
    }
    if size_of::<T>() == 0 {
        if !values.windows(2).all(|w| key(&w[0]) <= key(&w[1])) {
            values.sort_by(|a, b| key(a).cmp(key(b)));
        }
        return;
    }
    let cell = RefCell::new(key);
    let backend = RecordBytes(&cell);
    super::sort_by_prefix(
        values,
        |r| backend.prefix(r, 0),
        |band| continue_serial(band, 0, len, 0, &backend),
    );
}

/// Returns the indices that would sort byte-slice or string values in
/// lexicographical byte order, without moving `values`.
///
/// Result, stability and O(√n) workspace follow [`crate::argsort`].
///
/// # Examples
///
/// ```
/// let words = ["beta", "alpha", "beta", "a"];
/// assert_eq!(tessera_order::argsort_bytes(&words), [3, 1, 0, 2]);
/// ```
#[must_use]
pub fn argsort_bytes<T: AsRef<[u8]>>(values: &[T]) -> Vec<usize> {
    argsort_by_bytes(values, T::as_ref)
}

/// Returns the indices that would sort `values` by a borrowed byte-slice key,
/// without moving `values`.
///
/// Result, key-function and panic contracts follow [`crate::argsort_by_key`].
///
/// # Examples
///
/// ```
/// let rows = [(10u32, "b"), (20, "a"), (30, "b")];
/// assert_eq!(tessera_order::argsort_by_bytes(&rows, |r| r.1.as_bytes()), [1, 0, 2]);
/// ```
#[must_use]
pub fn argsort_by_bytes<T, F>(values: &[T], key: F) -> Vec<usize>
where
    F: FnMut(&T) -> &[u8],
{
    let len = values.len();
    if len < 2 {
        return (0..len).collect();
    }
    let cell = RefCell::new(key);
    let backend = IndexBytes(values, &cell);
    super::argsort_by_prefix(
        values,
        |r| byte_prefix((*cell.borrow_mut())(r), 0),
        |band| continue_serial(band, 0, len, 0, &backend),
    )
}

/// Sorts byte-slice or UTF-8 string values stably in parallel using Rayon's
/// current pool.
///
/// Available with the `rayon` feature. Ordering, stability and O(P√n)
/// auxiliary workspace match [`crate::par_sort_by_key`].
///
/// # Examples
///
/// ```
/// let mut words = ["tessera", "radix", "rad", "radix", ""];
/// tessera_order::par_sort_bytes(&mut words);
/// assert_eq!(words, ["", "rad", "radix", "radix", "tessera"]);
/// ```
#[cfg(feature = "rayon")]
pub fn par_sort_bytes<T: AsRef<[u8]> + Send>(values: &mut [T]) {
    par_sort_by_bytes(values, T::as_ref);
}

/// Sorts records stably in parallel by a borrowed byte-slice key using Rayon's
/// current pool.
///
/// Available with the `rayon` feature. Record, key-function, panic and O(P√n)
/// auxiliary workspace contracts match [`crate::par_sort_by_key`].
///
/// # Examples
///
/// ```
/// let mut rows = [(2u32, "beta"), (1, "alpha"), (3, "beta")];
/// tessera_order::par_sort_by_bytes(&mut rows, |r| r.1.as_bytes());
/// assert_eq!(rows, [(1, "alpha"), (2, "beta"), (3, "beta")]);
/// ```
#[cfg(feature = "rayon")]
pub fn par_sort_by_bytes<T, F>(values: &mut [T], key: F)
where
    T: Send,
    F: Fn(&T) -> &[u8] + Sync,
{
    let len = values.len();
    if len < 2 {
        return;
    }
    if size_of::<T>() == 0 {
        if !values.windows(2).all(|w| key(&w[0]) <= key(&w[1])) {
            values.sort_by(|a, b| key(a).cmp(key(b)));
        }
        return;
    }
    let backend = ParRecordBytes(&key);
    super::parallel::par_sort_by_prefix(
        values,
        |r| backend.prefix(r, 0),
        |band| continue_parallel(band, 0, len, 0, &backend),
    );
}

/// Returns the indices that would sort byte-slice or string values in
/// lexicographical byte order, using Rayon's current pool without moving `values`.
///
/// Available with the `rayon` feature. Result and O(P√n) auxiliary workspace
/// match [`crate::par_argsort_by_key`].
///
/// # Examples
///
/// ```
/// let words = ["beta", "alpha", "beta", "a"];
/// assert_eq!(tessera_order::par_argsort_bytes(&words), [3, 1, 0, 2]);
/// ```
#[cfg(feature = "rayon")]
#[must_use]
pub fn par_argsort_bytes<T: AsRef<[u8]> + Sync>(values: &[T]) -> Vec<usize> {
    par_argsort_by_bytes(values, T::as_ref)
}

/// Returns the indices that would sort `values` by a borrowed byte-slice key,
/// using Rayon's current pool without moving `values`.
///
/// Available with the `rayon` feature. Record, key-function, panic and O(P√n)
/// auxiliary workspace contracts match [`crate::par_argsort_by_key`].
///
/// # Examples
///
/// ```
/// let rows = [(10u32, "b"), (20, "a"), (30, "b")];
/// assert_eq!(tessera_order::par_argsort_by_bytes(&rows, |r| r.1.as_bytes()), [1, 0, 2]);
/// ```
#[cfg(feature = "rayon")]
#[must_use]
pub fn par_argsort_by_bytes<T, F>(values: &[T], key: F) -> Vec<usize>
where
    T: Sync,
    F: Fn(&T) -> &[u8] + Sync,
{
    let len = values.len();
    if len < 2 {
        return (0..len).collect();
    }
    let backend = ParIndexBytes(values, &key);
    super::parallel::par_argsort_by_prefix(
        values,
        |r| byte_prefix(key(r), 0),
        |band| continue_parallel(band, 0, len, 0, &backend),
    )
}
