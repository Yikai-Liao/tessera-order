// SPDX-License-Identifier: BSD-2-Clause

//! A stable permutation of isolated records and runs from one ordered source stream.

use super::{ALL, Extract, KEY_SAMPLE_LEN, TILE_BYTES, Unsigned, complete_split, sample_index};
use alloc::vec::Vec;
use core::{mem::MaybeUninit, ops::Range, ptr};

struct Span(usize, usize);

pub(super) struct SourceOrder(Vec<Span>);

#[inline(always)]
fn push_span(spans: &mut Vec<Span>, r: Range<usize>) {
    if r.start < r.end {
        let d = spans.last().map_or(0, |s| s.1);
        spans.push(Span(r.start, d + (r.end - r.start)));
    }
}

impl SourceOrder {
    fn limit<V>(len: usize, rec: usize) -> usize {
        let t = (TILE_BYTES / (size_of::<(V, usize)>() + 4 * size_of::<Span>() + 3 * rec)).max(1);
        t * len.div_ceil(t).isqrt().min(32)
    }

    pub(super) fn finish_cut<T, E: Extract<T>>(
        records: &mut [T],
        rank: usize,
        ext: &mut E,
    ) -> bool {
        let mask = E::Value::from_u128(E::KEY_MASK);
        let (pivot, len) = (ext.key(&records[rank]), records.len());
        let pv = pivot & mask;
        let hi = (pv != mask)
            .then(|| records[..rank].iter().position(|r| ext.key(r) > pivot))
            .flatten();
        let lo = (pv != E::Value::from_usize(0))
            .then(|| {
                records[rank + 1..]
                    .iter()
                    .rposition(|r| ext.key(r) < pivot)
                    .map(|i| rank + 1 + i)
            })
            .flatten();
        let limit = Self::limit::<E::Value>(len, size_of::<T>());
        let skipped = match (hi, lo) {
            (None, None) => return true,
            (None, Some(e)) if rank == 0 => {
                return place_extreme(&mut records[..=e], false, pivot, ext);
            }
            (Some(s), None) if rank == len - 1 => {
                return place_extreme(&mut records[s..], true, pivot, ext);
            }
            (Some(s), None) => prefix_holes(
                (s..len).map(|i| (i, ext.key(&records[i]) <= pivot)),
                rank + 1 - s,
                limit.min(len - rank - 1),
            ),
            (None, Some(e)) => prefix_holes(
                (0..=e).rev().map(|i| (i, ext.key(&records[i]) >= pivot)),
                e + 1 - rank,
                limit.min(rank),
            )
            .map(|h| h.into_iter().rev().collect()),
            _ => None,
        };
        let order = if let Some(src) = skipped {
            let (b, n) = if hi.is_some() {
                (0..rank + 1, 0)
            } else {
                (rank..len, src.len())
            };
            Self::around_band(len, &src, src.iter().copied(), n, b)
        } else {
            let end = if rank < len / 2 {
                0..rank + 1
            } else {
                rank..len
            };
            if end.len() > limit {
                return false;
            }
            Self::ordered_end(records, end, ext)
        };
        order.apply(records);
        true
    }

    pub(super) fn for_node<T, E: Extract<T>>(
        records: &[T],
        varying: u128,
        req: usize,
        ext: &mut E,
        record_bytes: usize,
    ) -> Option<Self> {
        let len = records.len();
        if len < KEY_SAMPLE_LEN || complete_split::<u8>(varying).is_some() {
            return None;
        }
        let limit = Self::limit::<E::Value>(len, record_bytes);
        let allow = limit.saturating_mul(KEY_SAMPLE_LEN).div_ceil(len);
        let (pivot, mut inv, mut exc) = (ext.key(&records[len / 2]), 0, 0);
        for j in 0..KEY_SAMPLE_LEN {
            let i = sample_index(len, j).min(len - 2);
            let k = ext.key(&records[i]);
            exc += usize::from(k != pivot);
            inv += usize::from(k > ext.key(&records[i + 1]));
            if inv > allow && exc > allow {
                return None;
            }
        }
        if exc <= allow {
            return Self::dominant(records, ext, pivot, req, limit);
        }
        if req != ALL {
            return None;
        }
        let (mut runs, mut removed, mut idx) = (Vec::<Range<usize>>::new(), Vec::new(), 0);
        while idx < len {
            if let Some(last) = runs.last_mut() {
                let src = last.end - 1;
                let (held, next) = (ext.key(&records[src]), ext.key(&records[idx]));
                if held > next {
                    if removed.len() + 2 > limit {
                        return None;
                    }
                    removed.extend([(held, src), (next, idx)]);
                    last.end -= 1;
                    if last.start == last.end {
                        runs.pop();
                    }
                    idx += 1;
                    continue;
                }
            }
            let start = idx;
            idx = crate::engine::order::first_inversion(&records[start..], ext)
                .map_or(len, |o| start + o + 1);
            if let Some(last) = runs.last_mut()
                && last.end == start
            {
                last.end = idx;
            } else {
                runs.push(start..idx);
            }
        }
        removed.sort_unstable();
        let (mut spans, mut ri) = (Vec::with_capacity(runs.len() + removed.len()), 0);
        for entry in removed {
            while let Some(run) = runs.get_mut(ri) {
                let (s, r0) = (&records[run.clone()], run.start);
                let mut lt = |r: &T| (ext.key(r), r0) < entry;
                let n = if s.is_empty() || !lt(&s[0]) {
                    0
                } else if lt(s.last().unwrap()) {
                    s.len()
                } else {
                    s.partition_point(lt)
                };
                push_span(&mut spans, run.start..run.start + n);
                run.start += n;
                if run.start < run.end {
                    break;
                }
                ri += 1;
            }
            push_span(&mut spans, entry.1..entry.1 + 1);
        }
        runs.into_iter()
            .skip(ri)
            .for_each(|r| push_span(&mut spans, r));
        Some(Self(spans))
    }

    fn dominant<T, E: Extract<T>>(
        records: &[T],
        ext: &mut E,
        pivot: E::Value,
        req: usize,
        limit: usize,
    ) -> Option<Self> {
        let c = 64.min(limit);
        let (mut pos, mut entries, mut lo) = (Vec::with_capacity(c), Vec::with_capacity(c), 0);
        for (b, chunk) in records.chunks(32).enumerate() {
            let (mut u, mut a) = (pivot, pivot);
            if E::PURE_KEY && {
                for r in chunk {
                    let k = ext.key(r);
                    u |= k;
                    a = a & k;
                }
                u == a
            } {
                continue;
            }
            for (i, r) in chunk.iter().enumerate() {
                let (k, src) = (ext.key(r), b * 32 + i);
                if k != pivot {
                    if entries.len() == limit {
                        return None;
                    }
                    lo += usize::from(k < pivot);
                    pos.push(src);
                    entries.push((k, src));
                }
            }
        }
        let eq = lo..records.len() - (entries.len() - lo);
        let band = if eq.contains(&req) {
            if lo != 0 && lo != entries.len() {
                entries.sort_by_key(|&(k, _)| k >= pivot);
            }
            req..req + 1
        } else {
            entries.sort_unstable();
            eq
        };
        let ord = entries.into_iter().map(|e| e.1);
        Some(Self::around_band(records.len(), &pos, ord, lo, band))
    }

    fn ordered_end<T, E: Extract<T>>(records: &[T], end: Range<usize>, ext: &mut E) -> Self {
        let (len, count, upper) = (records.len(), end.len(), end.start != 0);
        let orient = move |k: E::Value, s: usize| if upper { (!k, !s) } else { (k, s) };
        let mut kept: Vec<_> = records[end.clone()]
            .iter()
            .enumerate()
            .map(|(o, r)| orient(ext.key(r), end.start + o))
            .collect();
        kept.reserve(count);
        let mut ceiling = *kept.iter().max().unwrap();
        let rest = if upper { 0..end.start } else { count..len };
        for (o, r) in records[rest.clone()].iter().enumerate() {
            let entry = orient(ext.key(r), rest.start + o);
            if entry < ceiling {
                kept.push(entry);
                if kept.len() == 2 * count {
                    ceiling = *kept.select_nth_unstable(count - 1).1;
                    kept.truncate(count);
                }
            }
        }
        kept.sort_unstable();
        kept.truncate(count);
        if upper {
            kept.reverse();
        }
        let sel: Vec<_> = kept.into_iter().map(|(k, s)| orient(k, s).1).collect();
        let mut src = sel.clone();
        src.sort_unstable();
        let (n, b) = if upper {
            (0, 0..end.start)
        } else {
            (count, count..len)
        };
        Self::around_band(len, &src, sel.into_iter(), n, b)
    }

    fn around_band(
        len: usize,
        src: &[usize],
        ord: impl Iterator<Item = usize>,
        before: usize,
        band: Range<usize>,
    ) -> Self {
        let (mut spans, mut dest, mut gi, mut bg) =
            (Vec::with_capacity(2 * src.len() + 1), 0, 0, 0);
        for (i, exc) in ord.enumerate() {
            let slot = if i < before {
                src[i].min(band.start - (before - i))
            } else {
                src[i].max(band.end + (i - before))
            };
            while dest < slot {
                let end = src.get(gi).copied().unwrap_or(len);
                if bg < end {
                    let n = (slot - dest).min(end - bg);
                    push_span(&mut spans, bg..bg + n);
                    (bg, dest) = (bg + n, dest + n);
                }
                if bg == end {
                    (bg, gi) = (end + 1, gi + 1);
                }
            }
            push_span(&mut spans, exc..exc + 1);
            dest += 1;
        }
        while bg <= len {
            let end = src.get(gi).copied().unwrap_or(len);
            push_span(&mut spans, bg..end);
            (bg, gi) = (end + 1, gi + 1);
        }
        Self(spans)
    }

    fn spans(&self) -> impl DoubleEndedIterator<Item = (usize, usize, usize)> + '_ {
        self.0.iter().enumerate().map(|(i, s)| {
            let d = if i == 0 { 0 } else { self.0[i - 1].1 };
            (d, s.0, s.1 - d)
        })
    }

    pub(super) fn write_indices(&self, output: &mut Vec<usize>) {
        output.clear();
        output.reserve(self.0.last().map_or(0, |s| s.1));
        self.spans().for_each(|(_, s, n)| output.extend(s..s + n));
    }

    pub(super) fn apply<T>(&self, records: &mut [T]) {
        assert_eq!(records.len(), self.0.last().map_or(0, |s| s.1));
        let singles = || self.spans().filter(|&(d, s, n)| n == 1 && d != s);
        let mut saved = Vec::<MaybeUninit<T>>::with_capacity(singles().count());
        let (scratch, data) = (saved.as_mut_ptr().cast::<T>(), records.as_mut_ptr());
        // SAFETY: spans partition `0..records.len()` in source and destination; singletons are stashed before runs shift once.
        unsafe {
            for (slot, (_, s, _)) in singles().enumerate() {
                ptr::copy_nonoverlapping(data.add(s), scratch.add(slot), 1);
            }
            for (d, s, n) in self.spans() {
                if n > 1 && d < s {
                    ptr::copy(data.add(s), data.add(d), n);
                }
            }
            for (d, s, n) in self.spans().rev() {
                if n > 1 && d > s {
                    ptr::copy(data.add(s), data.add(d), n);
                }
            }
            for (slot, (d, _, _)) in singles().enumerate() {
                ptr::copy_nonoverlapping(scratch.add(slot), data.add(d), 1);
            }
        }
    }
}

fn prefix_holes(
    it: impl Iterator<Item = (usize, bool)>,
    mut need: usize,
    cap: usize,
) -> Option<Vec<usize>> {
    let mut holes = Vec::new();
    for (src, ok) in it {
        if ok {
            need -= 1;
            if need == 0 {
                return Some(holes);
            }
        } else if holes.len() == cap {
            return None;
        } else {
            holes.push(src);
        }
    }
    None
}

fn place_extreme<T, E: Extract<T>>(s: &mut [T], last: bool, anchor: E::Value, ext: &mut E) -> bool {
    let mut peer = false;
    let mut key = |i: usize| {
        let k = ext.key(&s[i]);
        peer |= k == anchor;
        k
    };
    let w = if last {
        (0..s.len() - 1).max_by_key(|&i| key(i))
    } else {
        (1..s.len()).min_by_key(|&i| key(i))
    }
    .unwrap();
    match (peer, last) {
        (false, true) => s.swap(s.len() - 1, w),
        (false, false) => s.swap(0, w),
        (true, true) => s[w..].rotate_left(1),
        (true, false) => s[..=w].rotate_right(1),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::key::{ByKey, Direct};
    use alloc::boxed::Box;

    #[test]
    fn bounded_ends_preserve_all_equal_key_positions() {
        let keys = [6u8, 1, 4, 4, 2, 0, 5, 1, 6, 0, 3, 0, 1, 5, 4, 2, 3];
        let wide: Vec<_> = keys.iter().map(|&k| (k, [0u8; 32])).collect();
        let len = keys.len();
        let mut ranked: Vec<_> = (0..len).collect();
        ranked.sort_by_key(|&i| keys[i]);
        for count in 1..=len / 2 {
            for end in [0..count, len - count..len] {
                for order in [
                    SourceOrder::ordered_end(&keys, end.clone(), &mut Direct),
                    SourceOrder::ordered_end(
                        &wide,
                        end.clone(),
                        &mut ByKey(|r: &(u8, [u8; 32])| r.0),
                    ),
                ] {
                    let mut perm: Vec<_> = (0..len).collect();
                    order.apply(&mut perm);
                    assert_eq!(perm[end.clone()], ranked[end.clone()]);
                    perm[..end.start].sort_by_key(|&i| keys[i]);
                    perm[end.end..].sort_by_key(|&i| keys[i]);
                    assert_eq!(perm, ranked);
                }
            }
        }
    }

    #[test]
    fn endpoint_cuts_preserve_the_winner_and_displaced_peers() {
        for peer in [5u8, 6] {
            let keys = [5, peer, 9, 1, 9, 1, peer, 5];
            for rank in [0, keys.len() - 1] {
                let mut ids: Vec<_> = (0..keys.len()).collect();
                let mut expected = ids.clone();
                expected.sort_by_key(|&id| keys[id]);
                assert!(SourceOrder::finish_cut(
                    &mut ids,
                    rank,
                    &mut ByKey(|id: &usize| keys[*id])
                ));
                assert_eq!(ids[rank], expected[rank]);
                ids[..rank].sort_by_key(|&id| keys[id]);
                ids[rank + 1..].sort_by_key(|&id| keys[id]);
                assert_eq!(ids, expected);
            }
        }
    }

    #[test]
    fn one_sided_cut_places_the_stable_occurrence() {
        let input = [1u8, 6, 3, 7, 3, 4, 3, 6, 3, 9, 3];
        for reverse in [false, true] {
            let keys = if reverse {
                core::array::from_fn(|i| 10 - input[input.len() - 1 - i])
            } else {
                input
            };
            let rank = if reverse { keys.len() - 1 - 4 } else { 4 };
            let mut expected: Vec<_> = (0..keys.len()).collect();
            expected.sort_by_key(|&i| keys[i]);
            let mut ids: Vec<_> = (0..keys.len()).collect();
            let mut records: Vec<_> = ids.iter_mut().collect();
            let mut extract = ByKey(|r: &&mut usize| keys[**r]);
            assert!(SourceOrder::finish_cut(&mut records, rank, &mut extract));
            assert_eq!(*records[rank], expected[rank]);
            records[..rank].sort_by_key(|r| keys[**r]);
            records[rank + 1..].sort_by_key(|r| keys[**r]);
            assert!(records.iter().map(|r| **r).eq(expected));
        }

        let len = 32usize;
        let rank = len - 5;
        let low_rank = 4usize;
        let tuple_max: [(u16, u8); 32] = core::array::from_fn(|i| {
            if i >= rank {
                (u16::MAX, u8::MAX)
            } else {
                (7, 3)
            }
        });
        let mut ids: Vec<_> = (0..len).collect();
        assert!(SourceOrder::finish_cut(
            &mut ids,
            rank,
            &mut ByKey(|&id: &usize| tuple_max[id]),
        ));
        assert_eq!(ids, (0..len).collect::<Vec<_>>());

        let rev_false: [core::cmp::Reverse<bool>; 32] =
            core::array::from_fn(|i| core::cmp::Reverse(i < rank));
        let mut ids: Vec<_> = (0..len).collect();
        assert!(SourceOrder::finish_cut(
            &mut ids,
            rank,
            &mut ByKey(|&id: &usize| rev_false[id]),
        ));
        assert_eq!(ids, (0..len).collect::<Vec<_>>());

        let rev_bool_cut: [core::cmp::Reverse<bool>; 32] =
            core::array::from_fn(|i| core::cmp::Reverse(i != 2));
        let mut ids: Vec<_> = (0..len).collect();
        let mut expected = ids.clone();
        expected.sort_by_key(|&i| rev_bool_cut[i]);
        assert!(SourceOrder::finish_cut(
            &mut ids,
            low_rank,
            &mut ByKey(|&id: &usize| rev_bool_cut[id]),
        ));
        assert_eq!(ids[low_rank], expected[low_rank]);
        ids[..low_rank].sort_by_key(|&i| rev_bool_cut[i]);
        ids[low_rank + 1..].sort_by_key(|&i| rev_bool_cut[i]);
        assert_eq!(ids, expected);

        let rev_nul: [core::cmp::Reverse<char>; 32] =
            core::array::from_fn(|i| core::cmp::Reverse(if i >= rank { '\0' } else { 'a' }));
        let mut ids: Vec<_> = (0..len).collect();
        assert!(SourceOrder::finish_cut(
            &mut ids,
            rank,
            &mut ByKey(|&id: &usize| rev_nul[id]),
        ));
        assert_eq!(ids, (0..len).collect::<Vec<_>>());

        for suffix_mixed in [
            core::array::from_fn::<_, 32, _>(|i| match i {
                25..=27 | 29 | 31 => (u16::MAX, u8::MAX),
                _ => (7u16, 3u8),
            }),
            core::array::from_fn::<_, 32, _>(|i| match i {
                5 => (u16::MAX, u8::MAX),
                27 | 29 | 31 => (u16::MAX, u8::MAX - 1),
                _ => (7u16, 3u8),
            }),
            core::array::from_fn::<_, 32, _>(|i| match i {
                5 => (u16::MAX, u8::MAX),
                27..=31 => (u16::MAX, u8::MAX - 1),
                _ => (7u16, 3u8),
            }),
        ] {
            let mut ids: Vec<_> = (0..len).collect();
            let mut expected = ids.clone();
            expected.sort_by_key(|&i| suffix_mixed[i]);
            assert!(SourceOrder::finish_cut(
                &mut ids,
                rank,
                &mut ByKey(|&i: &usize| suffix_mixed[i]),
            ));
            assert_eq!(ids[rank], expected[rank]);
            ids[..rank].sort_by_key(|&i| suffix_mixed[i]);
            ids[rank + 1..].sort_by_key(|&i| suffix_mixed[i]);
            assert_eq!(ids, expected);
        }
    }

    #[test]
    fn stable_projection_of_sparse_exceptions_and_ordered_runs() {
        let len = 193;
        let ordered: Vec<_> = (0..len).map(|i| i as u64 / 3).collect();
        let mut swapped = ordered.clone();
        swapped[..len / 2].rotate_right(1);
        swapped[len / 2..].rotate_left(1);
        let dominant: Vec<_> = (0..len)
            .map(|i| {
                if i % 11 == 0 {
                    (i / 11) as u64 % 2
                } else if i % 7 == 0 {
                    3 + (i / 7) as u64 % 2
                } else {
                    2
                }
            })
            .collect();
        for (keys, mostly_equal) in [(ordered, false), (swapped, false), (dominant, true)] {
            let mut expected: Vec<_> = (0..len).collect();
            expected.sort_by_key(|&i| keys[i]);
            for required in [ALL, 0, 5, 18, 93, 167, 180, len - 1] {
                let mut records: Vec<_> = (0..len).map(|i| (Box::new(i), [0u8; 1024])).collect();
                let mut extract = ByKey(|r: &(Box<usize>, [u8; 1024])| keys[*r.0]);
                let Some(order) = SourceOrder::for_node(
                    &records,
                    u64::MAX.into(),
                    required,
                    &mut extract,
                    size_of::<(Box<usize>, [u8; 1024])>(),
                ) else {
                    assert!(!mostly_equal && required != ALL);
                    continue;
                };
                order.apply(&mut records);
                if required != ALL {
                    assert_eq!(*records[required].0, expected[required]);
                    records[..required].sort_by_key(|r| keys[*r.0]);
                    records[required + 1..].sort_by_key(|r| keys[*r.0]);
                }
                assert_eq!(records.iter().map(|r| *r.0).collect::<Vec<_>>(), expected);
            }
        }
    }
}
