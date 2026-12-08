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
    let mut prev = extractor.key(records.first()?);
    records.windows(2).position(|p| {
        let cur = extractor.key(&p[1]);
        let inv = prev > cur;
        prev = cur;
        inv
    })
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
}
