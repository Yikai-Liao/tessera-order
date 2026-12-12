// SPDX-License-Identifier: BSD-2-Clause

//! Routing: order probe, variation scan, node partitions and tile leaves.

#[cfg(feature = "rayon")]
pub(crate) mod parallel;

#[cfg(test)]
mod distribution_tests;
mod indices;
pub(crate) use indices::{argsort, argsort_with_ties, order_by_cached_indices};
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod refinement_tests;
mod spans;

use crate::engine::{
    block,
    key::{
        self, ByKey, Digit, Direct, Extract, KeyDigit, KeyRank, KeyRuns, PackedRuns, RadixKey,
        Rank, Unsigned, bit_len,
    },
    order,
    thresholds::{TILE_BYTES, insertion_limit},
    tile::{self, capacity as tile_capacity},
};
use alloc::vec::Vec;
use core::ops::Range;

const SPLIT_BITS: usize = 8;
const MAX_SPLIT_BITS: usize = block::MAX_RADIX_BITS;
const KEY_SAMPLE_LEN: usize = 128;
pub(super) const ALL: usize = usize::MAX;

#[inline]
pub(super) fn project(req: usize, band: Range<usize>) -> Option<usize> {
    if req == ALL {
        (band.start < band.end).then_some(ALL)
    } else {
        band.contains(&req).then(|| req - band.start)
    }
}

pub(in crate::engine) struct Workspace<T> {
    pub(super) tile: tile::Scratch<T>,
    pub(super) block: block::Buffers<T>,
}

impl<T> Workspace<T> {
    pub(super) fn new() -> Self {
        Self {
            tile: tile::Scratch::new(),
            block: block::Buffers::new(),
        }
    }
}

pub(crate) const MAX_PARTITION_BUCKETS: usize = 1 << MAX_SPLIT_BITS;

pub(crate) fn distribute<T, K: RadixKey, F: FnMut(&T) -> K>(v: &mut [T], s: usize, w: usize, f: F) {
    assert!((1..=MAX_SPLIT_BITS).contains(&w));
    if v.len() <= tile_capacity::<T>(TILE_BYTES) {
        tile::Scratch::new().lsd_passes(v, &[Digit::new(s, w)], &mut ByKey(f));
    } else {
        let cls = KeyDigit(ByKey(f), K::Encoded::from_usize(s));
        block::partition(v, w, cls, &mut block::Buffers::new(), &mut |_, _, _, _| {});
    }
}

fn sample_index(len: usize, stratum: usize) -> usize {
    let stride = len / len.min(KEY_SAMPLE_LEN);
    let frac = (stratum as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    stratum * stride + ((u128::from(frac) * stride as u128) >> 64) as usize
}

struct KeySample<V>([V; KEY_SAMPLE_LEN], usize);

impl<V: Unsigned> KeySample<V> {
    fn collect<T, E: Extract<T, Value = V>>(records: &[T], ext: &mut E) -> Self {
        let len = records.len().min(KEY_SAMPLE_LEN);
        let mut keys = [V::from_usize(0); KEY_SAMPLE_LEN];
        for (s, slot) in keys[..len].iter_mut().enumerate() {
            *slot = ext.key(&records[sample_index(records.len(), s)]);
        }
        keys[..len].sort_unstable();
        Self(keys, len)
    }
    fn mode(&self) -> Option<V> {
        let r = self.0[..self.1]
            .chunk_by(|a, b| a == b)
            .max_by_key(|r| r.len())?;
        (r.len() * 4 >= self.1).then_some(r[0])
    }
    fn occupancy(&self, m: V) -> usize {
        self.0[..self.1]
            .chunk_by(|a, b| (*a & m) == (*b & m))
            .count()
    }
}

#[cold]
#[inline(never)]
fn choose_packed_split<V: Unsigned>(
    len: usize,
    bytes: usize,
    var: u128,
    init: usize,
    kids: usize,
    sample: &KeySample<V>,
) -> Option<PackedRuns> {
    let mut p = PackedRuns::from_top_bits(var, init)?;
    let (cap_b, total) = (
        len.saturating_mul(2) / block::block_floors(bytes),
        var.count_ones() as usize,
    );
    while p.width() < total && p.width() + 2 <= MAX_SPLIT_BITS {
        let (b, wider) = (1usize << p.width(), (p.width() + 2).min(total));
        let occ = sample.occupancy(V::from_u128(p.mask()));
        if (1 << wider) <= cap_b
            && occ < kids
            && occ * 4 < b
            && (b <= 4 * sample.1 || occ * 2 < sample.1)
            && let Some(next) = PackedRuns::from_top_bits(var, wider)
        {
            p = next;
        } else {
            break;
        }
    }
    Some(p)
}

fn choose_split<V: Unsigned>(
    len: usize,
    bytes: usize,
    shards: usize,
    top: usize,
    var: u128,
    tile_len: usize,
    sample: &KeySample<V>,
) -> NodePlan<V> {
    let kids = (len / (tile_len.max(64) / 2)).max(2);
    let bits = bit_len((kids - 1) as u128);
    let step = if shards == 1 && bits >= SPLIT_BITS + 2 {
        ((bits - 1) % SPLIT_BITS + 1).max(4)
    } else {
        bits
    };
    let init = step.clamp(3, SPLIT_BITS);
    if ((var << (128 - top)).leading_ones() as usize) < init.min(top)
        && let Some(p) = choose_packed_split(len, bytes, var, init, kids, sample)
    {
        return NodePlan::Packed(p);
    }
    let mut w = init.min(top).max(1);
    while w < top && w + 2 <= MAX_SPLIT_BITS {
        let (b, wider) = (1usize << w, (w + 2).min(top));
        if var & (((1u128 << (wider - w)) - 1) << (top - wider)) == 0
            || (b <= 4 * sample.1 && sample.occupancy(Digit::new(top - w, w).mask()) * 4 >= b)
        {
            break;
        }
        w = wider;
    }
    NodePlan::Digit(Digit::new(top - w, w))
}

#[derive(Clone, Copy)]
enum NodePlan<V> {
    Equal(V),
    Runs { boundary: usize, set: bool },
    Digit(Digit),
    Packed(PackedRuns),
}

#[inline]
fn complete_split<V>(varying: u128) -> Option<NodePlan<V>> {
    let low = varying.trailing_zeros() as usize;
    if bit_len(varying) - low <= SPLIT_BITS {
        Some(NodePlan::Digit(Digit::new(low, bit_len(varying) - low)))
    } else if varying.count_ones() as usize <= SPLIT_BITS {
        PackedRuns::from_top_bits(varying, SPLIT_BITS).map(NodePlan::Packed)
    } else {
        None
    }
}

fn plan_node<T, E: Extract<T>>(
    records: &[T],
    varying: u128,
    tile_len: usize,
    shards: usize,
    ext: &mut E,
) -> NodePlan<E::Value> {
    if let Some(plan) = complete_split(varying) {
        return plan;
    }
    let n = records.len();
    let sample = (n >= 4 * tile_len).then(|| KeySample::collect(records, ext));
    if let Some(eq) = sample.as_ref().and_then(KeySample::mode) {
        return NodePlan::Equal(eq);
    }
    let top = bit_len(varying);
    let bit = 1u128 << (top - 1);
    let mut holds = records.iter().map(|r| ext.key(r).to_u128() & bit != 0);
    if let Some(set) = holds.next()
        && let Some(pos) = holds.position(|h| h != set)
        && holds.all(|h| h != set)
    {
        return NodePlan::Runs {
            boundary: 1 + pos,
            set,
        };
    }
    let s = sample.unwrap_or_else(|| KeySample::collect(records, ext));
    choose_split(n, size_of::<T>(), shards, top, varying, tile_len, &s)
}

#[derive(Clone, Copy)]
enum SplitKind<V> {
    Equal(Rank<V>),
    Digit(V),
    Packed(PackedRuns),
}

#[derive(Clone, Copy)]
struct Split<V>(usize, u128, Option<usize>, SplitKind<V>);

impl<V: Unsigned> NodePlan<V> {
    fn into_split(self, v: u128) -> Result<Split<V>, (usize, bool)> {
        Ok(match self {
            Self::Runs { boundary, set } => return Err((boundary, set)),
            Self::Equal(eq) => {
                let (r, rem) = (Rank::new(eq, v), v & !(1 << (bit_len(v) - 1)));
                Split(2, rem, Some(r.equal_bucket()), SplitKind::Equal(r))
            }
            Self::Digit(d) => {
                let rem = v & !d.mask::<V>().to_u128();
                Split(d.width, rem, None, SplitKind::Digit(V::from_usize(d.shift)))
            }
            Self::Packed(p) => Split(p.width(), v & !p.mask(), None, SplitKind::Packed(p)),
        })
    }
}

pub(crate) trait TieSink<T> {
    const ACTIVE: bool;
    fn finish_band(&mut self, band: &mut [T]);
    #[inline(always)]
    fn finish_equal(&mut self, band: &mut [T]) {
        if const { Self::ACTIVE } && band.len() >= 2 {
            self.finish_band(band);
        }
    }
}

impl<T> TieSink<T> for () {
    const ACTIVE: bool = false;
    #[inline(always)]
    fn finish_band(&mut self, _: &mut [T]) {}
}

pub(crate) struct TieFn<F>(pub(crate) F);

impl<T, F: FnMut(&mut [T])> TieSink<T> for TieFn<F> {
    const ACTIVE: bool = true;
    #[inline]
    fn finish_band(&mut self, band: &mut [T]) {
        (self.0)(band);
    }
}

#[inline(always)]
pub(in crate::engine) fn finish_sorted_ties<T, E: Extract<T>, S: TieSink<T>>(
    records: &mut [T],
    ext: &mut E,
    ties: &mut S,
) {
    if const { !S::ACTIVE } || records.len() < 2 {
        return;
    }
    let (mut start, mut prev) = (0, ext.key(&records[0]));
    for i in 1..records.len() {
        let k = ext.key(&records[i]);
        if k != prev {
            if i - start >= 2 {
                ties.finish_band(&mut records[start..i]);
            }
            (start, prev) = (i, k);
        }
    }
    if records.len() - start >= 2 {
        ties.finish_band(&mut records[start..]);
    }
}

macro_rules! run_narrowed {
    ($ext:ident, $ties:expr, $v:expr, $tile:expr, $m:ident($rec:expr, $req:expr)) => {{
        let ws = &mut Workspace::new();
        if const { E::Value::BITS > 64 } && $v >> 64 == 0 {
            Sorter(ws, &mut key::KeyHalf::<_, 0>($ext), $tile, $ties).$m($rec, $v, $req);
        } else if const { E::Value::BITS > 64 } && $v as u64 == 0 {
            Sorter(ws, &mut key::KeyHalf::<_, 64>($ext), $tile, $ties).$m($rec, $v >> 64, $req);
        } else {
            Sorter(ws, &mut $ext, $tile, $ties).$m($rec, $v, $req);
        }
    }};
}
#[cfg(feature = "rayon")]
pub(super) use run_narrowed;

struct Sorter<'a, T, E, S>(&'a mut Workspace<T>, &'a mut E, usize, &'a mut S);

pub(crate) fn sort<T, E: Extract<T>>(records: &mut [T], extractor: E) {
    refine_with_tile_bytes(records, extractor, ALL, TILE_BYTES);
}

pub(crate) fn sort_with_ties<T, E: Extract<T>, S: TieSink<T>>(
    records: &mut [T],
    mut ext: E,
    mut ties: S,
) {
    if records.len() < 2 {
        return;
    }
    if size_of::<T>() == 0 {
        return finish_sorted_ties(records, &mut ext, &mut ties);
    }
    let tile_len = tile_capacity::<T>(TILE_BYTES);
    if let Some(v) =
        prepare_slice::<true, _, _, _>(records, E::KEY_MASK, &mut ext, tile_len, &mut ties)
    {
        run_narrowed!(ext, &mut ties, v, tile_len, sort_node(records, ALL));
    }
}

pub(crate) fn select_nth<T, E: Extract<T>>(
    values: &mut [T],
    index: usize,
    extractor: E,
) -> (&mut [T], &mut T, &mut [T]) {
    assert!(index < values.len(), "selection index out of bounds");
    refine_with_tile_bytes(values, extractor, index, TILE_BYTES);
    let (before, rest) = values.split_at_mut(index);
    let (selected, after) = rest.split_first_mut().unwrap();
    (before, selected, after)
}

fn refine_with_tile_bytes<T, E: Extract<T>>(
    records: &mut [T],
    mut ext: E,
    req: usize,
    tile_bytes: usize,
) {
    if records.len() < 2 || size_of::<T>() == 0 {
        return;
    }
    let tile_len = tile_capacity::<T>(tile_bytes);
    if req < records.len()
        && records.len() > tile_len
        && spans::SourceOrder::finish_cut(records, req, &mut ext)
    {
        return;
    }
    if let Some(v) =
        prepare_slice::<true, _, _, _>(records, E::KEY_MASK, &mut ext, tile_len, &mut ())
    {
        run_narrowed!(ext, &mut (), v, tile_len, sort_node(records, req));
    }
}

#[cfg(test)]
fn sort_with_tile_bytes<T, E: Extract<T>>(records: &mut [T], extractor: E, tile_bytes: usize) {
    refine_with_tile_bytes(records, extractor, ALL, tile_bytes);
}

#[inline(always)]
fn prepare_slice<const PROBE: bool, T, E: Extract<T>, S: TieSink<T>>(
    records: &mut [T],
    cand: u128,
    ext: &mut E,
    tile_len: usize,
    ties: &mut S,
) -> Option<u128> {
    let sampled = probe_order(records, ext);
    if PROBE && sampled == Order::Unsorted && insertion_probe(records, ext, tile_len) {
        finish_sorted_ties(records, ext, ties);
        return None;
    }
    match resolve_varying(records, sampled, cand, ext) {
        Ok(v) => Some(v),
        Err(ord) => {
            finish_ordered(records, ord, ext, ties);
            None
        }
    }
}

#[inline(always)]
fn resolve_varying<T, E: Extract<T>>(
    records: &[T],
    sampled: Order,
    cand: u128,
    ext: &mut E,
) -> Result<u128, Order> {
    if sampled <= Order::DescendingTies {
        return Err(sampled);
    }
    let varying = order::scan_varying_bits(records, cand, ext);
    if varying == 0 {
        return Err(Order::Equal);
    }
    if sampled == Order::Flat {
        let ord = confirm_order(records, ext);
        if ord <= Order::DescendingTies {
            return Err(ord);
        }
    }
    Ok(varying)
}

#[cold]
#[inline(never)]
fn finish_ordered_prefix<T, E: Extract<T>>(
    records: &mut [T],
    confirmed: usize,
    ext: &mut E,
    tile_len: usize,
) -> bool {
    debug_assert!((2..records.len()).contains(&confirmed));
    let unit = tile_len.max(1);
    let tail_cap = unit * records.len().div_ceil(unit).isqrt();
    if let Some(span) = records.len().checked_sub(tail_cap + confirmed + 1)
        && span >= 32
    {
        let step = span / 16;
        let mut prev = ext.key(&records[confirmed - 1]);
        for s in 1..=16 {
            let idx = confirmed + s * step;
            let (k0, k1) = (ext.key(&records[idx - 1]), ext.key(&records[idx]));
            if prev > k0 || k0 > k1 {
                return false;
            }
            prev = k1;
        }
    }
    let Some(off) = order::first_inversion(&records[confirmed - 1..], ext) else {
        return true;
    };
    let cut = confirmed + off;
    if records.len() - cut > tail_cap {
        return false;
    }
    let tail = &mut records[cut..];
    if tail.len() <= insertion_limit::<T>().min(tile_len) {
        order::finish_insertion(tail, ext);
    } else {
        Sorter(&mut Workspace::new(), ext, tile_len, &mut ()).sort_child(tail, E::KEY_MASK, ALL);
    }
    let first_tail = ext.key(&records[cut]);
    let last_left = ext.key(&records[cut - 1]);
    if last_left > first_tail {
        let lo = records[..cut].partition_point(|r| ext.key(r) <= first_tail);
        let hi = cut + records[cut..].partition_point(|r| ext.key(r) < last_left);
        if cut - lo == 1 {
            records[lo..hi].rotate_left(1);
        } else if hi - cut == 1 {
            records[lo..hi].rotate_right(1);
        } else {
            order::merge_sorted_tail(&mut records[lo..hi], cut - lo, ext);
        }
    }
    true
}

fn insertion_probe<T, E: Extract<T>>(records: &mut [T], ext: &mut E, tile_len: usize) -> bool {
    const HEAD: usize = 64;
    if records.len() <= insertion_limit::<T>().min(tile_len) {
        order::finish_insertion(records, ext);
        return true;
    }
    let probe_len = tile_len.max(2).min(records.len());
    let budget = probe_len / 4;
    if probe_len > HEAD {
        let mut head = [E::Value::from_usize(0); HEAD];
        for (s, r) in head.iter_mut().zip(&records[..HEAD]) {
            *s = ext.key(r);
        }
        match order::insertion_loop(&mut head, HEAD / 4, &mut Direct, order::by_key) {
            None => return false,
            Some(0)
                if probe_len < records.len()
                    && order::confirm_ascending(&records[HEAD..probe_len], ext, head[HEAD - 1]) =>
            {
                return finish_ordered_prefix(records, probe_len, ext, tile_len);
            }
            Some(_) => {}
        }
    }
    if probe_len == records.len() {
        return order::insertion_sort(records, budget, ext).is_some();
    }
    let mut keys: Vec<_> = records[..probe_len].iter().map(|r| ext.key(r)).collect();
    match order::insertion_sort(&mut keys, budget, &mut Direct) {
        None => false,
        Some(0) => finish_ordered_prefix(records, probe_len, ext, tile_len),
        Some(swaps) => {
            let scaled = (swaps as u128 * records.len() as u128 / probe_len as u128) as usize;
            order::insertion_sort(records, scaled, ext).is_some()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Equal,
    Ascending,
    DescendingStrict,
    DescendingTies,
    Flat,
    Unsorted,
}

#[inline(always)]
fn finish_ordered<T, E: Extract<T>, S: TieSink<T>>(
    records: &mut [T],
    ord: Order,
    ext: &mut E,
    ties: &mut S,
) {
    if ord >= Order::DescendingStrict {
        reverse_ordered(records, ord == Order::DescendingTies, ext, ties);
    } else if ord == Order::Equal {
        ties.finish_equal(records);
    } else {
        finish_sorted_ties(records, ext, ties);
    }
}

#[inline(never)]
fn reverse_ordered<T, E: Extract<T>, S: TieSink<T>>(
    records: &mut [T],
    ties: bool,
    ext: &mut E,
    sink: &mut S,
) {
    records.reverse();
    if ties {
        let mut s = 0;
        while s < records.len() {
            let (k, mut e) = (ext.key(&records[s]), s + 1);
            while e < records.len() && ext.key(&records[e]) == k {
                e += 1;
            }
            records[s..e].reverse();
            sink.finish_equal(&mut records[s..e]);
            s = e;
        }
    }
}

#[inline(always)]
fn sample_order_pairs<T, E: Extract<T>>(records: &[T], ext: &mut E) -> Option<Order> {
    if records.len() < 8192 {
        return None;
    }
    let (stride, mut asc, mut desc) = ((records.len() / 4096).max(128), true, true);
    for idx in (stride..records.len()).step_by(stride) {
        // SAFETY: `1 <= stride <= idx < records.len()`.
        let b = ext.key(unsafe { records.get_unchecked(idx - 1) });
        // SAFETY: `idx < records.len()`.
        let a = ext.key(unsafe { records.get_unchecked(idx) });
        asc &= b <= a;
        desc &= b >= a;
        if !asc && !desc {
            return Some(Order::Unsorted);
        }
    }
    (asc && desc).then_some(Order::Flat)
}

#[inline(never)]
fn probe_order<T, E: Extract<T>>(records: &[T], ext: &mut E) -> Order {
    sample_order_pairs(records, ext).unwrap_or_else(|| confirm_order(records, ext))
}

fn confirm_order<T, E: Extract<T>>(records: &[T], ext: &mut E) -> Order {
    let first = ext.key(&records[0]);
    let mut tail = records[1..].iter();
    let Some(mut cur) = tail.next().map(|r| ext.key(r)) else {
        return Order::Ascending;
    };
    let (mut asc, mut desc, mut strict) = (first <= cur, first >= cur, first != cur);
    if let Some(after) = tail.next().map(|r| ext.key(r)) {
        asc &= cur <= after;
        desc &= cur >= after;
        strict &= cur != after;
        cur = after;
        if !asc && !desc {
            return Order::Unsorted;
        }
    }
    if asc
        && desc
        && let Some((last, mid)) = tail.as_slice().split_last()
    {
        let last = ext.key(last);
        if cur == last {
            return if order::confirm_equal(mid, ext, cur) {
                Order::Ascending
            } else {
                Order::Unsorted
            };
        }
        asc = cur < last;
    }
    if asc {
        return if order::confirm_ascending(tail.as_slice(), ext, cur) {
            Order::Ascending
        } else {
            Order::Unsorted
        };
    }
    match order::confirm_descending(tail.as_slice(), ext, cur, strict) {
        Some(true) => Order::DescendingStrict,
        Some(false) => Order::DescendingTies,
        None => Order::Unsorted,
    }
}

impl<T, E: Extract<T>, S: TieSink<T>> Sorter<'_, T, E, S> {
    fn sort_child(&mut self, records: &mut [T], cand: u128, req: usize) {
        if records.len() < 2 {
            return;
        }
        if cand == 0 {
            return self.3.finish_equal(records);
        }
        if let Some(v) = prepare_slice::<false, _, _, _>(records, cand, self.1, self.2, self.3) {
            self.sort_node(records, v, req);
        }
    }

    fn sort_node(&mut self, records: &mut [T], varying: u128, req: usize) {
        if records.len() < 2 {
            return;
        }
        if varying == 0 {
            return self.3.finish_equal(records);
        }
        if records.len() <= self.2 {
            return self.0.tile.sort::<E, S>(records, varying, self.1, self.3);
        }
        if const { !S::ACTIVE }
            && (req == ALL || bit_len(varying) - varying.trailing_zeros() as usize <= SPLIT_BITS)
            && key::try_count_window::<T, E>(records, varying, false)
        {
            return;
        }
        if let Some(ord) =
            spans::SourceOrder::for_node(records, varying, req, self.1, size_of::<T>())
        {
            ord.apply(records);
            return finish_sorted_ties(records, self.1, self.3);
        }
        let plan = plan_node(records, varying, self.2, 1, self.1);
        self.execute_node(records, varying, plan, req);
    }

    fn execute_node(
        &mut self,
        records: &mut [T],
        varying: u128,
        plan: NodePlan<E::Value>,
        req: usize,
    ) {
        let split = match plan.into_split(varying) {
            Err((mut b, set)) => {
                if set {
                    records.rotate_left(b);
                    b = records.len() - b;
                }
                let (cand, n) = (varying & !(1 << (bit_len(varying) - 1)), records.len());
                for r in [0..b, b..n] {
                    if let Some(c) = project(req, r.clone()) {
                        self.sort_child(&mut records[r], cand, c);
                    }
                }
                return;
            }
            Ok(s) => s,
        };
        let (tile, blk, tile_len, ties) =
            (&mut self.0.tile, &mut self.0.block, self.2, &mut *self.3);
        let mut fin = |b, r, ch: &mut [T], e: &mut E| {
            if ch.len() <= tile_len && project(req, r).is_some() {
                if split.2 == Some(b) || split.1 == 0 {
                    ties.finish_equal(ch);
                } else {
                    tile.finish_child(ch, split.1, e, ties);
                }
            }
        };
        macro_rules! run {
            ($c:expr) => {
                block::partition(records, split.0, $c, blk, &mut |b, rg, ch, c| {
                    fin(b, rg, ch, c.0)
                })
            };
        }
        let ends = match split.3 {
            SplitKind::Equal(r) => run!(KeyRank(&mut *self.1, r)),
            SplitKind::Digit(sh) => run!(KeyDigit(&mut *self.1, sh)),
            SplitKind::Packed(p) => run!(KeyRuns(&mut *self.1, p)),
        };
        let mut start = 0;
        for (b, &end) in ends.iter().enumerate() {
            let band = core::mem::replace(&mut start, end)..end;
            if band.len() > self.2
                && let Some(c) = project(req, band.clone())
            {
                if split.2 == Some(b) || split.1 == 0 {
                    self.3.finish_equal(&mut records[band]);
                } else {
                    self.sort_child(&mut records[band], split.1, c);
                }
            }
        }
    }
}

impl<E: Extract<usize>, S: TieSink<usize>> Sorter<'_, usize, E, S> {
    pub(super) fn refine_ties(&mut self, words: &mut [usize], bits: usize, rem: u128) {
        let mask = (1usize << bits) - 1;
        if const { !S::ACTIVE } && rem == 0 {
            return words.iter_mut().for_each(|w| *w &= mask);
        }
        for ties in words.chunk_by_mut(|a, b| (*a >> bits) == (*b >> bits)) {
            ties.iter_mut().for_each(|w| *w &= mask);
            if rem == 0 {
                self.3.finish_equal(ties);
            } else if ties.len() >= 2 {
                self.sort_child(ties, rem, ALL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::engine::key::ByKey;
    use core::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn endpoint_selection_preserves_callback_edits() {
        for rank in [0, 3] {
            let keys = if rank == 0 {
                [5, 5, 4, 1]
            } else {
                [9, 6, 5, 5]
            };
            let records = || core::array::from_fn::<_, 4, _>(|id| (id, Cell::new(keys[id])));
            let mut values = records();
            let tile_bytes = core::mem::size_of_val(&values) / 2;
            let peer = if rank == 0 { 1 } else { 2 };
            let panic = catch_unwind(AssertUnwindSafe(|| {
                refine_with_tile_bytes(
                    &mut values,
                    ByKey(|(id, key): &(usize, Cell<u8>)| {
                        if *id == peer {
                            key.set(42);
                            std::panic::panic_any(*id);
                        }
                        key.get()
                    }),
                    rank,
                    tile_bytes,
                );
            }))
            .unwrap_err();
            assert_eq!(*panic.downcast::<usize>().unwrap(), peer);
            assert_eq!(
                values.map(|(id, key)| (id, key.get())),
                core::array::from_fn(|id| (id, if id == peer { 42 } else { keys[id] }))
            );

            let mut values = records();
            let mut edits = [0; 4];
            refine_with_tile_bytes(
                &mut values,
                ByKey(|(id, key): &(usize, Cell<u8>)| {
                    edits[*id] += 1;
                    key.replace(key.get() + 1)
                }),
                rank,
                tile_bytes,
            );
            values.sort_by_key(|r| r.0);
            assert!(edits[3 - rank] >= 2);
            assert_eq!(
                values.map(|(id, key)| (id, key.get())),
                core::array::from_fn(|id| (id, keys[id] + edits[id]))
            );
        }
    }

    #[test]
    fn confirmation_preserves_direction_and_ties() {
        for len in 1..=6 {
            for mut encoded in 0..3usize.pow(len) {
                let records: Vec<u64> = (0..len)
                    .map(|_| {
                        let key = (encoded % 3) as u64;
                        encoded /= 3;
                        key
                    })
                    .collect();
                let expected = if records.windows(2).all(|pair| pair[0] <= pair[1]) {
                    Order::Ascending
                } else if records.windows(2).all(|pair| pair[0] > pair[1]) {
                    Order::DescendingStrict
                } else if records.windows(2).all(|pair| pair[0] >= pair[1]) {
                    Order::DescendingTies
                } else {
                    Order::Unsorted
                };
                assert!(
                    confirm_order(&records, &mut Direct) == expected,
                    "{records:?}"
                );
                assert!(
                    confirm_order(&records, &mut ByKey(|key: &u64| *key)) == expected,
                    "{records:?}"
                );
            }
        }
    }

    #[test]
    fn confirm_order_finds_unsampled_inversion() {
        let len = if cfg!(miri) { 130 } else { 8192 };
        let mut values: Vec<_> = (0..len as u64).collect();
        let index = len / 2 + 1;
        values.swap(index, index + 1);
        assert!(confirm_order(&values, &mut Direct) == Order::Unsorted);
        crate::sort(&mut values);
        assert_eq!(values, (0..len as u64).collect::<Vec<_>>());
    }

    #[test]
    #[cfg_attr(miri, ignore = "sampling adds no distinct ownership boundary")]
    fn child_flat_sample_does_not_certify_order() {
        let mut records = alloc::vec![0u64; 3 * 8192];
        records[4] = 1;
        let mut expected = records.clone();
        expected.sort();
        let mut scratch = Workspace::new();
        Sorter(
            &mut scratch,
            &mut Direct,
            tile_capacity::<u64>(TILE_BYTES),
            &mut (),
        )
        .sort_child(&mut records, u64::MAX as u128, ALL);
        assert_eq!(records, expected);
    }

    #[test]
    fn key_panic_keeps_borrowed_records() {
        let len = if cfg!(miri) { 65 } else { 513 };
        let mut total = 0;
        let key = |id: usize| (id as u64).wrapping_mul(0x9e3779b97f4a7c15);
        {
            let mut backing: Vec<_> = (0..len).collect();
            let mut probe: Vec<_> = backing.iter_mut().enumerate().collect();
            sort_with_tile_bytes::<_, _>(
                &mut probe,
                ByKey(|x: &(usize, &mut usize)| {
                    total += 1;
                    key(x.0)
                }),
                128,
            );
        }
        let steps = if cfg!(miri) { 4 } else { 64 };
        for changing in [false, true] {
            for step in 0..steps {
                let at = 1 + step * total / steps;
                let mut values: Vec<_> = (0..len).collect();
                let mut records: Vec<_> = values.iter_mut().enumerate().collect();
                let mut calls = 0;
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    sort_with_tile_bytes::<_, _>(
                        &mut records,
                        ByKey(|x: &(usize, &mut usize)| {
                            calls += 1;
                            if !changing && calls == at {
                                panic!("key failed");
                            }
                            if changing && calls >= at {
                                calls as u64 % 3
                            } else {
                                key(x.0)
                            }
                        }),
                        128,
                    );
                }));
                if !changing {
                    assert!(outcome.is_err(), "unreached panic at {at}/{total}");
                    assert_eq!(calls, at);
                }
                records.sort_by_key(|x| x.0);
                for (id, (identity, value)) in records.iter_mut().enumerate() {
                    assert_eq!(*identity, id);
                    assert_eq!(**value, id);
                    **value += len;
                }
                drop(records);
                assert_eq!(values, (len..2 * len).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn variation_stays_within_candidate() {
        assert_eq!(
            order::scan_varying_bits(&[0u64, u64::MAX], 0xff, &mut Direct),
            0xff
        );
    }

    #[test]
    fn variation_covers_late_bits_and_key_widths() {
        for len in [1, 64, 65, 192, 193, 1025] {
            let mut records = alloc::vec![7u128; len];
            records[len - 1] |= 1 << 127;
            for candidate in [0, 0xff, u128::MAX] {
                let expected = records
                    .iter()
                    .fold(0, |bits, key| bits | (key ^ records[0]));
                assert_eq!(
                    order::scan_varying_bits(&records, candidate, &mut Direct),
                    expected & candidate
                );
            }
            let narrow = alloc::vec![17u8; len];
            assert_eq!(
                order::scan_varying_bits(&narrow, u8::MAX as u128, &mut Direct),
                0
            );
        }
    }

    #[test]
    fn peeled_equality_chains_stay_shallow() {
        const TILE_BYTES: usize = 128;
        let levels = if cfg!(miri) { 4 } else { 200 };
        let min_sampled = 4 * tile_capacity::<u64>(TILE_BYTES);
        let len = min_sampled + levels * KEY_SAMPLE_LEN;
        let mut remaining: Vec<usize> = (0..len).collect();
        let mut keys = alloc::vec![0u64; len];
        let mut pivot = u64::MAX;
        while remaining.len() >= min_sampled + KEY_SAMPLE_LEN {
            let sampled: Vec<_> = (0..KEY_SAMPLE_LEN)
                .map(|stratum| sample_index(remaining.len(), stratum))
                .collect();
            for &index in sampled.iter().rev() {
                keys[remaining.remove(index)] = pivot;
            }
            pivot -= 1;
        }
        for (index, &slot) in remaining.iter().enumerate() {
            keys[slot] = (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 8;
        }
        let mut records: Vec<_> = keys.iter().copied().enumerate().collect();
        let mut calls = 0usize;
        sort_with_tile_bytes(
            &mut records,
            ByKey(|record: &(usize, u64)| {
                calls += 1;
                record.1
            }),
            TILE_BYTES,
        );
        assert!(records.windows(2).all(|pair| pair[0].1 <= pair[1].1));
        assert!(
            records
                .windows(2)
                .all(|pair| pair[0].1 < pair[1].1 || pair[0].0 < pair[1].0)
        );
        assert!(calls < 64 * len, "{calls} key calls for {len} records");
    }

    #[test]
    fn changing_pivot_keeps_owned_records() {
        use crate::engine::unwind::{Drops, Tracked};

        for greater in [false, true] {
            let len = if cfg!(miri) { 65 } else { 129 };
            let pivot = if greater { 0 } else { 0x1ff };
            let (drops, mut records) = Drops::records(len, |_| Cell::new(1u16));
            let mut scratch = Workspace::new();
            let planning = Cell::new(true);
            let mut extractor = ByKey(|record: &Tracked<Cell<u16>>| {
                if planning.get() {
                    return pivot;
                }
                record.value.replace((record.id as u16 % 2) << 8)
            });
            let tile_len = tile_capacity::<Tracked<Cell<u16>>>(128);
            let plan = plan_node(&records, 0x1ff, tile_len, 1, &mut extractor);
            assert!(matches!(plan, NodePlan::Equal(equal) if equal == pivot));
            planning.set(false);
            Sorter(&mut scratch, &mut extractor, tile_len, &mut ()).execute_node(
                &mut records,
                0x1ff,
                plan,
                ALL,
            );

            drops.assert_live(&records);
            for (id, record) in records.iter().enumerate() {
                assert_eq!(record.id, id);
                assert_eq!(record.value.get(), (id as u16 % 2) << 8);
            }
            crate::sort_by_key(&mut records, |record| (record.id as u128) << 64);
            assert!(
                records
                    .iter()
                    .enumerate()
                    .all(|(id, record)| record.id == id)
            );
            drops.assert_dropped(records);
        }
    }

    #[test]
    fn padded_tuple_key_mask_propagates() {
        type Key = (u64, u8);
        type Extractor = ByKey<fn(&u8) -> Key>;
        let mask = (1u128 << 72) - 1;
        assert_eq!(<Direct as Extract<Key>>::KEY_MASK, mask);
        assert_eq!(<Extractor as Extract<u8>>::KEY_MASK, mask);
        assert_eq!(<Direct as Extract<u64>>::KEY_MASK, u64::MAX as u128);
        assert_eq!(
            <Direct as Extract<core::cmp::Reverse<(u16, u8)>>>::KEY_MASK,
            (1u128 << 24) - 1
        );

        use crate::engine::key::RadixKey;
        use core::cmp::Reverse;
        assert_eq!(<Direct as Extract<bool>>::KEY_MASK, 1);
        assert_eq!(<Direct as Extract<Reverse<bool>>>::KEY_MASK, 1);
        assert_eq!(<Direct as Extract<char>>::KEY_MASK, 0x001f_ffff);
        assert_eq!(<Direct as Extract<Reverse<char>>>::KEY_MASK, 0x001f_ffff);
        assert_eq!(<Direct as Extract<[u8; 3]>>::KEY_MASK, (1u128 << 24) - 1);
        type Mixed = (bool, Reverse<char>, u8);
        type MixedExt = ByKey<fn(&u8) -> Mixed>;
        let mixed = (1u128 << 40) | (0x001f_ffffu128 << 8) | 0xff;
        assert_eq!(<Direct as Extract<Mixed>>::KEY_MASK, mixed);
        assert_eq!(<MixedExt as Extract<u8>>::KEY_MASK, mixed);

        fn assert_early_stop<K: RadixKey>(base: K, flipped: &[K]) {
            let mut keys = vec![base; 512];
            keys[1..1 + flipped.len()].copy_from_slice(flipped);
            let (mut calls, mask) = (0, <Direct as Extract<K>>::KEY_MASK);
            let mut ext = ByKey(|k: &K| {
                calls += 1;
                *k
            });
            assert_eq!(order::scan_varying_bits(&keys, mask, &mut ext), mask);
            assert!(calls < keys.len(), "read all {calls} records");
        }
        assert_early_stop(false, &[true]);
        assert_early_stop(
            Reverse('\0'),
            &[Reverse('\u{0f_ffff}'), Reverse('\u{10_ffff}')],
        );
        assert_early_stop((false, 0u64), &[(true, u64::MAX)]);
    }

    #[test]
    fn ordered_prefix_finishes_overlaps_ties_inconsistent_keys_and_early_rejects() {
        use crate::engine::unwind::{Drops, Tracked};

        const SMALL_TILE: usize = 128;
        let prefix_len = if cfg!(miri) { 80 } else { 400 };
        let tail_len = if cfg!(miri) { 10 } else { 24 };

        // 1. Single-left (`cut - lo == 1`), single-right (`hi - cut == 1`), and full
        // overlapping tail with duplicate keys across the boundary preserve stability.
        let cases: [Vec<u64>; 3] = [
            // `cut - lo == 1`: first tail element sits above prefix, remaining tail sits between prefix and it.
            (0..prefix_len as u64)
                .map(|i| i * 2)
                .chain(core::iter::once(prefix_len as u64 * 4))
                .chain(
                    (0..tail_len as u64 - 1)
                        .rev()
                        .map(|i| prefix_len as u64 * 2 + i),
                )
                .collect(),
            // `hi - cut == 1`: one low key followed by keys at or above `last_left`.
            (0..prefix_len as u64)
                .map(|i| i * 2 + 10)
                .chain(core::iter::once(3))
                .chain((0..tail_len as u64 - 1).map(|i| prefix_len as u64 * 2 + 10 + i))
                .collect(),
            // General overlap with duplicate keys straddling prefix and tail.
            (0..prefix_len as u64)
                .map(|i| i / 2 * 2)
                .chain((0..tail_len as u64).map(|i| (i * 7) % (prefix_len as u64 / 2)))
                .collect(),
        ];
        for keys in cases {
            let (drops, mut recs) = Drops::records(keys.len(), |i| keys[i]);
            sort_with_tile_bytes(&mut recs, ByKey(|r: &Tracked<u64>| r.value), SMALL_TILE);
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

        // 2. `sort_by_prefix` merges equal-prefix records across the prefix/tail seam
        // before invoking the tie callback once per merged equal-prefix band.
        let n_pref = if cfg!(miri) { 128 } else { 9_000 };
        let mut pref_rows: Vec<(u64, u32, usize)> = (0..n_pref)
            .map(|i| ((i as u64 / 4) * 2, 10 + (3 - (i % 4)) as u32, i))
            .collect();
        for t in 0..16usize {
            pref_rows.push(((t as u64) * 4, (t % 3) as u32, n_pref + t));
        }
        let mut expected_rows = pref_rows.clone();
        expected_rows.sort_by_key(|r| (r.0, r.1));
        let mut zero_calls: Vec<Vec<usize>> = Vec::new();
        crate::sort_by_prefix(
            &mut pref_rows,
            |r| r.0,
            |band| {
                if band[0].0 == 0 {
                    zero_calls.push(band.iter().map(|r| r.2).collect());
                }
                band.sort_by_key(|r| r.1);
            },
        );
        assert_eq!(zero_calls, alloc::vec![alloc::vec![0, 1, 2, 3, n_pref]]);
        assert_eq!(pref_rows, expected_rows);

        // 3. Inconsistent changing keys across `finish_ordered_prefix` preserve every record.
        let (drops, mut flips) = Drops::records(prefix_len + tail_len, |i| i as u64);
        let tick = core::cell::Cell::new(0u64);
        sort_with_tile_bytes(
            &mut flips,
            ByKey(|r: &Tracked<u64>| {
                let c = tick.get().wrapping_add(1);
                tick.set(c);
                if r.id < prefix_len && c <= prefix_len as u64 + 8 {
                    r.value
                } else {
                    c.wrapping_mul(0x9e37_79b9_7f4a_7c15) & 0xff
                }
            }),
            SMALL_TILE,
        );
        drops.assert_live(&flips);
        drops.assert_dropped(flips);

        // 4. Concatenated half-sorted runs reject ordered-prefix finishing and still sort cleanly.
        let half = if cfg!(miri) { 120 } else { 2_000 };
        let mut probe_copy: Vec<u64> = (0..half as u64).chain(0..half as u64).collect();
        let mut expected_halves = probe_copy.clone();
        expected_halves.sort_unstable();
        let tile_len = tile_capacity::<u64>(SMALL_TILE);
        assert!(!finish_ordered_prefix(
            &mut probe_copy,
            tile_len,
            &mut Direct,
            tile_len,
        ));
        crate::sort(&mut probe_copy);
        assert_eq!(probe_copy, expected_halves);
    }
}
