// SPDX-License-Identifier: BSD-2-Clause

//! Routing: order probe, variation scan, node partitions, index permutations and tile leaves.

#[cfg(feature = "rayon")]
pub(crate) mod parallel;

#[cfg(test)]
mod distribution_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod refinement_tests;
mod spans;

use crate::engine::{
    block,
    key::{
        self, ByKey, Digit, Direct, Extract, Indexed, PackedRuns, PrefixWords, RadixKey, Rank,
        Unsigned, bit_len,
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
const BANDS: usize = 1 << u8::BITS;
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

pub(crate) const MAX_PARTITION_BUCKETS: usize = 1 << block::MAX_RADIX_BITS;

pub(crate) fn distribute<T, K: RadixKey, F: FnMut(&T) -> K>(
    v: &mut [T],
    s: usize,
    w: usize,
    mut f: F,
) {
    assert!((1..=MAX_PARTITION_BUCKETS.ilog2() as usize).contains(&w));
    let mut ws = Workspace::new();
    if v.len() <= tile_capacity::<T>(TILE_BYTES) {
        ws.tile.lsd_passes(v, &[Digit::new(s, w)], &mut ByKey(f));
    } else {
        let k = K::Encoded::from_usize(s);
        block::partition_with(
            v,
            w,
            &mut (),
            |_, r| (f(r).encode() >> k).to_usize(),
            &mut ws.block,
            &mut |_, _, _, _| {},
        );
    }
}

fn sample_index(len: usize, stratum: usize) -> usize {
    let stride = len / len.min(KEY_SAMPLE_LEN);
    let frac = (stratum as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    stratum * stride + ((u128::from(frac) * stride as u128) >> 64) as usize
}

struct KeySample<V>([V; KEY_SAMPLE_LEN], usize);

impl<V: Unsigned> KeySample<V> {
    fn collect<T, E: Extract<T, Value = V>>(records: &[T], extractor: &mut E) -> Self {
        let len = records.len().min(KEY_SAMPLE_LEN);
        let mut keys = [V::from_usize(0); KEY_SAMPLE_LEN];
        for (s, slot) in keys[..len].iter_mut().enumerate() {
            *slot = extractor.key(&records[sample_index(records.len(), s)]);
        }
        keys[..len].sort_unstable();
        Self(keys, len)
    }
    fn mode(&self) -> Option<V> {
        self.0[..self.1]
            .chunk_by(|a, b| a == b)
            .max_by_key(|r| r.len())
            .filter(|r| r.len() * 4 >= self.1)
            .map(|r| r[0])
    }
    fn occupancy(&self, mask: V) -> usize {
        self.0[..self.1]
            .chunk_by(|a, b| (*a & mask) == (*b & mask))
            .count()
    }
}

#[cold]
#[inline(never)]
fn choose_packed_split<V: Unsigned>(
    len: usize,
    bytes: usize,
    varying: u128,
    init: usize,
    max_r: usize,
    kids: usize,
    sample: &KeySample<V>,
) -> Option<PackedRuns> {
    let mut packed = PackedRuns::from_top_bits(varying, init)?;
    let (floors, total) = (block::block_floors(bytes), varying.count_ones() as usize);
    while packed.width() < total && packed.width() + 2 <= max_r {
        let wider = (packed.width() + 2).min(total);
        if (1usize << wider).saturating_mul(floors) > 2usize.saturating_mul(len) {
            break;
        }
        let Some(next) = PackedRuns::from_top_bits(varying, wider) else {
            break;
        };
        let buckets = 1usize << packed.width();
        let occ = sample.occupancy(V::from_u128(packed.mask()));
        if occ >= kids || occ * 4 >= buckets || (buckets > 4 * sample.1 && occ * 2 >= sample.1) {
            break;
        }
        packed = next;
    }
    Some(packed)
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
    let kids = (len / (tile_len.max(64) / 2).max(1)).max(2);
    let bits = (kids - 1).ilog2() as usize + 1;
    let max_r = (1..=MAX_SPLIT_BITS)
        .rfind(|&r| len <= block::max_pass_records(bytes, 1usize << r, shards))
        .unwrap_or(1);
    let step = if shards == 1 && bits >= SPLIT_BITS + 2 {
        ((bits - 1) % SPLIT_BITS + 1).max(4)
    } else {
        bits
    };
    let cap = SPLIT_BITS.min(max_r);
    let init = step.clamp(3.min(cap), cap);
    let top_run = (var << (128 - top)).leading_ones() as usize;
    if top_run < init
        && top_run < top
        && let Some(p) = choose_packed_split(len, bytes, var, init, max_r, kids, sample)
    {
        return NodePlan::Packed(p);
    }
    let mut w = init.min(top).max(1);
    while w < top && w + 2 <= max_r {
        let mask = Digit::new(top - w, w).mask::<V>();
        if (1usize << w) <= 4 * sample.1 && sample.occupancy(mask) * 4 >= 1usize << w {
            break;
        }
        let wider = (w + 2).min(top);
        if var & (((1u128 << (wider - w)) - 1) << (top - wider)) == 0 {
            break;
        }
        w = wider;
    }
    NodePlan::Digit(Digit::new(top - w, w))
}

#[derive(Clone, Copy)]
pub(super) enum NodePlan<V> {
    Equal(V),
    Runs { boundary: usize, set: bool },
    Digit(Digit),
    Packed(PackedRuns),
}

impl<V: Unsigned> NodePlan<V> {
    pub(super) fn split_meta(self, v: u128) -> Option<(usize, u128, Option<usize>)> {
        match self {
            Self::Runs { .. } => None,
            Self::Equal(eq) => {
                let r = Rank::new(eq, v);
                Some((2, v & !(1 << (bit_len(v) - 1)), Some(r.equal_bucket())))
            }
            Self::Digit(d) => Some((d.width, v & !d.mask::<V>().to_u128(), None)),
            Self::Packed(p) => Some((p.width(), v & !p.mask(), None)),
        }
    }
}

fn complete_split<V>(varying: u128) -> Option<NodePlan<V>> {
    let low = varying.trailing_zeros() as usize;
    let span = bit_len(varying) - low;
    if span <= SPLIT_BITS {
        return Some(NodePlan::Digit(Digit::new(low, span)));
    }
    (varying.count_ones() as usize <= SPLIT_BITS)
        .then(|| PackedRuns::from_top_bits(varying, SPLIT_BITS))
        .flatten()
        .map(NodePlan::Packed)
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
    let sample = (records.len() >= 4 * tile_len).then(|| KeySample::collect(records, ext));
    if let Some(equal) = sample.as_ref().and_then(KeySample::mode) {
        return NodePlan::Equal(equal);
    }
    let top = bit_len(varying);
    let bit = 1u128 << (top - 1);
    let mut holds = records.iter().map(|r| ext.key(r).to_u128() & bit != 0);
    if let Some(first) = holds.next()
        && let Some(pos) = holds.position(|h| h != first)
        && holds.all(|h| h != first)
    {
        return NodePlan::Runs {
            boundary: 1 + pos,
            set: first,
        };
    }
    let s = sample.unwrap_or_else(|| KeySample::collect(records, ext));
    choose_split(
        records.len(),
        size_of::<T>(),
        shards,
        top,
        varying,
        tile_len,
        &s,
    )
}

macro_rules! run_narrowed {
    ($ext:ident, $v:expr, $tile:expr, $m:ident($rec:expr, $req:expr)) => {{
        let ws = &mut Workspace::new();
        if const { E::Value::BITS > 64 } && $v >> 64 == 0 {
            Sorter(ws, &mut key::KeyHalf::<_, 0>($ext), $tile).$m($rec, $v, $req);
        } else if const { E::Value::BITS > 64 } && $v as u64 == 0 {
            Sorter(ws, &mut key::KeyHalf::<_, 64>($ext), $tile).$m($rec, $v >> 64, $req);
        } else {
            Sorter(ws, &mut $ext, $tile).$m($rec, $v, $req);
        }
    }};
}
macro_rules! run_split {
    ($plan:expr, $var:expr, |$cls:ident| $call:expr) => {
        match $plan {
            NodePlan::Equal(eq) => {
                let r = Rank::new(eq, $var);
                let $cls = move |e: &mut E, x: &T| r.bucket(e.key(x));
                $call
            }
            NodePlan::Digit(d) => {
                let sh = E::Value::from_usize(d.shift);
                let $cls = move |e: &mut E, x: &T| (e.key(x) >> sh).to_usize();
                $call
            }
            NodePlan::Packed(p) => {
                let $cls = move |e: &mut E, x: &T| p.bucket(e.key(x));
                $call
            }
            NodePlan::Runs { .. } => unreachable!(),
        }
    };
}
#[cfg(feature = "rayon")]
pub(super) use {run_narrowed, run_split};

struct Sorter<'a, T, E>(&'a mut Workspace<T>, &'a mut E, usize);

pub(crate) fn sort<T, E: Extract<T>>(records: &mut [T], extractor: E) {
    refine_with_tile_bytes(records, extractor, ALL, TILE_BYTES);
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
    if let Some(v) = prepare_slice::<true, _, _>(records, E::KEY_MASK, &mut ext, tile_len) {
        run_narrowed!(ext, v, tile_len, sort_node(records, req));
    }
}

#[cfg(test)]
fn sort_with_tile_bytes<T, E: Extract<T>>(records: &mut [T], extractor: E, tile_bytes: usize) {
    refine_with_tile_bytes(records, extractor, ALL, tile_bytes);
}

#[inline(always)]
fn prepare_slice<const PROBE: bool, T, E: Extract<T>>(
    records: &mut [T],
    cand: u128,
    ext: &mut E,
    tile_len: usize,
) -> Option<u128> {
    let sampled = probe_order(records, ext);
    if PROBE && sampled == Order::Unsorted && insertion_probe(records, ext, tile_len) {
        return None;
    }
    match resolve_varying(records, sampled, cand, ext) {
        Ok(v) => Some(v),
        Err(ord) => {
            finish_ordered(records, ord, ext);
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
        return Err(Order::Ascending);
    }
    if sampled == Order::Flat {
        let ord = confirm_order(records, ext);
        if ord <= Order::DescendingTies {
            return Err(ord);
        }
    }
    Ok(varying)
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
                return false;
            }
            Some(_) => {}
        }
    }
    if probe_len == records.len() {
        return order::insertion_sort(records, budget, ext).is_some();
    }
    let mut keys: Vec<_> = records[..probe_len].iter().map(|r| ext.key(r)).collect();
    match order::insertion_sort(&mut keys, budget, &mut Direct) {
        Some(0) | None => false,
        Some(swaps) => {
            let scaled = (swaps as u128 * records.len() as u128 / probe_len as u128) as usize;
            order::insertion_sort(records, scaled, ext).is_some()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Ascending,
    DescendingStrict,
    DescendingTies,
    Flat,
    Unsorted,
}

#[inline]
fn finish_ordered<T, E: Extract<T>>(records: &mut [T], ord: Order, ext: &mut E) {
    if ord != Order::Ascending {
        reverse_ordered(records, ord == Order::DescendingTies, ext);
    }
}

#[inline(never)]
fn reverse_ordered<T, E: Extract<T>>(records: &mut [T], ties: bool, ext: &mut E) {
    records.reverse();
    if ties {
        let mut s = 0;
        while s < records.len() {
            let (k, mut e) = (ext.key(&records[s]), s + 1);
            while e < records.len() && ext.key(&records[e]) == k {
                e += 1;
            }
            records[s..e].reverse();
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
        let (b, a) = unsafe {
            (
                ext.key(records.get_unchecked(idx - 1)),
                ext.key(records.get_unchecked(idx)),
            )
        };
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

impl<T, E: Extract<T>> Sorter<'_, T, E> {
    fn sort_child(&mut self, records: &mut [T], cand: u128, req: usize) {
        if records.len() >= 2
            && cand != 0
            && let Some(v) = prepare_slice::<false, _, _>(records, cand, self.1, self.2)
        {
            self.sort_node(records, v, req);
        }
    }

    fn sort_node(&mut self, records: &mut [T], varying: u128, req: usize) {
        if records.len() < 2 || varying == 0 {
            return;
        }
        if records.len() <= self.2 {
            return self.0.tile.sort::<E>(records, varying, self.1);
        }
        if (req == ALL || bit_len(varying) - varying.trailing_zeros() as usize <= SPLIT_BITS)
            && key::try_count_window::<T, E>(records, varying, false)
        {
            return;
        }
        if let Some(ord) =
            spans::SourceOrder::for_node(records, varying, req, self.1, size_of::<T>())
        {
            return ord.apply(records);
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
        let Some((radix, rem, done)) = plan.split_meta(varying) else {
            let NodePlan::Runs { mut boundary, set } = plan else {
                unreachable!()
            };
            if set {
                records.rotate_left(boundary);
                boundary = records.len() - boundary;
            }
            let (cand, n) = (varying & !(1 << (bit_len(varying) - 1)), records.len());
            for r in [0..boundary, boundary..n] {
                if let Some(c) = project(req, r.clone()) {
                    self.sort_child(&mut records[r], cand, c);
                }
            }
            return;
        };
        let (tile, blk, tile_len) = (&mut self.0.tile, &mut self.0.block, self.2);
        let mut fin = |b, rg, ch: &mut [T], e: &mut E| {
            if ch.len() <= tile_len && done != Some(b) && project(req, rg).is_some() {
                tile.finish_child(ch, rem, e);
            }
        };
        let ends = run_split!(plan, varying, |cls| {
            block::partition_with(records, radix, &mut *self.1, cls, blk, &mut fin)
        });
        let mut start = 0;
        for (b, &end) in ends.iter().enumerate() {
            let band = core::mem::replace(&mut start, end)..end;
            if band.len() > self.2
                && done != Some(b)
                && let Some(c) = project(req, band.clone())
            {
                self.sort_child(&mut records[band], rem, c);
            }
        }
    }
}

impl<E: Extract<usize>> Sorter<'_, usize, E> {
    pub(super) fn refine_ties(&mut self, words: &mut [usize], bits: usize, rem: u128) {
        let mask = (1usize << bits) - 1;
        if rem == 0 {
            return words.iter_mut().for_each(|w| *w &= mask);
        }
        for ties in words.chunk_by_mut(|a, b| (*a >> bits) == (*b >> bits)) {
            ties.iter_mut().for_each(|w| *w &= mask);
            if ties.len() >= 2 {
                self.sort_child(ties, rem, ALL);
            }
        }
    }
}

#[cfg(feature = "rayon")]
use indices::Prefix;
pub(crate) use indices::{argsort, order_by_cached_indices};

mod indices {
    use super::*;

    pub(crate) fn argsort<T, E: Extract<T>>(values: &[T], extractor: E) -> Vec<usize> {
        let mut indices = Vec::new();
        if let Some(order) = order_indices(values, extractor, size_of::<usize>(), &mut indices) {
            order.write_indices(&mut indices);
        }
        indices
    }

    pub(crate) fn order_by_cached_indices<T, V: Unsigned>(values: &mut [T], keys: Vec<V>) {
        let mut indices = Vec::new();
        let spans = order_indices(&keys, Direct, size_of::<T>(), &mut indices);
        drop(keys);
        match spans {
            Some(o) => o.apply(values),
            None => apply_cycles(values, indices),
        }
    }

    pub(in crate::engine::refine) struct Prefix {
        pub(in crate::engine::refine) bits: usize,
        shift: usize,
        pub(in crate::engine::refine) top: u128,
        pub(in crate::engine::refine) rem: u128,
    }

    impl Prefix {
        pub(in crate::engine::refine) fn new(len: usize, varying: u128, use_spare: bool) -> Self {
            let bits = bit_len((len - 1) as u128);
            let hi = if use_spare { bit_len(varying) } else { 0 };
            let shift = hi
                - (hi.saturating_sub(varying.trailing_zeros() as usize))
                    .min(usize::BITS as usize - bits);
            let top = if hi == 0 { 0 } else { varying >> shift };
            Self {
                bits,
                shift,
                top,
                rem: varying ^ (top << shift),
            }
        }
        #[inline(always)]
        pub(in crate::engine::refine) fn pack(&self, key: u128, idx: usize) -> usize {
            if self.top == 0 {
                idx
            } else {
                (((key >> self.shift) & self.top) as usize) << self.bits | idx
            }
        }
    }

    fn order_indices<T, E: Extract<T>>(
        values: &[T],
        mut ext: E,
        rec_bytes: usize,
        indices: &mut Vec<usize>,
    ) -> Option<spans::SourceOrder> {
        let len = values.len();
        indices.clear();
        if len < 2 {
            indices.extend(0..len);
            return None;
        }
        let tile_len = tile_capacity::<usize>(TILE_BYTES);
        let sampled = probe_order(values, &mut ext);
        let varying = match resolve_varying(values, sampled, E::KEY_MASK, &mut ext) {
            Ok(v) => v,
            Err(ord) => {
                indices.extend(0..len);
                finish_ordered(indices, ord, &mut Indexed(values, ext));
                return None;
            }
        };
        if len <= tile_len {
            indices.extend(0..len);
            let mut idx = Indexed(values, ext);
            if sampled != Order::Unsorted || !insertion_probe(indices, &mut idx, tile_len) {
                Workspace::new().tile.sort(indices, varying, &mut idx);
            }
            return None;
        }
        if let Some(order) = spans::SourceOrder::for_node(values, varying, ALL, &mut ext, rec_bytes)
        {
            return Some(order);
        }
        let shift = bit_len(varying)
            .saturating_sub(8)
            .max(varying.trailing_zeros() as usize);
        let lower = varying & ((1u128 << shift) - 1);
        let p = Prefix::new(len, lower, len.div_ceil(BANDS) > BANDS);
        let ends = scatter_indices(values, indices, &mut ext, shift, &p);
        if lower == 0 {
            return None;
        }
        let mut ws = Workspace::new();
        let (mut idx, mut pext, mut b0) = (Indexed(values, ext), PrefixWords(p.bits), 0);
        for end in ends {
            if end > b0 {
                let band = &mut indices[b0..end];
                if p.top != 0 {
                    Sorter(&mut ws, &mut pext, tile_len).sort_child(band, p.top, ALL);
                    Sorter(&mut ws, &mut idx, tile_len).refine_ties(band, p.bits, p.rem);
                } else {
                    Sorter(&mut ws, &mut idx, tile_len).sort_child(band, p.rem, ALL);
                }
                b0 = end;
            }
        }
        None
    }

    fn scatter_indices<T, E: Extract<T>>(
        values: &[T],
        indices: &mut Vec<usize>,
        ext: &mut E,
        shift: usize,
        p: &Prefix,
    ) -> [usize; BANDS] {
        let (len, band_of) = (values.len(), |k: u128| usize::from((k >> shift) as u8));
        let mut ends = [0usize; BANDS];
        values
            .iter()
            .for_each(|r| ends[band_of(ext.key(r).to_u128())] += 1);
        let (mut start, mut next) = (0, ends);
        for (c, e) in next.iter_mut().zip(&mut ends) {
            (*c, start) = (start, start + *e);
            *e = start;
        }
        indices.reserve(len);
        let out = &mut indices.spare_capacity_mut()[..len];
        for (src, r) in values.iter().enumerate() {
            let enc = ext.key(r).to_u128();
            let slot = &mut next[band_of(enc)];
            out[*slot].write(p.pack(enc, src));
            *slot += 1;
        }
        assert!(next == ends, "inconsistent radix partition");
        // SAFETY: `next == ends` proves every slot in `0..len` was written once.
        unsafe { indices.set_len(len) };
        ends
    }

    fn apply_cycles<T>(values: &mut [T], mut indices: Vec<usize>) {
        let (len, base) = (values.len(), values.as_mut_ptr());
        assert_eq!(indices.len(), len);
        for start in 0..len {
            let mut src = core::mem::replace(&mut indices[start], start);
            if src == start {
                continue;
            }
            assert!(src < len);
            // SAFETY: `indices` is a verified permutation of `0..len`; rotates one cycle.
            unsafe {
                let (held, mut pos) = (base.add(start).read(), start);
                loop {
                    core::ptr::copy_nonoverlapping(base.add(src), base.add(pos), 1);
                    (pos, src) = (src, core::mem::replace(&mut indices[src], src));
                    if src == start {
                        base.add(pos).write(held);
                        break;
                    }
                    assert!(src < len && src != pos);
                }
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
        Sorter(&mut scratch, &mut Direct, tile_capacity::<u64>(TILE_BYTES)).sort_child(
            &mut records,
            u64::MAX as u128,
            ALL,
        );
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
            Sorter(&mut scratch, &mut extractor, tile_len).execute_node(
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
}
