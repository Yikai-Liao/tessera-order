// SPDX-License-Identifier: BSD-2-Clause

//! Parallel root partition, parallel argsort and completion of materialized buckets.

use super::{indices::Prefix, *};
use crate::engine::key::{Indexed, PrefixWords};
use rayon::prelude::*;

const MIN_PARALLEL_BYTES: usize = 1 << 20;
const MIN_TASK_BYTES: usize = 256 * 1024;

pub(crate) fn sort<T: Send, E: Extract<T> + Clone + Send + Sync>(records: &mut [T], mut ext: E) {
    if records.len() < 2 || size_of::<T>() == 0 {
        return;
    }
    if records.len().saturating_mul(size_of::<T>()) < MIN_PARALLEL_BYTES
        || rayon::current_num_threads() == 1
    {
        return super::sort::<T, E>(records, ext);
    }
    let tile_len = tile_capacity::<T>(TILE_BYTES);
    if let Some(v) = prepare_parallel::<true, _, _>(records, E::KEY_MASK, &mut ext, tile_len) {
        run_narrowed!(ext, v, tile_len, sort_root(records, ALL));
    }
}

pub(crate) fn argsort<T: Sync, E: Extract<T> + Clone + Send + Sync>(
    values: &[T],
    mut ext: E,
) -> Vec<usize> {
    let (tile_len, len) = (tile_capacity::<usize>(TILE_BYTES), values.len());
    assert!(len <= isize::MAX as usize / size_of::<usize>());
    if len < 4 * tile_len
        || len.saturating_mul(size_of::<T>().max(size_of::<usize>())) < MIN_PARALLEL_BYTES
        || rayon::current_num_threads() == 1
    {
        return super::argsort(values, ext);
    }
    let leaf = (MIN_TASK_BYTES / size_of::<T>().max(1)).max(2);
    let confirm_ro = |e: &mut E| {
        if len > leaf && confirm_order(&values[..leaf.min(64)], e) == Order::Unsorted {
            return Order::Unsorted;
        }
        finish_chunk_order(
            values
                .par_chunks(leaf)
                .map(|s| fold_order(s, e.clone()))
                .reduce_with(merge_order),
        )
    };
    let mut ord = sample_order_pairs(values, &mut ext).unwrap_or_else(|| confirm_ro(&mut ext));
    let mut varying = 0u128;
    if ord >= Order::Flat {
        let (head, mut rest) = values.split_at(64.min(len));
        varying = run_waves(
            head.len(),
            rest.len(),
            size_of::<T>(),
            E::KEY_MASK,
            fold_bits(head, E::KEY_MASK, ext.clone()),
            |w, step| {
                let (wave, next) = rest.split_at(w);
                rest = next;
                wave.par_chunks(step)
                    .map(|c| fold_bits(c, E::KEY_MASK, ext.clone()))
                    .reduce(|| (0, u128::MAX), |(u1, i1), (u2, i2)| (u1 | u2, i1 & i2))
            },
        )
        .0;
        if varying == 0 {
            ord = Order::Ascending;
        } else if ord == Order::Flat {
            ord = confirm_ro(&mut ext);
        }
    }
    if ord <= Order::DescendingTies {
        let mut out: Vec<usize> = (0..len).into_par_iter().collect();
        finish_ordered(&mut out, ord, &mut Indexed(values, ext));
        return out;
    }
    let p = Prefix::new(len, varying, true);
    let mask = (1usize << p.bits) - 1;
    let mut words: Vec<usize> = values
        .par_iter()
        .enumerate()
        .map_init(|| ext.clone(), |e, (i, r)| p.pack(e.key(r).to_u128(), i))
        .collect();
    Sorter(&mut Workspace::new(), &mut PrefixWords(p.bits), tile_len)
        .sort_root(&mut words, p.top, ALL);
    if p.rem == 0 {
        words.par_iter_mut().for_each(|w| *w &= mask);
        return words;
    }
    let chunk = len.div_ceil(rayon::current_num_threads()).max(1);
    let (mut bands, mut huge, mut rest) = (Vec::new(), Vec::new(), words.as_mut_slice());
    while rest.len() > chunk {
        let pref = rest[chunk - 1] >> p.bits;
        let end = chunk + rest[chunk..].partition_point(|w| *w >> p.bits == pref);
        let start = rest[..chunk].partition_point(|w| *w >> p.bits < pref);
        let (head, tail) = rest.split_at_mut(end);
        let (before, tie) = head.split_at_mut(if end - start >= chunk { start } else { end });
        bands.push(before);
        if !tie.is_empty() {
            huge.push(tie);
        }
        rest = tail;
    }
    bands.push(rest);
    let idx = Indexed(values, ext);
    bands.into_par_iter().for_each_init(
        || (Workspace::new(), idx.clone()),
        |(ws, e), band| Sorter(ws, e, tile_len).refine_ties(band, p.bits, p.rem),
    );
    let (mut ws, mut e) = (Workspace::new(), idx);
    for ties in huge {
        let (head, mut tail) = ties.split_at_mut(64.min(ties.len()));
        head.iter_mut().for_each(|w| *w &= mask);
        let (sub, done) = run_waves(
            head.len(),
            tail.len(),
            size_of::<usize>(),
            p.rem,
            fold_bits(head, p.rem, e.clone()),
            |w, step| {
                let (wave, next) = core::mem::take(&mut tail).split_at_mut(w);
                tail = next;
                wave.par_chunks_mut(step)
                    .map(|c| {
                        c.iter_mut().for_each(|x| *x &= mask);
                        fold_bits(c, p.rem, e.clone())
                    })
                    .reduce(|| (0, u128::MAX), |(u1, i1), (u2, i2)| (u1 | u2, i1 & i2))
            },
        );
        if done < ties.len() {
            ties[done..].par_iter_mut().for_each(|w| *w &= mask);
        }
        if sub != 0 {
            Sorter(&mut ws, &mut e, tile_len).sort_root(ties, sub, ALL);
        }
    }
    words
}

fn fold_bits<T, E: Extract<T>>(s: &[T], cand: u128, mut e: E) -> (u128, u128) {
    let (f, v) = (
        e.key(&s[0]).to_u128(),
        order::scan_varying_bits(s, cand, &mut e),
    );
    (f | v, f & !v)
}

fn run_waves(
    head: usize,
    mut rem: usize,
    rec_bytes: usize,
    cand: u128,
    (mut u, mut i): (u128, u128),
    mut step: impl FnMut(usize, usize) -> (u128, u128),
) -> (u128, usize) {
    let threads = rayon::current_num_threads().max(1);
    let (mut chunk, mut scanned) = ((MIN_TASK_BYTES / rec_bytes.max(1)).clamp(1, 8192), head);
    while (u ^ i) & cand != cand && rem > 0 {
        let w = chunk.saturating_mul(threads).min(rem);
        let (wu, wi) = step(w, w.div_ceil(threads).max(1));
        (u, i, rem) = (u | wu, i & wi, rem - w);
        (scanned, chunk) = (scanned + w, chunk.saturating_mul(4));
    }
    ((u ^ i) & cand, scanned)
}

fn fold_order<T, E: Extract<T>>(s: &[T], mut e: E) -> Option<(u8, E::Value, E::Value)> {
    let m = match confirm_order(s, &mut e) {
        Order::Ascending => 1 | (u8::from(s.len() == 1) << 2),
        Order::DescendingStrict => 6,
        Order::DescendingTies => 2,
        _ => return None,
    };
    let (f, l) = (e.key(&s[0]), e.key(&s[s.len() - 1]));
    Some((m | if f == l { 3 } else { 0 }, f, l))
}

fn merge_order<V: Ord>(l: Option<(u8, V, V)>, r: Option<(u8, V, V)>) -> Option<(u8, V, V)> {
    let ((m1, f1, l1), (m2, f2, l2)) = (l?, r?);
    let m = ((m1 & m2 & 1) * u8::from(l1 <= f2))
        | ((m1 & m2 & 2) * u8::from(l1 >= f2))
        | ((m1 & m2 & 4) * u8::from(l1 > f2));
    (m & 3 != 0).then_some((m, f1, l2))
}

fn finish_chunk_order<V>(r: Option<Option<(u8, V, V)>>) -> Order {
    match r.flatten().map_or(0, |(m, _, _)| m) {
        m if m & 1 != 0 => Order::Ascending,
        m if m & 4 != 0 => Order::DescendingStrict,
        m if m & 2 != 0 => Order::DescendingTies,
        _ => Order::Unsorted,
    }
}

fn scan_varying_waves<T: Send, E: Extract<T> + Clone + Sync>(
    records: &mut [T],
    cand: u128,
    ext: E,
) -> (u128, usize) {
    let (head, mut tail) = records.split_at_mut(64.min(records.len()));
    run_waves(
        head.len(),
        tail.len(),
        size_of::<T>(),
        cand,
        fold_bits(head, cand, ext.clone()),
        |w, step| {
            let (wave, next) = core::mem::take(&mut tail).split_at_mut(w);
            tail = next;
            wave.par_chunks_mut(step)
                .map(|c| fold_bits(c, cand, ext.clone()))
                .reduce(|| (0, u128::MAX), |(u1, i1), (u2, i2)| (u1 | u2, i1 & i2))
        },
    )
}

fn confirm_order_parallel<T: Send, E: Extract<T> + Clone + Send + Sync>(
    records: &mut [T],
    ext: &mut E,
) -> Order {
    let leaf = (MIN_TASK_BYTES / size_of::<T>().max(1)).max(2);
    if records.len() > leaf && confirm_order(&records[..leaf.min(64)], ext) == Order::Unsorted {
        return Order::Unsorted;
    }
    finish_chunk_order(
        records
            .par_chunks_mut(leaf)
            .map(|s| fold_order(s, ext.clone()))
            .reduce_with(merge_order),
    )
}

fn reverse_pair<T: Send>(a: &mut [T], b: &mut [T], leaf: usize) {
    if a.len() > leaf {
        let mid = a.len() / 2;
        let ((al, ah), (bl, bh)) = (a.split_at_mut(mid), b.split_at_mut(b.len() - mid));
        rayon::join(|| reverse_pair(al, bh, leaf), || reverse_pair(ah, bl, leaf));
    } else {
        a.reverse();
        b.reverse();
        a.swap_with_slice(b);
    }
}

fn prepare_parallel<const ROOT: bool, T: Send, E: Extract<T> + Clone + Send + Sync>(
    records: &mut [T],
    cand: u128,
    ext: &mut E,
    tile_len: usize,
) -> Option<u128> {
    let mut ord =
        sample_order_pairs(records, ext).unwrap_or_else(|| confirm_order_parallel(records, ext));
    if ROOT && ord == Order::Unsorted && insertion_probe(records, ext, tile_len) {
        return None;
    }
    if ord >= Order::Flat {
        let (varying, _) = scan_varying_waves(records, cand, ext.clone());
        if varying == 0 {
            return None;
        }
        if ord == Order::Flat {
            ord = confirm_order_parallel(records, ext);
        }
        if ord >= Order::Flat {
            return Some(varying);
        }
    }
    if ord == Order::DescendingStrict {
        let half = records.len() / 2;
        let (left, right) = records.split_at_mut(half);
        let skip = right.len() - half;
        reverse_pair(left, &mut right[skip..], tile_len);
    } else {
        finish_ordered(records, ord, ext);
    }
    None
}

impl<T: Send, E: Extract<T> + Clone + Send + Sync> Sorter<'_, T, E> {
    pub(super) fn sort_root(&mut self, records: &mut [T], varying: u128, req: usize) {
        if records.len() < 4 * self.2 {
            return self.sort_node(records, varying, req);
        }
        let (low, span) = (varying.trailing_zeros() as usize, bit_len(varying));
        if (req == ALL || span - low <= SPLIT_BITS)
            && key::try_count_window::<T, E>(records, low, span - low, true)
        {
            return;
        }
        let shards = rayon::current_num_threads()
            .min((records.len().saturating_mul(size_of::<T>()) / MIN_TASK_BYTES).max(1));
        let plan = plan_node(records, varying, self.2, shards, self.1);
        let Ok(split) = plan.into_split(varying) else {
            return self.execute_node(records, varying, plan, req);
        };
        self.partition_root(records, split, shards, req);
    }

    fn partition_root(
        &mut self,
        records: &mut [T],
        split: Split<E::Value>,
        shards: usize,
        req: usize,
    ) {
        let defer = if shards > 1 && split.candidate != 0 {
            (records.len() / shards)
                .max(MIN_PARALLEL_BYTES / size_of::<T>().max(1))
                .max(4 * self.2)
        } else {
            usize::MAX
        };
        let (pool, ext, tile_len) = (std::sync::Mutex::new(Vec::new()), &*self.1, self.2);
        let visit = |bucket: usize, range: Range<usize>, child: &mut [T]| {
            if split.candidate == 0 || split.finished == Some(bucket) || child.len() > defer {
                return;
            }
            let Some(sub_req) = project(req, range) else {
                return;
            };
            let mut key = ext.clone();
            let Some(v) = prepare_slice::<false, _, _>(child, split.candidate, &mut key, tile_len)
            else {
                return;
            };
            let mut ws = pool
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop()
                .unwrap_or_else(Workspace::new);
            let cap = tile::finishing_capacity::<T>(child.len(), v, tile_len);
            Sorter(&mut ws, &mut key, cap).sort_node(child, v, sub_req);
            pool.lock().unwrap_or_else(|e| e.into_inner()).push(ws);
        };
        let (e, blk) = (self.1.clone(), &mut self.0.block);
        macro_rules! run {
            ($c:expr) => {
                block::partition_parallel(records, split.radix, $c, blk, shards, &visit)
            };
        }
        let ends = match split.kind {
            SplitKind::Equal(r) => run!(KeyRank(e, r)),
            SplitKind::Digit(sh) => run!(KeyDigit(e, sh)),
            SplitKind::Packed(p) => run!(KeyRuns(e, p)),
        };
        drop(pool);
        let mut start = 0;
        for (b, &end) in ends.iter().enumerate() {
            let (s, e) = (start, end);
            start = end;
            if e - s > defer
                && split.finished != Some(b)
                && let Some(sub_req) = project(req, s..e)
                && let Some(v) = prepare_parallel::<false, _, _>(
                    &mut records[s..e],
                    split.candidate,
                    self.1,
                    self.2,
                )
            {
                self.sort_root(&mut records[s..e], v, sub_req);
            }
        }
    }
}

#[cfg(test)]
mod bucket_borrow_tests;
