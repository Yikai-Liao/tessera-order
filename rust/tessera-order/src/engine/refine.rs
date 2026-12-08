// SPDX-License-Identifier: BSD-2-Clause

//! Routing: order probe, variation scan, node partitions and tile leaves.

#[cfg(feature = "rayon")]
pub(crate) mod parallel;

#[cfg(test)]
mod distribution_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod refinement_tests;

use crate::engine::{
    block,
    key::{
        self, ByKey, Digit, Direct, Extract, Indexed, PrefixWords, RadixKey, Rank, Unsigned,
        bit_len,
    },
    order,
    thresholds::{TILE_BYTES, insertion_limit},
    tile::{self, capacity as tile_capacity},
};
use alloc::vec::Vec;
use core::{mem::MaybeUninit, ops::Range};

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

pub(crate) const MAX_PARTITION_BUCKETS: usize = {
    let (a, b) = (1usize << block::MAX_RADIX_BITS, tile::MAX_DIGIT_BUCKETS);
    if a < b { a } else { b }
};

pub(crate) fn distribute<T, K: RadixKey>(
    values: &mut [T],
    shift: usize,
    width: usize,
    mut category: impl FnMut(&T) -> K,
) {
    let mut ws = Workspace::new();
    assert!((1..=MAX_PARTITION_BUCKETS.ilog2() as usize).contains(&width));
    if values.len() <= tile_capacity::<T>(TILE_BYTES) {
        let mut c = MaybeUninit::uninit();
        ws.tile.counting_passes(
            values,
            &[Digit::new(shift, width)],
            &mut c,
            &mut ByKey(category),
        );
    } else {
        let sh = K::Encoded::from_usize(shift);
        let mut cls = move |r: &T| (category(r).encode() >> sh).to_usize();
        block::partition(values, width, &mut cls, &mut ws.block, &mut |_, _, _, _| {});
    }
}

fn sample_index(len: usize, stratum: usize) -> usize {
    let stride = len / len.min(KEY_SAMPLE_LEN);
    let frac = (stratum as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    stratum * stride + ((u128::from(frac) * stride as u128) >> 64) as usize
}

struct KeySample<V> {
    keys: [V; KEY_SAMPLE_LEN],
    len: usize,
}

impl<V: Unsigned> KeySample<V> {
    fn collect<T, E: Extract<T, Value = V>>(records: &[T], extractor: &mut E) -> Self {
        let len = records.len().min(KEY_SAMPLE_LEN);
        let mut keys = [V::from_usize(0); KEY_SAMPLE_LEN];
        for (s, slot) in keys[..len].iter_mut().enumerate() {
            *slot = extractor.key(&records[sample_index(records.len(), s)]);
        }
        keys[..len].sort_unstable();
        Self { keys, len }
    }
    fn mode(&self) -> Option<V> {
        self.keys[..self.len]
            .chunk_by(|a, b| a == b)
            .max_by_key(|r| r.len())
            .filter(|r| r.len() * 4 >= self.len)
            .map(|r| r[0])
    }
    fn occupancy(&self, mask: V) -> usize {
        self.keys[..self.len]
            .chunk_by(|a, b| (*a & mask) == (*b & mask))
            .count()
    }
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
    let mut w = init.min(top).max(1);
    while w < top && w + 2 <= max_r {
        let mask = Digit::new(top - w, w).mask::<V>();
        if (1usize << w) <= 4 * sample.len && sample.occupancy(mask) * 4 >= 1usize << w {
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
enum NodePlan<V> {
    Equal(V),
    Runs { boundary: usize, set: bool },
    Digit(Digit),
}

fn complete_split<V>(varying: u128) -> Option<NodePlan<V>> {
    let low = varying.trailing_zeros() as usize;
    let span = bit_len(varying) - low;
    (span <= SPLIT_BITS).then_some(NodePlan::Digit(Digit::new(low, span)))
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

#[derive(Clone, Copy)]
enum SplitKind<V> {
    Equal(Rank<V>),
    Digit(Digit, V),
}

#[derive(Clone, Copy)]
struct Split<V> {
    radix: usize,
    candidate: u128,
    finished: Option<usize>,
    kind: SplitKind<V>,
}

#[derive(Clone)]
struct ClassifySplit<E, V>(E, SplitKind<V>);

impl<T, E: Extract<T>> block::Classify<T> for ClassifySplit<E, E::Value> {
    #[inline]
    fn bucket(&mut self, r: &T) -> usize {
        let k = self.0.key(r);
        match self.1 {
            SplitKind::Equal(rank) => rank.bucket(k),
            SplitKind::Digit(_, sh) => (k >> sh).to_usize(),
        }
    }
}

impl<V: Unsigned> NodePlan<V> {
    fn into_split(self, varying: u128) -> Result<Split<V>, (usize, bool)> {
        let mk = |radix, candidate, finished, kind| Split {
            radix,
            candidate,
            finished,
            kind,
        };
        Ok(match self {
            Self::Runs { boundary, set } => return Err((boundary, set)),
            Self::Equal(eq) => {
                let r = Rank::new(eq, varying);
                let cand = varying & !(1 << (bit_len(varying) - 1));
                mk(2, cand, Some(r.equal_bucket()), SplitKind::Equal(r))
            }
            Self::Digit(d) => mk(
                d.width,
                varying & !d.mask::<V>().to_u128(),
                None,
                SplitKind::Digit(d, V::from_usize(d.shift)),
            ),
        })
    }
}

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
    if req < records.len() && records.len() > tile_len && finish_cut(records, req, &mut ext) {
        return;
    }
    if let Some(varying) = prepare_slice::<true, _, _>(records, E::KEY_MASK, &mut ext, tile_len) {
        Sorter(&mut Workspace::new(), &mut ext, tile_len).sort_node(records, varying, req);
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
    resolve_varying(records, sampled, cand, ext)
}

#[inline(always)]
fn resolve_varying<T, E: Extract<T>>(
    records: &[T],
    sampled: Order,
    cand: u128,
    ext: &mut E,
) -> Option<u128> {
    if sampled == Order::Ascending {
        return None;
    }
    let varying = order::scan_varying_bits(records, cand, ext);
    (varying != 0 && (sampled != Order::Flat || confirm_order(records, ext) != Order::Ascending))
        .then_some(varying)
}

fn insertion_probe<T, E: Extract<T>>(records: &mut [T], ext: &mut E, tile_len: usize) -> bool {
    if records.len() <= insertion_limit::<T>().min(tile_len) {
        order::finish_insertion(records, ext);
        return true;
    }
    records.len() <= tile_len && order::insertion_sort(records, records.len() / 4, ext).is_some()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Ascending,
    Flat,
    Unsorted,
}

#[inline(always)]
fn sample_order_pairs<T, E: Extract<T>>(records: &[T], ext: &mut E) -> Option<Order> {
    if records.len() < 8192 {
        return None;
    }
    let (stride, mut flat) = ((records.len() / 4096).max(128), true);
    for idx in (stride..records.len()).step_by(stride) {
        // SAFETY: `1 <= stride <= idx < records.len()`.
        let b = ext.key(unsafe { records.get_unchecked(idx - 1) });
        // SAFETY: `idx < records.len()`.
        let a = ext.key(unsafe { records.get_unchecked(idx) });
        if b > a {
            return Some(Order::Unsorted);
        }
        flat &= b == a;
    }
    flat.then_some(Order::Flat)
}

#[inline(never)]
fn probe_order<T, E: Extract<T>>(records: &[T], ext: &mut E) -> Order {
    sample_order_pairs(records, ext).unwrap_or_else(|| confirm_order(records, ext))
}

fn confirm_order<T, E: Extract<T>>(records: &[T], ext: &mut E) -> Order {
    let first = ext.key(&records[0]);
    let mut tail = records[1..].iter();
    let Some(cur) = tail.next().map(|r| ext.key(r)) else {
        return Order::Ascending;
    };
    if first > cur {
        return Order::Unsorted;
    }
    if first == cur
        && let Some((last, mid)) = tail.as_slice().split_last()
        && cur == ext.key(last)
    {
        return if order::confirm_equal(mid, ext, cur) {
            Order::Ascending
        } else {
            Order::Unsorted
        };
    }
    if order::confirm_ascending(tail.as_slice(), ext, cur) {
        Order::Ascending
    } else {
        Order::Unsorted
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
        let low = varying.trailing_zeros() as usize;
        if req == ALL && key::try_count_window::<T, E>(records, low, bit_len(varying) - low, false)
        {
            return;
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
            Err((mut boundary, set)) => {
                if set {
                    records.rotate_left(boundary);
                    boundary = records.len() - boundary;
                }
                let (cand, len) = (varying & !(1 << (bit_len(varying) - 1)), records.len());
                if let Some(c) = project(req, 0..boundary) {
                    self.sort_child(&mut records[..boundary], cand, c);
                }
                if let Some(c) = project(req, boundary..len) {
                    self.sort_child(&mut records[boundary..], cand, c);
                }
                return;
            }
            Ok(s) => s,
        };
        if let SplitKind::Digit(d, _) = split.kind
            && split.candidate == 0
            && key::try_count_window::<T, E>(records, d.shift, d.width, false)
        {
            return;
        }
        let (tile, tile_len, cls) = (
            &mut self.0.tile,
            self.2,
            ClassifySplit(&mut *self.1, split.kind),
        );
        let ends = block::partition(
            records,
            split.radix,
            cls,
            &mut self.0.block,
            &mut |b, r, ch, c| {
                if ch.len() <= tile_len && split.finished != Some(b) && project(req, r).is_some() {
                    tile.finish_child(ch, split.candidate, c.0);
                }
            },
        );
        let mut start = 0;
        for (bucket, &end) in ends.iter().enumerate() {
            if end - start > self.2
                && split.finished != Some(bucket)
                && let Some(child) = project(req, start..end)
            {
                self.sort_child(&mut records[start..end], split.candidate, child);
            }
            start = end;
        }
    }
}

pub(super) struct Prefix {
    pub(super) bits: usize,
    pub(super) mask: usize,
    shift: usize,
    pub(super) top: u128,
    pub(super) rem: u128,
}

impl Prefix {
    pub(super) fn new(len: usize, varying: u128) -> Self {
        let bits = bit_len((len - 1) as u128);
        let spare = usize::BITS as usize - bits;
        let mask = usize::MAX >> spare;
        if varying == 0 {
            return Self {
                bits,
                mask,
                shift: 0,
                top: 0,
                rem: 0,
            };
        }
        let top = bit_len(varying);
        let shift = top - (top - varying.trailing_zeros() as usize).min(spare);
        Self {
            bits,
            mask,
            shift,
            top: varying >> shift,
            rem: varying & ((1u128 << shift) - 1),
        }
    }
    #[inline(always)]
    pub(super) fn pack(&self, key: u128, idx: usize) -> usize {
        if self.top == 0 {
            idx
        } else {
            (((key >> self.shift) & self.top) as usize) << self.bits | idx
        }
    }
}

pub(crate) fn argsort<T, E: Extract<T>>(values: &[T], mut ext: E) -> Vec<usize> {
    let len = values.len();
    if len < 2 {
        return (0..len).collect();
    }
    let tile_len = tile_capacity::<usize>(TILE_BYTES);
    let sampled = probe_order(values, &mut ext);
    let Some(varying) = resolve_varying(values, sampled, E::KEY_MASK, &mut ext) else {
        return (0..len).collect();
    };
    if len <= tile_len {
        let mut out: Vec<usize> = (0..len).collect();
        let mut idx = Indexed(values, ext);
        if sampled != Order::Unsorted || !insertion_probe(&mut out, &mut idx, tile_len) {
            Workspace::new().tile.sort(&mut out, varying, &mut idx);
        }
        return out;
    }
    let p = Prefix::new(len, varying);
    let mut words: Vec<usize> = values
        .iter()
        .enumerate()
        .map(|(i, r)| p.pack(ext.key(r).to_u128(), i))
        .collect();
    let mut ws = Workspace::new();
    Sorter(&mut ws, &mut PrefixWords(p.bits), tile_len).sort_node(&mut words, p.top, ALL);
    if p.rem == 0 {
        words.iter_mut().for_each(|w| *w &= p.mask);
        return words;
    }
    let mut idx = Indexed(values, ext);
    for ties in words.chunk_by_mut(|a, b| *a >> p.bits == *b >> p.bits) {
        ties.iter_mut().for_each(|w| *w &= p.mask);
        Sorter(&mut ws, &mut idx, tile_len).sort_child(ties, p.rem, ALL);
    }
    words
}

pub(crate) fn order_by_cached_indices<T, V: Unsigned>(values: &mut [T], keys: Vec<V>) {
    let mut indices = argsort(&keys, Direct);
    drop(keys);
    let (len, base) = (values.len(), values.as_mut_ptr());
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

fn finish_cut<T, E: Extract<T>>(records: &mut [T], rank: usize, ext: &mut E) -> bool {
    const LIMIT: usize = 64;
    let (pivot, len) = (ext.key(&records[rank]), records.len());
    let mask = E::Value::from_u128(E::KEY_MASK);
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
    match (hi, lo) {
        (None, None) => true,
        (None, Some(end)) if rank == 0 => place_extreme(&mut records[..=end], false, pivot, ext),
        (Some(start), None) if rank == len - 1 => {
            place_extreme(&mut records[start..], true, pivot, ext)
        }
        (Some(start), None) => {
            let (mut need, cap, mut holes) =
                (rank + 1 - start, LIMIT.min(len - rank - 1), Vec::new());
            for i in start..len {
                if ext.key(&records[i]) <= pivot {
                    need -= 1;
                    if need == 0 {
                        let (h, base) = (holes.len(), records.as_mut_ptr());
                        let mut saved = Vec::<MaybeUninit<T>>::with_capacity(h);
                        let sp = saved.as_mut_ptr().cast::<T>();
                        // SAFETY: stashes `h` ascending outliers in `start..=i` (`i == rank + h`) and shifts
                        // inter-hole runs left into `start..=rank`, placing outliers in `rank + 1..=i`.
                        unsafe {
                            for (k, &p) in holes.iter().enumerate() {
                                core::ptr::copy_nonoverlapping(base.add(p), sp.add(k), 1);
                                let next = holes.get(k + 1).copied().unwrap_or(i + 1);
                                if p + 1 < next {
                                    core::ptr::copy(base.add(p + 1), base.add(p - k), next - p - 1);
                                }
                            }
                            core::ptr::copy_nonoverlapping(sp, base.add(rank + 1), h);
                        }
                        return true;
                    }
                } else if holes.len() == cap {
                    return false;
                } else {
                    holes.push(i);
                }
            }
            false
        }
        (None, Some(end)) => {
            let (mut need, cap, mut holes) = (end + 1 - rank, LIMIT.min(rank), Vec::new());
            for i in (0..=end).rev() {
                if ext.key(&records[i]) >= pivot {
                    need -= 1;
                    if need == 0 {
                        let (h, base) = (holes.len(), records.as_mut_ptr());
                        let mut saved = Vec::<MaybeUninit<T>>::with_capacity(h);
                        let sp = saved.as_mut_ptr().cast::<T>();
                        // SAFETY: stashes `h` descending outliers in `i..=end` (`i == rank - h`) in ascending
                        // order and shifts inter-hole runs right into `rank..=end`, placing outliers in `i..rank`.
                        unsafe {
                            for (rk, &p) in holes.iter().enumerate() {
                                core::ptr::copy_nonoverlapping(base.add(p), sp.add(h - 1 - rk), 1);
                                let prev = holes.get(rk + 1).map_or(i, |&q| q + 1);
                                if prev < p {
                                    core::ptr::copy(
                                        base.add(prev),
                                        base.add(prev + rk + 1),
                                        p - prev,
                                    );
                                }
                            }
                            core::ptr::copy_nonoverlapping(sp, base.add(i), h);
                        }
                        return true;
                    }
                } else if holes.len() == cap {
                    return false;
                } else {
                    holes.push(i);
                }
            }
            false
        }
        _ => false,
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
