// SPDX-License-Identifier: BSD-2-Clause

//! Parallel root partition and completion of materialized buckets.

use super::*;
use crate::engine::key::{Indexed, PrefixWords};
use crate::engine::workspace::WorkspacePool;
use rayon::prelude::*;

/// The archived experiment did not reliably win at 512 KiB; keep 1 MiB as a
/// starting cutoff until controlled measurements retune it.
const MIN_PARALLEL_BYTES: usize = 1 << 20;
/// Nearby sizes showed no reliable win in controlled 10M random A/B screens.
const MIN_TASK_BYTES: usize = 256 * 1024;

/// Sorts large inputs by handing complete root buckets to Rayon's current pool.
pub(crate) fn sort<T: Send, E: Extract<T> + Clone + Send + Sync>(
    records: &mut [T],
    mut extractor: E,
) {
    let record_bytes = core::mem::size_of::<T>();
    let bytes = records.len().saturating_mul(record_bytes);
    if records.len() < 2 || record_bytes == 0 {
        return;
    }
    if bytes < MIN_PARALLEL_BYTES || rayon::current_num_threads() == 1 {
        super::sort::<T, E>(records, extractor);
        return;
    }
    let tile_len = tile_capacity::<T>(TILE_BYTES);
    if let Some(varying) =
        prepare_parallel::<true, _, _>(records, E::KEY_MASK, &mut extractor, tile_len)
    {
        dispatch_root(records, extractor, varying, tile_len, ParallelRoot);
    }
}

struct ParallelRoot;

/// Packs key prefixes into spare index bits, sorts through the parallel root,
/// then unmasks indices and refines remaining prefix ties in parallel.
pub(crate) fn argsort<T: Sync, E: Extract<T> + Clone + Send + Sync>(
    values: &[T],
    mut extractor: E,
) -> Vec<usize> {
    let tile_len = tile_capacity::<usize>(TILE_BYTES);
    let len = values.len();
    assert!(len <= isize::MAX as usize / size_of::<usize>());
    let bytes = len.saturating_mul(size_of::<T>().max(size_of::<usize>()));
    if len < 4 * tile_len || bytes < MIN_PARALLEL_BYTES || rayon::current_num_threads() == 1 {
        return super::argsort(values, extractor);
    }
    let sampled = probe_order(values, &mut extractor);
    let varying = match resolve_varying(values, sampled, E::KEY_MASK, &mut extractor) {
        Ok(varying) => varying,
        Err(order) => {
            let mut out: Vec<usize> = (0..len).into_par_iter().collect();
            let mut indexed = Indexed { values, extractor };
            finish_ordered(&mut out, order, &mut indexed);
            return out;
        }
    };
    let indexed = Indexed {
        values,
        extractor: extractor.clone(),
    };
    let index_bits = bit_len((len - 1) as u128);
    // `len <= isize::MAX / size_of::<usize>()` leaves at least two spare bits.
    let spare_bits = usize::BITS as usize - index_bits;
    let index_mask = usize::MAX >> spare_bits;
    let high = bit_len(varying);
    let prefix_bits = (high - varying.trailing_zeros() as usize).min(spare_bits);
    let prefix_shift = high - prefix_bits;
    let prefix_mask = (1usize << prefix_bits) - 1;
    let remaining = varying & ((1u128 << prefix_shift) - 1);
    let mut words: Vec<usize> = values
        .par_iter()
        .enumerate()
        .map_init(
            || extractor.clone(),
            |ext, (i, r)| {
                (((ext.key(r).to_u128() >> prefix_shift) as usize & prefix_mask) << index_bits) | i
            },
        )
        .collect();
    Sorter {
        scratch: &mut Workspace::new(),
        extractor: &mut PrefixWords(index_bits),
        tile_len,
    }
    .sort_root(&mut words, varying >> prefix_shift, Requirement::All);
    if remaining == 0 {
        words.par_iter_mut().for_each(|word| *word &= index_mask);
        return words;
    }
    let chunk = len.div_ceil(rayon::current_num_threads()).max(1);
    let (mut bands, mut huge) = (Vec::new(), Vec::new());
    let mut rest = words.as_mut_slice();
    while rest.len() > chunk {
        let prefix = rest[chunk - 1] >> index_bits;
        let end = chunk + rest[chunk..].partition_point(|w| *w >> index_bits == prefix);
        let start = rest[..chunk].partition_point(|w| *w >> index_bits < prefix);
        let (head, tail) = rest.split_at_mut(end);
        let (before, tie) = head.split_at_mut(if end - start >= chunk { start } else { end });
        bands.push(before);
        if !tie.is_empty() {
            huge.push(tie);
        }
        rest = tail;
    }
    bands.push(rest);
    let pool = WorkspacePool::new();
    bands.into_par_iter().for_each(|band| {
        let mut scratch = pool.take();
        Sorter {
            scratch: &mut scratch,
            extractor: &mut indexed.clone(),
            tile_len,
        }
        .refine_ties(band, index_bits, remaining);
        pool.put(scratch);
    });
    let (mut scratch, mut extract) = (pool.take(), indexed);
    drop(pool);
    for ties in huge {
        let (sub, done) = scan_varying_waves(ties, remaining, extractor.clone(), |ext, slot| {
            *slot &= index_mask;
            ext.key(&values[*slot])
        });
        if done < ties.len() {
            ties[done..].par_iter_mut().for_each(|s| *s &= index_mask);
        }
        if sub != 0 {
            Sorter {
                scratch: &mut scratch,
                extractor: &mut extract,
                tile_len,
            }
            .sort_root(ties, sub, Requirement::All);
        }
    }
    words
}

/// Scans varying bits within `candidate` after a 64-record serial probe, using
/// 4x exponentially growing parallel waves over disjoint `&mut [R]` chunks
/// (requiring only `R: Send`). Returns `(varying, scanned_len)`. Extra reads
/// past a serial early exit at `k` stay within one wave (`<= max(P * initial_chunk, 4 * k)`).
fn scan_varying_waves<R: Send, V: Unsigned, S: Clone + Sync>(
    records: &mut [R],
    candidate: u128,
    mut state: S,
    step: impl Fn(&mut S, &mut R) -> V + Sync,
) -> (u128, usize) {
    if records.is_empty() {
        return (0, 0);
    }
    let scan = |slice: &mut [R], s: &mut S| {
        let (head, body) = slice.split_first_mut().unwrap();
        let k0 = step(s, head);
        let (mut cu, mut ci) = (k0, k0);
        for r in body {
            let k = step(s, r);
            cu |= k;
            ci = ci & k;
        }
        (cu.to_u128(), ci.to_u128())
    };
    let len = records.len();
    let (head, mut tail) = records.split_at_mut(64.min(len));
    let (mut u, mut i) = scan(head, &mut state);
    let threads = rayon::current_num_threads().max(1);
    let mut chunk = (MIN_TASK_BYTES / core::mem::size_of::<R>().max(1)).clamp(1, 8192);
    while (u ^ i) & candidate != candidate && !tail.is_empty() {
        let (wave, next) = tail.split_at_mut(chunk.saturating_mul(threads).min(tail.len()));
        let (wu, wi) = wave
            .par_chunks_mut(wave.len().div_ceil(threads).max(1))
            .map(|c| scan(c, &mut state.clone()))
            .reduce(|| (0, u128::MAX), |(u1, i1), (u2, i2)| (u1 | u2, i1 & i2));
        (u, i, tail) = (u | wu, i & wi, next);
        chunk = chunk.saturating_mul(4);
    }
    ((u ^ i) & candidate, len - tail.len())
}

/// Zero-allocation parallel reversal of mirrored halves in tile-sized leaves.
fn reverse_pair<T: Send>(a: &mut [T], b: &mut [T], leaf: usize) {
    if a.len() > leaf {
        let mid = a.len() / 2;
        let (al, ah) = a.split_at_mut(mid);
        let (bl, bh) = b.split_at_mut(b.len() - mid);
        rayon::join(|| reverse_pair(al, bh, leaf), || reverse_pair(ah, bl, leaf));
    } else {
        a.reverse();
        b.reverse();
        a.swap_with_slice(b);
    }
}

type Confirm<V> = Option<(bool, bool, bool, V, V)>;

/// Confirms monotonic order via recursive bisection over disjoint `&mut [T]`
/// leaves (requiring only `T: Send`), reusing serial `confirm_order`. Only runs
/// after strided pair sampling passes, on flat-sampled nonconstant slices, or
/// below `ORDER_SAMPLE_MIN_LEN`. A `<= 64`-record serial prefix check catches
/// early inversions before spawning tasks; otherwise work past a serial early
/// exit is bounded by one `confirm_order` call on the prefix (`<= 65` scalar
/// reads) plus one per leaf (`<= s.len() + 1` scalar reads) and two boundary
/// reads per confirmed leaf (`<= records.len() + 65 + 3 * leaves` total scalar
/// extractor calls).
fn confirm_order_parallel<T: Send, E: Extract<T> + Clone + Send + Sync>(
    records: &mut [T],
    extractor: &mut E,
) -> Order {
    fn run<T: Send, E: Extract<T> + Clone + Send + Sync>(
        s: &mut [T],
        ext: &E,
        leaf: usize,
    ) -> Confirm<E::Value> {
        if s.len() > leaf {
            let (l, r) = s.split_at_mut(s.len() / 2);
            let (Some((a1, d1, s1, f1, l1)), Some((a2, d2, s2, f2, l2))) =
                rayon::join(|| run(l, ext, leaf), || run(r, ext, leaf))
            else {
                return None;
            };
            let (asc, desc) = (a1 && a2 && l1 <= f2, d1 && d2 && l1 >= f2);
            return (asc || desc).then_some((asc, desc, s1 && s2 && l1 > f2, f1, l2));
        }
        let mut e = ext.clone();
        let (asc, desc, strict) = match confirm_order(s, &mut e) {
            Order::Ascending => (true, false, s.len() == 1),
            Order::Descending { strict } => (false, true, strict),
            _ => return None,
        };
        let (f, l) = (e.key(&s[0]), e.key(&s[s.len() - 1]));
        Some((asc || f == l, desc || f == l, strict, f, l))
    }
    let leaf = (MIN_TASK_BYTES / core::mem::size_of::<T>().max(1)).max(2);
    if records.len() > leaf && confirm_order(&records[..leaf.min(64)], extractor) == Order::Unsorted
    {
        return Order::Unsorted;
    }
    match run(records, extractor, leaf) {
        Some((true, _, _, _, _)) => Order::Ascending,
        Some((_, true, strict, _, _)) => Order::Descending { strict },
        _ => Order::Unsorted,
    }
}

/// Parallel preparation mirroring serial `prepare_slice` while leaving serial
/// `prepare`/`probe_order` monomorphization untouched so short serial sorts
/// (`u64/sorted/48`, `u64/equal/48`) keep their codegen (an earlier generic
/// wrapper regressed them on hosted CI; see `ROADMAP.md` for merge criteria).
fn prepare_parallel<const ROOT: bool, T: Send, E: Extract<T> + Clone + Send + Sync>(
    records: &mut [T],
    candidate: u128,
    extractor: &mut E,
    tile_len: usize,
) -> Option<u128> {
    let mut order = sample_order_pairs(records, extractor)
        .unwrap_or_else(|| confirm_order_parallel(records, extractor));
    if ROOT && order == Order::Unsorted && insertion_probe(records, extractor, tile_len) {
        return None;
    }
    if matches!(order, Order::Unsorted | Order::Flat) {
        let varying = scan_varying_waves(records, candidate, extractor.clone(), |e, r| e.key(r)).0;
        if varying == 0 {
            return None;
        }
        if order == Order::Flat {
            order = confirm_order_parallel(records, extractor);
        }
        if matches!(order, Order::Unsorted | Order::Flat) {
            return Some(varying);
        }
    }
    if order == (Order::Descending { strict: true }) {
        let half = records.len() / 2;
        let (left, right) = records.split_at_mut(half);
        let skip = right.len() - half;
        reverse_pair(left, &mut right[skip..], tile_len);
    } else {
        finish_ordered(records, order, extractor);
    }
    None
}

impl<T: Send, E: Extract<T> + Clone + Send + Sync> RefineRoot<T, E> for ParallelRoot {
    fn refine(self, sorter: &mut Sorter<'_, T, E>, records: &mut [T], varying: u128) {
        sorter.sort_root(records, varying, Requirement::All);
    }
}

impl<T: Send, E: Extract<T> + Clone + Send + Sync> Sorter<'_, T, E> {
    /// Partitions the root and finishes each bucket in its movement task,
    /// deferring oversized unbalanced children until parent scratch drops.
    fn sort_root(&mut self, records: &mut [T], varying: u128, required: Requirement) {
        let node_bytes = records.len().saturating_mul(core::mem::size_of::<T>());
        if records.len() < 4 * self.tile_len {
            self.sort_node(records, varying, required);
            return;
        }
        let shards = rayon::current_num_threads().min((node_bytes / MIN_TASK_BYTES).max(1));
        match plan_node(records, varying, self.tile_len, shards, self.extractor) {
            NodePlan::Equal(equal) => {
                let rank = Rank::new(self.extractor.clone(), equal, varying);
                let split = Split::equality(&rank, varying);
                self.partition_root(records, rank, split, shards, required);
            }
            NodePlan::Digit(digit) => {
                let split = Split::digit::<E::Value>(digit, varying);
                // Finished buckets need no child sorting; direct keys count them in parallel.
                if split.candidate == 0
                    && key::try_count_window::<T, E>(records, digit.shift, digit.width, true)
                {
                    return;
                }
                self.partition_root(
                    records,
                    KeyDigit::new(self.extractor.clone(), digit.shift),
                    split,
                    shards,
                    required,
                );
            }
            NodePlan::Packed(runs) => {
                self.partition_root_packed(records, varying, runs, shards, required);
            }
            plan => self.execute_node(records, varying, plan, required),
        }
    }

    #[cold]
    #[inline(never)]
    fn partition_root_packed(
        &mut self,
        records: &mut [T],
        varying: u128,
        runs: PackedRuns,
        shards: usize,
        required: Requirement,
    ) {
        let split = Split::packed(runs, varying);
        self.partition_root(
            records,
            KeyRuns::new(self.extractor.clone(), runs),
            split,
            shards,
            required,
        );
    }

    /// Partitions the root by `classifier` across `shards`, finishing balanced
    /// buckets cache-hot and tail-continuing oversized children in parallel
    /// after releasing all parent capacities (`O(P√n)` space).
    fn partition_root<C: Classify<T> + Clone + Send>(
        &mut self,
        records: &mut [T],
        classifier: C,
        split: Split,
        shards: usize,
        required: Requirement,
    ) {
        let defer_len = if shards > 1 && split.candidate != 0 {
            (records.len() / shards)
                .max(MIN_PARALLEL_BYTES / core::mem::size_of::<T>().max(1))
                .max(4 * self.tile_len)
        } else {
            usize::MAX
        };
        // Recycle scratch between finishers without holding the lock across user code.
        let pool = WorkspacePool::new();
        let extractor = &*self.extractor;
        let tile_len = self.tile_len;
        let visit = |bucket: usize, range: core::ops::Range<usize>, child: &mut [T]| {
            if split.candidate == 0 || split.finished == Some(bucket) || child.len() > defer_len {
                return;
            }
            let Some(required) = required.project(range) else {
                return;
            };
            // Movement retired every source and released its locks before lending
            // this final band. Finish in that task instead of handing it to a second
            // queue. Resolve the child's actual variation before checking tile allowance.
            let mut key = extractor.clone();
            let Some(varying) =
                prepare_slice::<false, _, _>(child, split.candidate, &mut key, tile_len)
            else {
                return;
            };
            let mut scratch = pool.take();
            Sorter::<T, E> {
                scratch: &mut scratch,
                extractor: &mut key,
                tile_len: tile::finishing_capacity::<T>(child.len(), varying, tile_len),
            }
            .sort_node(child, varying, required);
            pool.put(scratch);
        };
        let ends = block::partition_parallel(
            records,
            split.radix,
            classifier,
            &mut self.scratch.block,
            shards,
            &visit,
        );
        drop(pool);
        let mut start = 0;
        for (bucket, &end) in ends.iter().enumerate() {
            let (s, e) = (start, end);
            start = end;
            if e - s > defer_len
                && split.finished != Some(bucket)
                && let Some(req) = required.project(s..e)
                && let Some(varying) = prepare_parallel::<false, _, _>(
                    &mut records[s..e],
                    split.candidate,
                    self.extractor,
                    self.tile_len,
                )
            {
                self.sort_root(&mut records[s..e], varying, req);
            }
        }
    }
}

#[cfg(test)]
mod bucket_borrow_tests;
