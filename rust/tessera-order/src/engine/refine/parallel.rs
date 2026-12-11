// SPDX-License-Identifier: BSD-2-Clause

//! Parallel root partition, parallel argsort and completion of materialized buckets.

use super::{indices::Prefix, *};
use crate::engine::key::{Indexed, PrefixWords};
use rayon::prelude::*;

const MIN_PARALLEL_BYTES: usize = 1 << 20;
const MIN_TASK_BYTES: usize = 256 * 1024;

pub(crate) struct ParTie<'a, F>(pub(crate) &'a F);

impl<F> Clone for ParTie<'_, F> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<F> Copy for ParTie<'_, F> {}

impl<T, F: Fn(&mut [T]) + Sync> TieSink<T> for ParTie<'_, F> {
    const ACTIVE: bool = true;
    #[inline]
    fn finish_band(&mut self, band: &mut [T]) {
        (self.0)(band);
    }
}

pub(crate) fn sort<T: Send, E: Extract<T> + Clone + Send + Sync>(records: &mut [T], ext: E) {
    sort_with_ties(records, ext, ());
}

pub(crate) fn sort_with_ties<T, E, S>(records: &mut [T], mut ext: E, mut ties: S)
where
    T: Send,
    E: Extract<T> + Clone + Send + Sync,
    S: TieSink<T> + Clone + Send + Sync,
{
    if records.len() < 2 {
        return;
    }
    if size_of::<T>() == 0
        || records.len().saturating_mul(size_of::<T>()) < MIN_PARALLEL_BYTES
        || rayon::current_num_threads() == 1
    {
        if const { !S::ACTIVE } {
            return super::sort(records, ext);
        }
        return super::sort_with_ties::<T, E, S>(records, ext, ties);
    }
    let tile_len = tile_capacity::<T>(TILE_BYTES);
    if let Some(v) =
        prepare_parallel::<true, _, _, _>(records, E::KEY_MASK, &mut ext, tile_len, &mut ties)
    {
        run_narrowed!(ext, &mut ties, v, tile_len, sort_root(records, ALL));
    }
}

macro_rules! par_waves {
    ($head:expr, $rest:ident, $ty:ty, $cand:expr, $ext:expr, $split:ident, $chunks:ident $(, $pre:expr)?) => {
        run_waves($head.len(), $rest.len(), size_of::<$ty>(), $cand, fold_bits($head, $cand, $ext.clone()), |w, step| {
            let (wave, next) = core::mem::take(&mut $rest).$split(w);
            $rest = next;
            wave.$chunks(step)
                .map(|c| { $($pre(c);)? fold_bits(c, $cand, $ext.clone()) })
                .reduce(|| (0, u128::MAX), |(u1, i1), (u2, i2)| (u1 | u2, i1 & i2))
        })
    };
}

pub(crate) fn argsort<T: Sync, E: Extract<T> + Clone + Send + Sync>(
    values: &[T],
    ext: E,
) -> Vec<usize> {
    argsort_with_ties(values, ext, ())
}

pub(crate) fn argsort_with_ties<T, E, S>(values: &[T], mut ext: E, mut ties: S) -> Vec<usize>
where
    T: Sync,
    E: Extract<T> + Clone + Send + Sync,
    S: TieSink<usize> + Clone + Send + Sync,
{
    let (tile_len, len) = (tile_capacity::<usize>(TILE_BYTES), values.len());
    assert!(len <= isize::MAX as usize / size_of::<usize>());
    if len < 4 * tile_len
        || len.saturating_mul(size_of::<T>().max(size_of::<usize>())) < MIN_PARALLEL_BYTES
        || rayon::current_num_threads() == 1
    {
        return super::argsort_with_ties(values, ext, ties);
    }
    let leaf = (MIN_TASK_BYTES / size_of::<T>().max(1)).max(2);
    let confirm_ro = |e: &mut E| {
        if len > leaf && confirm_order(&values[..leaf.min(64)], e) == Order::Unsorted {
            Order::Unsorted
        } else {
            reduce_order(values.par_chunks(leaf), e)
        }
    };
    let mut ord = sample_order_pairs(values, &mut ext).unwrap_or_else(|| confirm_ro(&mut ext));
    let mut varying = 0u128;
    if ord >= Order::Flat {
        let (head, mut rest) = values.split_at(64.min(len));
        varying = par_waves!(head, rest, T, E::KEY_MASK, ext, split_at, par_chunks).0;
        if varying == 0 {
            ord = Order::Equal;
        } else if ord == Order::Flat {
            ord = confirm_ro(&mut ext);
        }
    }
    if ord <= Order::DescendingTies {
        let mut out: Vec<usize> = (0..len).into_par_iter().collect();
        if ord == Order::Ascending {
            finish_ascending_parallel(&mut out, &Indexed(values, ext), &mut ties);
        } else {
            finish_ordered(&mut out, ord, &mut Indexed(values, ext), &mut ties);
        }
        return out;
    }
    let p = Prefix::new(len, varying, true);
    let mask = (1usize << p.bits) - 1;
    let mut words: Vec<usize> = values
        .par_iter()
        .enumerate()
        .map_init(|| ext.clone(), |e, (i, r)| p.pack(e.key(r).to_u128(), i))
        .collect();
    Sorter(
        &mut Workspace::new(),
        &mut PrefixWords(p.bits),
        tile_len,
        &mut (),
    )
    .sort_root(&mut words, p.top, ALL);
    if const { !S::ACTIVE } && p.rem == 0 {
        words.par_iter_mut().for_each(|w| *w &= mask);
        return words;
    }
    let chunk = len.div_ceil(rayon::current_num_threads()).max(1);
    let (bands, huge) = split_runs(words.as_mut_slice(), chunk, |w| *w >> p.bits);
    let idx = Indexed(values, ext);
    bands.into_par_iter().for_each_init(
        || (Workspace::new(), idx.clone(), ties.clone()),
        |(ws, e, t), band| Sorter(ws, e, tile_len, t).refine_ties(band, p.bits, p.rem),
    );
    if p.rem == 0 {
        huge.into_par_iter().for_each_init(
            || ties.clone(),
            |t, ties_band| {
                ties_band.par_iter_mut().for_each(|w| *w &= mask);
                t.finish_equal(ties_band);
            },
        );
        return words;
    }
    let (mut ws, mut e) = (Workspace::new(), idx);
    for ties_band in huge {
        let (head, mut tail) = ties_band.split_at_mut(64.min(ties_band.len()));
        head.iter_mut().for_each(|w| *w &= mask);
        let clear = |c: &mut [usize]| c.iter_mut().for_each(|x| *x &= mask);
        let (sub, done) = par_waves!(
            head,
            tail,
            usize,
            p.rem,
            e,
            split_at_mut,
            par_chunks_mut,
            clear
        );
        if done < ties_band.len() {
            ties_band[done..].par_iter_mut().for_each(|w| *w &= mask);
        }
        if sub != 0 {
            Sorter(&mut ws, &mut e, tile_len, &mut ties).sort_root(ties_band, sub, ALL);
        } else {
            ties.finish_equal(ties_band);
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

fn reduce_order<T, E, I>(chunks: I, ext: &E) -> Order
where
    E: Extract<T> + Clone + Send + Sync,
    I: ParallelIterator,
    I::Item: AsRef<[T]>,
{
    match chunks
        .map(|s| fold_order(s.as_ref(), ext.clone()))
        .reduce_with(merge_order)
    {
        Some(Some((m, _, _))) if m & 1 != 0 => Order::Ascending,
        Some(Some((m, _, _))) if m & 4 != 0 => Order::DescendingStrict,
        Some(Some(_)) => Order::DescendingTies,
        _ => Order::Unsorted,
    }
}

fn scan_varying_waves<T: Send, E: Extract<T> + Clone + Sync>(
    records: &mut [T],
    cand: u128,
    ext: E,
) -> (u128, usize) {
    let (head, mut tail) = records.split_at_mut(64.min(records.len()));
    par_waves!(head, tail, T, cand, ext, split_at_mut, par_chunks_mut)
}

fn confirm_order_parallel<T: Send, E: Extract<T> + Clone + Send + Sync>(
    records: &mut [T],
    ext: &mut E,
) -> Order {
    let leaf = (MIN_TASK_BYTES / size_of::<T>().max(1)).max(2);
    if records.len() > leaf && confirm_order(&records[..leaf.min(64)], ext) == Order::Unsorted {
        Order::Unsorted
    } else {
        reduce_order(records.par_chunks_mut(leaf), ext)
    }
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

fn split_runs<T, K: Ord>(
    mut rest: &mut [T],
    chunk: usize,
    mut key: impl FnMut(&T) -> K,
) -> (Vec<&mut [T]>, Vec<&mut [T]>) {
    let (mut bands, mut huge) = (Vec::new(), Vec::new());
    while rest.len() > chunk {
        let pref = key(&rest[chunk - 1]);
        let end = chunk + rest[chunk..].partition_point(|x| key(x) == pref);
        let start = rest[..chunk].partition_point(|x| key(x) < pref);
        let (head, tail) = rest.split_at_mut(end);
        let (before, tie) = head.split_at_mut(if end - start >= chunk { start } else { end });
        if !before.is_empty() {
            bands.push(before);
        }
        if !tie.is_empty() {
            huge.push(tie);
        }
        rest = tail;
    }
    if !rest.is_empty() {
        bands.push(rest);
    }
    (bands, huge)
}

fn finish_ascending_join<T, E, S>(records: &mut [T], chunk: usize, budget: usize, ext: &E, ties: &S)
where
    T: Send,
    E: Extract<T> + Clone + Sync,
    S: TieSink<T> + Clone + Send + Sync,
{
    if records.len() <= chunk || budget == 0 {
        return finish_sorted_ties(records, &mut ext.clone(), &mut ties.clone());
    }
    let mut probe = ext.clone();
    let mid = records.len() / 2;
    let pref = probe.key(&records[mid]);
    let end = mid + 1 + records[mid + 1..].partition_point(|x| probe.key(x) == pref);
    if end < records.len() {
        let (left, right) = records.split_at_mut(end);
        rayon::join(
            || finish_ascending_join(left, chunk, budget - 1, ext, ties),
            || finish_ascending_join(right, chunk, budget - 1, ext, ties),
        );
        return;
    }
    let start = records[..mid].partition_point(|x| probe.key(x) < pref);
    if start == 0 {
        return ties.clone().finish_equal(records);
    }
    let (left, right) = records.split_at_mut(start);
    rayon::join(
        || finish_ascending_join(left, chunk, budget - 1, ext, ties),
        || ties.clone().finish_equal(right),
    );
}

#[inline(always)]
fn finish_ascending_parallel<T, E, S>(records: &mut [T], ext: &E, ties: &mut S)
where
    T: Send,
    E: Extract<T> + Clone + Sync,
    S: TieSink<T> + Clone + Send + Sync,
{
    if const { !S::ACTIVE } || records.len() < 2 {
        return;
    }
    let threads = rayon::current_num_threads().max(1);
    if threads == 1 || records.len() < 4 * tile_capacity::<T>(TILE_BYTES) {
        return finish_sorted_ties(records, &mut ext.clone(), ties);
    }
    let chunk = records.len().div_ceil(threads).max(2);
    let budget = 2 * (threads.next_power_of_two().ilog2() as usize) + 2;
    finish_ascending_join(records, chunk, budget, ext, ties);
}

fn prepare_parallel<const ROOT: bool, T, E, S>(
    records: &mut [T],
    cand: u128,
    ext: &mut E,
    tile_len: usize,
    ties: &mut S,
) -> Option<u128>
where
    T: Send,
    E: Extract<T> + Clone + Send + Sync,
    S: TieSink<T> + Clone + Send + Sync,
{
    let mut ord =
        sample_order_pairs(records, ext).unwrap_or_else(|| confirm_order_parallel(records, ext));
    if ROOT && ord == Order::Unsorted && insertion_probe(records, ext, tile_len) {
        finish_ascending_parallel(records, ext, ties);
        return None;
    }
    if ord >= Order::Flat {
        let (varying, _) = scan_varying_waves(records, cand, ext.clone());
        if varying == 0 {
            ties.finish_equal(records);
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
    } else if ord == Order::Ascending {
        finish_ascending_parallel(records, ext, ties);
    } else {
        finish_ordered(records, ord, ext, ties);
    }
    None
}

impl<T, E, S> Sorter<'_, T, E, S>
where
    T: Send,
    E: Extract<T> + Clone + Send + Sync,
    S: TieSink<T> + Clone + Send + Sync,
{
    pub(super) fn sort_root(&mut self, records: &mut [T], varying: u128, req: usize) {
        if records.len() < 4 * self.2 {
            return self.sort_node(records, varying, req);
        }
        if const { !S::ACTIVE }
            && (req == ALL || bit_len(varying) - varying.trailing_zeros() as usize <= SPLIT_BITS)
            && key::try_count_window::<T, E>(records, varying, true)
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
        let min_b = MIN_PARALLEL_BYTES / size_of::<T>().max(1);
        let defer = if shards > 1 && split.1 != 0 {
            (records.len() / shards).max(min_b).max(4 * self.2)
        } else {
            usize::MAX
        };
        let (pool, ext, tile_len, ties_ref) = (
            std::sync::Mutex::new(Vec::new()),
            &*self.1,
            self.2,
            self.3.clone(),
        );
        let lock = || pool.lock().unwrap_or_else(|e| e.into_inner());
        let visit = |bucket: usize, range: Range<usize>, child: &mut [T]| {
            if child.len() < 2 || child.len() > defer {
                return;
            }
            let Some(sub) = project(req, range) else {
                return;
            };
            let mut local_ties = ties_ref.clone();
            if split.1 == 0 || split.2 == Some(bucket) {
                return local_ties.finish_equal(child);
            }
            let mut key = ext.clone();
            let Some(v) = prepare_slice::<false, _, _, _>(
                child,
                split.1,
                &mut key,
                tile_len,
                &mut local_ties,
            ) else {
                return;
            };
            let mut ws = lock().pop().unwrap_or_else(Workspace::new);
            let cap = tile::finishing_capacity::<T>(child.len(), v, tile_len);
            Sorter(&mut ws, &mut key, cap, &mut local_ties).sort_node(child, v, sub);
            lock().push(ws);
        };
        let (e, blk) = (self.1.clone(), &mut self.0.block);
        macro_rules! run {
            ($c:expr) => {
                block::partition_parallel(records, split.0, $c, blk, shards, &visit)
            };
        }
        let ends = match split.3 {
            SplitKind::Equal(r) => run!(KeyRank(e, r)),
            SplitKind::Digit(sh) => run!(KeyDigit(e, sh)),
            SplitKind::Packed(p) => run!(KeyRuns(e, p)),
        };
        drop(pool);
        let mut start = 0;
        for (b, &end) in ends.iter().enumerate() {
            let band = core::mem::replace(&mut start, end)..end;
            if band.len() > defer
                && let Some(sub) = project(req, band.clone())
            {
                let sl = &mut records[band];
                if split.1 == 0 || split.2 == Some(b) {
                    self.3.finish_equal(sl);
                } else if let Some(v) =
                    prepare_parallel::<false, _, _, _>(sl, split.1, self.1, self.2, self.3)
                {
                    self.sort_root(sl, v, sub);
                }
            }
        }
    }
}

#[cfg(test)]
mod bucket_borrow_tests;
