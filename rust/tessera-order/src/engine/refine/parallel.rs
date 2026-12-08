// SPDX-License-Identifier: BSD-2-Clause

//! Parallel root partition, parallel argsort and completion of materialized buckets.

use super::*;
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
        Sorter(&mut Workspace::new(), &mut ext, tile_len).sort_root(records, v, ALL);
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
        confirm_chunks(values.par_chunks(leaf), e.clone())
    };
    let mut ord = sample_order_pairs(values, &mut ext).unwrap_or_else(|| confirm_ro(&mut ext));
    let mut varying = 0u128;
    if ord != Order::Ascending {
        let (head, mut rest) = values.split_at(64.min(len));
        varying = run_waves(
            head.len(),
            rest.len(),
            size_of::<T>(),
            E::KEY_MASK,
            fold_bits(head, ext.clone()),
            |w, step| {
                let (wave, next) = rest.split_at(w);
                rest = next;
                wave.par_chunks(step)
                    .map(|c| fold_bits(c, ext.clone()))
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
    if ord == Order::Ascending {
        return (0..len).into_par_iter().collect();
    }
    let p = Prefix::new(len, varying);
    let mut words: Vec<usize> = values
        .par_iter()
        .enumerate()
        .map_init(|| ext.clone(), |e, (i, r)| p.pack(e.key(r).to_u128(), i))
        .collect();
    Sorter(&mut Workspace::new(), &mut PrefixWords(p.bits), tile_len)
        .sort_root(&mut words, p.top, ALL);
    if p.rem == 0 {
        words.par_iter_mut().for_each(|w| *w &= p.mask);
        return words;
    }
    let idx = Indexed(values, ext);
    words
        .par_chunk_by_mut(|a, b| *a >> p.bits == *b >> p.bits)
        .for_each_init(
            || (Workspace::new(), idx.clone()),
            |(ws, e), ties| {
                ties.iter_mut().for_each(|w| *w &= p.mask);
                if ties.len() >= 4 * tile_len {
                    if let Some(sub) = prepare_slice::<false, _, _>(ties, p.rem, e, tile_len) {
                        Sorter(ws, e, tile_len).sort_root(ties, sub, ALL);
                    }
                } else {
                    Sorter(ws, e, tile_len).sort_child(ties, p.rem, ALL);
                }
            },
        );
    words
}

fn fold_bits<T, E: Extract<T>>(s: &[T], mut e: E) -> (u128, u128) {
    let f = e.key(&s[0]).to_u128();
    s[1..].iter().fold((f, f), |(u, i), r| {
        let k = e.key(r).to_u128();
        (u | k, i & k)
    })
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

fn confirm_chunks<T, S: AsRef<[T]> + Send, E: Extract<T> + Clone + Send + Sync>(
    chunks: impl IndexedParallelIterator<Item = S>,
    ext: E,
) -> Order {
    let ok = chunks
        .map(|c| {
            let (s, mut e) = (c.as_ref(), ext.clone());
            (confirm_order(s, &mut e) == Order::Ascending)
                .then(|| (e.key(&s[0]), e.key(&s[s.len() - 1])))
        })
        .reduce_with(|l, r| {
            let ((f1, l1), (f2, l2)) = (l?, r?);
            (l1 <= f2).then_some((f1, l2))
        });
    if matches!(ok, Some(Some(_))) {
        Order::Ascending
    } else {
        Order::Unsorted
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
        fold_bits(head, ext.clone()),
        |w, step| {
            let (wave, next) = core::mem::take(&mut tail).split_at_mut(w);
            tail = next;
            wave.par_chunks_mut(step)
                .map(|c| fold_bits(c, ext.clone()))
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
    confirm_chunks(records.par_chunks_mut(leaf), ext.clone())
}

fn prepare_parallel<const ROOT: bool, T: Send, E: Extract<T> + Clone + Send + Sync>(
    records: &mut [T],
    cand: u128,
    ext: &mut E,
    tile_len: usize,
) -> Option<u128> {
    let ord =
        sample_order_pairs(records, ext).unwrap_or_else(|| confirm_order_parallel(records, ext));
    if ord == Order::Ascending
        || (ROOT && ord == Order::Unsorted && insertion_probe(records, ext, tile_len))
    {
        return None;
    }
    let (varying, _) = scan_varying_waves(records, cand, ext.clone());
    (varying != 0
        && (ord != Order::Flat || confirm_order_parallel(records, ext) != Order::Ascending))
        .then_some(varying)
}

impl<T: Send, E: Extract<T> + Clone + Send + Sync> Sorter<'_, T, E> {
    pub(super) fn sort_root(&mut self, records: &mut [T], varying: u128, req: usize) {
        if records.len() < 4 * self.2 {
            return self.sort_node(records, varying, req);
        }
        let low = varying.trailing_zeros() as usize;
        if req == ALL && key::try_count_window::<T, E>(records, low, bit_len(varying) - low, true) {
            return;
        }
        let shards = rayon::current_num_threads()
            .min((records.len().saturating_mul(size_of::<T>()) / MIN_TASK_BYTES).max(1));
        let plan = plan_node(records, varying, self.2, shards, self.1);
        let Ok(split) = plan.into_split(varying) else {
            return self.execute_node(records, varying, plan, req);
        };
        if let SplitKind::Digit(d, _) = split.kind
            && split.candidate == 0
            && key::try_count_window::<T, E>(records, d.shift, d.width, true)
        {
            return;
        }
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
        let cls = ClassifySplit(self.1.clone(), split.kind);
        let ends =
            block::partition_parallel(records, split.radix, cls, &mut self.0.block, shards, &visit);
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
