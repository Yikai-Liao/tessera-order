// SPDX-License-Identifier: BSD-2-Clause

//! Order scans and stable insertion.

use crate::engine::{
    key::{DirectKeys, Extract, Unsigned},
    portable_simd::{SIMD_MIN, SIMD_PAIR_MIN},
};
use core::mem::ManuallyDrop;

#[inline(always)]
fn direct<T, E: Extract<T>>(r: &[T]) -> Option<DirectKeys<T>> {
    E::DIRECT.filter(|_| r.len() >= SIMD_MIN)
}

#[inline(always)]
fn direct_pair<T, E: Extract<T>>(r: &[T]) -> Option<DirectKeys<T>> {
    E::DIRECT.filter(|_| r.len() >= SIMD_PAIR_MIN)
}

#[inline]
pub(crate) fn by_key<T, E: Extract<T>>(records: &[T], extractor: &mut E) -> Option<usize> {
    if const { size_of::<T>() > 32 } || records.len() < 32 {
        let mut prev = extractor.key(records.first()?);
        return records.windows(2).position(|p| {
            let cur = extractor.key(&p[1]);
            let inv = prev > cur;
            prev = cur;
            inv
        });
    }
    let mut cur = extractor.key(&records[0]);
    for (i, rec) in records[1..4].iter().enumerate() {
        let next = extractor.key(rec);
        if cur > next {
            return Some(i);
        }
        cur = next;
    }
    let (chunks, tail) = records[4..].as_chunks::<4>();
    for (ci, c) in chunks.iter().enumerate() {
        let (k0, k1, k2, k3) = (
            extractor.key(&c[0]),
            extractor.key(&c[1]),
            extractor.key(&c[2]),
            extractor.key(&c[3]),
        );
        if (cur > k0) | (k0 > k1) | (k1 > k2) | (k2 > k3) {
            let base = 3 + ci * 4;
            return Some(if cur > k0 {
                base
            } else if k0 > k1 {
                base + 1
            } else if k1 > k2 {
                base + 2
            } else {
                base + 3
            });
        }
        cur = k3;
    }
    let base = 3 + chunks.len() * 4;
    tail.iter()
        .position(|rec| {
            let next = extractor.key(rec);
            let inv = cur > next;
            cur = next;
            inv
        })
        .map(|o| base + o)
}

#[inline]
pub(crate) fn first_inversion<T, E: Extract<T>>(r: &[T], e: &mut E) -> Option<usize> {
    direct::<T, E>(r)
        .and_then(|d| d.inv)
        .map_or_else(|| by_key(r, e), |f| f(r))
}

pub(crate) fn scan_varying_bits<T, E: Extract<T>>(r: &[T], candidate: u128, e: &mut E) -> u128 {
    if candidate == 0 || r.len() < 2 {
        return 0;
    }
    if let Some(f) = direct::<T, E>(r).and_then(|d| d.bits) {
        return f(r, candidate, false);
    }
    let first = e.key(&r[0]);
    let (mut u, mut inter, mut idx, mut batch) = (first, first, 1, 64usize);
    while idx < r.len() {
        let end = idx + batch.min(r.len() - idx);
        for rec in &r[idx..end] {
            let k = e.key(rec);
            u |= k;
            inter = inter & k;
        }
        if (u & !inter).to_u128() & candidate == candidate {
            break;
        }
        (idx, batch) = (end, batch.saturating_mul(2));
    }
    (u & !inter).to_u128() & candidate
}

struct Hole<T> {
    value: ManuallyDrop<T>,
    dest: *mut T,
}

impl<T> Drop for Hole<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `dest` is the single vacated slot and `value` restores ownership.
        unsafe { self.dest.write(ManuallyDrop::take(&mut self.value)) };
    }
}

struct MergeTail<T> {
    base: *mut T,
    left_len: usize,
    right_len: usize,
    scratch: alloc::vec::Vec<core::mem::MaybeUninit<T>>,
}

impl<T> Drop for MergeTail<T> {
    fn drop(&mut self) {
        if self.right_len > 0 {
            // SAFETY: `base[left_len .. left_len + right_len]` is the single contiguous
            // vacated hole, and `scratch[..right_len]` holds the remaining live records.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.scratch.as_ptr().cast::<T>(),
                    self.base.add(self.left_len),
                    self.right_len,
                );
            }
        }
    }
}

#[cold]
#[inline(never)]
pub(crate) fn merge_sorted_tail<T, E: Extract<T>>(slice: &mut [T], left_len: usize, ext: &mut E) {
    let right_len = slice.len() - left_len;
    if left_len == 0 || right_len == 0 {
        return;
    }
    let mut scratch = alloc::vec::Vec::<core::mem::MaybeUninit<T>>::with_capacity(right_len);
    let base = slice.as_mut_ptr();
    // SAFETY: `slice[left_len..]` holds `right_len` initialized records, moved once into
    // `scratch` so `base[left_len .. left_len + right_len]` becomes the active vacated hole.
    unsafe {
        core::ptr::copy_nonoverlapping(
            base.add(left_len),
            scratch.as_mut_ptr().cast::<T>(),
            right_len,
        );
    }
    let mut guard = MergeTail {
        base,
        left_len,
        right_len,
        scratch,
    };
    let sp = guard.scratch.as_ptr().cast::<T>();
    while guard.left_len > 0 && guard.right_len > 0 {
        // SAFETY: `left_len - 1` in `base` and `right_len - 1` in `scratch` are disjoint live
        // records; neither moves until both key evaluations complete.
        let take_right = unsafe {
            ext.key(&*guard.base.add(guard.left_len - 1)) <= ext.key(&*sp.add(guard.right_len - 1))
        };
        let dst = guard.left_len + guard.right_len - 1;
        // SAFETY: `dst` is the trailing slot of the vacated hole `left_len .. left_len + right_len`.
        unsafe {
            if take_right {
                guard.right_len -= 1;
                core::ptr::copy_nonoverlapping(sp.add(guard.right_len), guard.base.add(dst), 1);
            } else {
                guard.left_len -= 1;
                core::ptr::copy_nonoverlapping(
                    guard.base.add(guard.left_len),
                    guard.base.add(dst),
                    1,
                );
            }
        }
    }
}

#[inline]
pub(crate) fn finish_insertion<T, E: Extract<T>>(r: &mut [T], e: &mut E) {
    let _ = match direct::<T, E>(r).and_then(|d| d.ins) {
        Some(f) => f(r, usize::MAX),
        None => insertion_loop(r, usize::MAX, e, by_key),
    };
}

#[inline]
pub(crate) fn insertion_sort<T, E: Extract<T>>(r: &mut [T], b: usize, e: &mut E) -> Option<usize> {
    match direct::<T, E>(r).and_then(|d| d.ins) {
        Some(f) => f(r, b),
        None => insertion_loop(r, b, e, by_key),
    }
}

#[inline(always)]
pub(crate) fn insertion_loop<T, E: Extract<T>>(
    records: &mut [T],
    budget: usize,
    extractor: &mut E,
    mut find_inv: impl FnMut(&[T], &mut E) -> Option<usize>,
) -> Option<usize> {
    let (mut swaps, mut start) = (0usize, 0usize);
    while let Some(offset) = find_inv(&records[start..], extractor) {
        let (index, base) = (start + offset + 1, records.as_mut_ptr());
        assert!(index < records.len());
        // SAFETY: `0 < index < records.len()`; `Hole` owns the vacated slot `index - 1`.
        let mut hole = unsafe {
            let dest = base.add(index - 1);
            let value = ManuallyDrop::new(base.add(index).read());
            core::ptr::copy_nonoverlapping(dest, base.add(index), 1);
            Hole { value, dest }
        };
        swaps += 1;
        if swaps > budget {
            return None;
        }
        let key = extractor.key(&hole.value);
        while hole.dest > base {
            // SAFETY: `base <= hole.dest - 1` is initialized and distinct from `hole.dest`.
            let prev = unsafe { hole.dest.sub(1) };
            // SAFETY: `prev` is initialized and distinct from `hole.dest`.
            if unsafe { extractor.key(&*prev) } <= key {
                break;
            }
            // SAFETY: shifts `prev` right into `hole.dest`, moving the hole to `prev`.
            unsafe {
                core::ptr::copy_nonoverlapping(prev, hole.dest, 1);
                hole.dest = prev;
            }
            swaps += 1;
            if swaps > budget {
                return None;
            }
        }
        drop(hole);
        start = index;
    }
    Some(swaps)
}

#[inline]
pub(crate) fn confirm_ascending<T, E: Extract<T>>(r: &[T], e: &mut E, mut prev: E::Value) -> bool {
    if let Some(f) = direct_pair::<T, E>(r).and_then(|d| d.inv) {
        return prev <= e.key(&r[0]) && f(r).is_none();
    }
    let (chunks, tail) = r.as_chunks::<4>();
    for c in chunks {
        let mut ok = true;
        for rec in c {
            let cur = e.key(rec);
            (ok, prev) = (ok & (prev <= cur), cur);
        }
        if !ok {
            return false;
        }
    }
    tail.iter().all(|rec| {
        let cur = e.key(rec);
        let ok = prev <= cur;
        prev = cur;
        ok
    })
}

#[inline]
pub(crate) fn confirm_descending<T, E: Extract<T>>(
    r: &[T],
    e: &mut E,
    mut prev: E::Value,
    mut strict: bool,
) -> Option<bool> {
    if let Some(f) = direct_pair::<T, E>(r).and_then(|d| d.desc) {
        let k0 = e.key(&r[0]);
        return (prev >= k0).then(|| f(r, strict && prev > k0))?;
    }
    let (chunks, tail) = r.as_chunks::<4>();
    for c in chunks {
        let mut ok = true;
        for rec in c {
            let cur = e.key(rec);
            (ok, strict, prev) = (ok & (prev >= cur), strict & (prev > cur), cur);
        }
        if !ok {
            return None;
        }
    }
    for rec in tail {
        let cur = e.key(rec);
        if prev < cur {
            return None;
        }
        (strict, prev) = (strict & (prev > cur), cur);
    }
    Some(strict)
}

#[inline]
pub(crate) fn confirm_equal<T, E: Extract<T>>(r: &[T], e: &mut E, anchor: E::Value) -> bool {
    if let Some(f) = direct::<T, E>(r).and_then(|d| d.bits) {
        return e.key(&r[0]) == anchor && f(r, E::KEY_MASK, true) == 0;
    }
    r.chunks(64).all(|block| {
        let (mut u, mut inter) = (anchor, anchor);
        for rec in block {
            let k = e.key(rec);
            u |= k;
            inter = inter & k;
        }
        u == inter
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::key::ByKey;
    use alloc::vec::Vec;

    #[test]
    fn insertion_restores_the_hole_on_budget_exit_and_panic() {
        let input = [1u64, 2, 3, 0];
        let after_inner_shift = [1, 0, 2, 3];

        let mut records = input;
        let mut extract = ByKey(|key: &u64| *key);
        assert_eq!(insertion_loop(&mut records, 1, &mut extract, by_key), None);
        assert_eq!(records, after_inner_shift);

        let mut records = input;
        let mut saw_one = false;
        let panic = crate::engine::unwind::catch(|| {
            let mut extract = ByKey(|key: &u64| {
                if *key == 1 {
                    assert!(!saw_one, "key failed");
                    saw_one = true;
                }
                *key
            });
            let _ = insertion_loop(&mut records, usize::MAX, &mut extract, by_key);
        })
        .unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"key failed"));
        assert_eq!(records, after_inner_shift);
    }

    #[test]
    fn confirmation_checks_group_boundaries_and_preserves_key_order() {
        for len in 0..=17 {
            for inverted in 0..=len {
                let records: Vec<_> = (0..len)
                    .map(|id| {
                        (
                            if id == inverted {
                                0u64
                            } else {
                                id as u64 / 2 + 1
                            },
                            id,
                        )
                    })
                    .collect();
                for previous in [0, 10] {
                    let expected = records.first().is_none_or(|record| previous <= record.0)
                        && records.windows(2).all(|pair| pair[0].0 <= pair[1].0);
                    let mut visited = Vec::new();
                    let actual = confirm_ascending(
                        &records,
                        &mut ByKey(|record: &(u64, usize)| {
                            visited.push(record.1);
                            record.0
                        }),
                        previous,
                    );
                    assert_eq!(actual, expected);
                    assert!(visited.iter().enumerate().all(|(index, &id)| index == id));
                }
            }
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "safe chunk-offset arithmetic adds no distinct ownership boundary"
    )]
    fn by_key_finds_earliest_inversion_across_chunk_and_tail_boundaries() {
        for len in [0, 1, 2, 3, 4, 15, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40] {
            let asc: Vec<(u64, usize)> = (0..len).map(|i| (i as u64 / 2, i)).collect();
            assert_eq!(by_key(&asc, &mut ByKey(|r: &(u64, usize)| r.0)), None);
            for first in 0..len.saturating_sub(1) {
                for second in first..len.saturating_sub(1) {
                    let mut recs: Vec<u64> = (0..len as u64).map(|i| i * 4 + 10).collect();
                    recs[first + 1] = recs[first] - 1;
                    recs[second + 1] = recs[second].saturating_sub(2);
                    let expected = recs.windows(2).position(|w| w[0] > w[1]);
                    assert_eq!(
                        by_key(&recs, &mut ByKey(|k: &u64| *k)),
                        expected,
                        "len={len} first={first} second={second} recs={recs:?}"
                    );
                    let wide: Vec<[u64; 5]> = recs.iter().map(|&k| [k, 0, 0, 0, 0]).collect();
                    assert_eq!(by_key(&wide, &mut ByKey(|r: &[u64; 5]| r[0])), expected);
                }
            }
        }
    }

    #[test]
    fn merge_sorted_tail_preserves_stability_and_recovers_mid_merge_panic() {
        use crate::engine::unwind::{Drops, Tracked};

        // Cover both `right_len` exhausting first and `left_len` exhausting first
        // (flushing remaining smallest tail elements via `MergeTail::drop`), with ties.
        for keys in [
            &[2u64, 4, 4, 6, 8, 3, 4, 5, 9][..],
            &[4u64, 6, 6, 8, 10, 0, 1, 6, 7][..],
        ] {
            let left_len = 5;
            let (drops, mut recs) = Drops::records(keys.len(), |i| keys[i]);
            merge_sorted_tail(&mut recs, left_len, &mut ByKey(|r: &Tracked<u64>| r.value));
            drops.assert_live(&recs);
            let mut expected: Vec<(u64, usize)> = keys
                .iter()
                .copied()
                .enumerate()
                .map(|(i, k)| (k, i))
                .collect();
            expected.sort_by_key(|x| x.0);
            assert_eq!(
                recs.iter().map(|r| (r.value, r.id)).collect::<Vec<_>>(),
                expected
            );
            drops.assert_dropped(recs);
        }

        // Mid-merge panic after moving both at least one left record (`8`) and at
        // least one right record (`9`), leaving an interior vacated hole restored
        // by `MergeTail::drop` without calling the extractor during unwind.
        let init = [2u64, 4, 6, 8, 1, 3, 5, 9];
        let (drops, mut recs) = Drops::records(init.len(), |i| init[i]);
        let mut calls = 0usize;
        let mut called_while_panicking = false;
        let res = crate::engine::unwind::catch(|| {
            merge_sorted_tail(
                &mut recs,
                4,
                &mut ByKey(|r: &Tracked<u64>| {
                    if std::thread::panicking() {
                        called_while_panicking = true;
                    }
                    calls += 1;
                    // Step 1 compares (8, 9) -> takes right (9); step 2 compares (8, 5) ->
                    // takes left (8); step 3 panics on the 5th evaluation with interior hole.
                    assert!(calls < 5, "mid-merge key panic");
                    r.value
                }),
            );
        });
        assert_eq!(
            res.unwrap_err().downcast_ref::<&str>(),
            Some(&"mid-merge key panic")
        );
        assert!(!called_while_panicking);
        drops.assert_live(&recs);
        drops.assert_dropped(recs);
    }
}
