// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2025, 2026 Robert Clausecker <clausecker@zib.de>
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are
// met:
//
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
//
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
// IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
// TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
// PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
// HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
// SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
// TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
// PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
// LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
// NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
// SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//

//! Stable block partition adapted from Robert Clausecker's `radixsort_permuted.c`.

use crate::engine::trace::{self, Event};
#[cfg(test)]
use crate::engine::unwind;
use alloc::vec::Vec;
use core::{
    cell::UnsafeCell, marker::PhantomData, mem::MaybeUninit, ops::DerefMut, ops::Range, ptr,
};
#[cfg(feature = "rayon")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) const MAX_RADIX_BITS: usize = 12;
pub(crate) const MAX_PASS_BLOCKS: usize = 32 * 1024;
const BLOCK_BYTES_FLOOR: usize = 1024;
const BLOCK_SCALE: usize = 3;
const BLOCK_RECORDS_FLOOR: usize = 32;
const MAX_SCRATCH_FLOOR_BLOCKS: usize = 4 * (1 << 8);
const FREE: u32 = u32::MAX;
const FINAL: u32 = u32::MAX - 1;

#[cfg(all(test, feature = "rayon"))]
mod finish_tests;
#[cfg(all(test, feature = "rayon"))]
mod parallel_tests;

/// # Safety
///
/// `acquire`/`try_acquire` must grant exclusive access to the cell's value.
unsafe trait SyncMode {
    const LOCAL_CACHES: bool;
    type Cell<V>;
    fn new<V>(v: V) -> Self::Cell<V>;
    fn acquire<V>(c: &Self::Cell<V>) -> impl DerefMut<Target = V>;
    fn try_acquire<V>(c: &Self::Cell<V>) -> Option<impl DerefMut<Target = V>>;
    fn exclusive<V>(c: &mut Self::Cell<V>) -> &mut V;
}

struct Serial;
// SAFETY: `UnsafeCell` is `!Sync`; `finish` borrows `free[0]` and at most two distinct `owners` cells.
unsafe impl SyncMode for Serial {
    const LOCAL_CACHES: bool = false;
    type Cell<V> = UnsafeCell<V>;
    #[inline(always)]
    fn new<V>(v: V) -> Self::Cell<V> {
        UnsafeCell::new(v)
    }
    #[inline(always)]
    fn acquire<V>(c: &Self::Cell<V>) -> impl DerefMut<Target = V> {
        // SAFETY: single-threaded disjoint borrows.
        unsafe { &mut *c.get() }
    }
    #[inline(always)]
    fn try_acquire<V>(c: &Self::Cell<V>) -> Option<impl DerefMut<Target = V>> {
        // SAFETY: single-threaded disjoint borrows.
        Some(unsafe { &mut *c.get() })
    }
    #[inline(always)]
    fn exclusive<V>(c: &mut Self::Cell<V>) -> &mut V {
        c.get_mut()
    }
}

#[cfg(feature = "rayon")]
struct Parallel;
#[cfg(feature = "rayon")]
// SAFETY: `Mutex` enforces exclusive access even across poisoned unwinds.
unsafe impl SyncMode for Parallel {
    const LOCAL_CACHES: bool = true;
    type Cell<V> = Mutex<V>;
    fn new<V>(v: V) -> Self::Cell<V> {
        Mutex::new(v)
    }
    fn acquire<V>(c: &Self::Cell<V>) -> impl DerefMut<Target = V> {
        c.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn try_acquire<V>(c: &Self::Cell<V>) -> Option<impl DerefMut<Target = V>> {
        match c.try_lock() {
            Ok(g) => Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }
    fn exclusive<V>(c: &mut Self::Cell<V>) -> &mut V {
        c.get_mut().unwrap_or_else(|e| e.into_inner())
    }
}

const fn descriptor_bytes<M: SyncMode>() -> usize {
    2 * size_of::<u32>() + size_of::<M::Cell<u32>>() + size_of::<Source>()
}

#[inline]
pub(crate) fn block_floors(record_bytes: usize) -> usize {
    (BLOCK_BYTES_FLOOR / record_bytes.max(1)).max(BLOCK_RECORDS_FLOOR)
}

#[inline]
pub(crate) fn max_block_size(record_bytes: usize, local_buckets: usize) -> usize {
    block_floors(record_bytes)
        .saturating_mul((MAX_SCRATCH_FLOOR_BLOCKS / (2 * local_buckets).max(1)).max(1))
        .max(1)
}

#[inline]
pub(crate) fn max_pass_records(record_bytes: usize, local_buckets: usize, shards: usize) -> usize {
    max_block_size(record_bytes, local_buckets)
        .saturating_mul(MAX_PASS_BLOCKS)
        .saturating_mul(shards.max(1))
}

fn block_size<M: SyncMode>(
    len: usize,
    record_bytes: usize,
    shards: usize,
    local_buckets: usize,
) -> usize {
    let num = (descriptor_bytes::<M>() as u128).saturating_mul(len as u128);
    let den = (2 * shards.saturating_mul(local_buckets) as u128)
        .saturating_mul(record_bytes.max(1) as u128)
        .max(1);
    let root = (num / den).isqrt();
    let balanced = (root + u128::from(root * root * den < num)) as usize;
    let pass_floor = len.div_ceil(MAX_PASS_BLOCKS.saturating_mul(shards.max(1)));
    balanced
        .saturating_mul(BLOCK_SCALE)
        .max(block_floors(record_bytes).max(pass_floor))
        .min(max_block_size(record_bytes, local_buckets))
        .max(1)
}

#[cfg(test)]
fn balanced_block_size_integer(len: usize, record_bytes: usize, radix: usize) -> usize {
    let num = descriptor_bytes::<Serial>() as u128 * len as u128;
    let den = 2 * (1u128 << radix) * record_bytes as u128;
    let b = (num / den).isqrt();
    (b + u128::from(b * b * den < num)) as usize
}

type Visit<'cb, 'r, T> = &'cb mut dyn FnMut(usize, Range<usize>, &'r mut [T]);
type ClassifierVisit<'cb, 'r, T, C> = &'cb mut dyn FnMut(usize, Range<usize>, &'r mut [T], &mut C);
#[cfg(feature = "rayon")]
pub(super) type BucketVisit<'cb, 'r, T> = &'cb (dyn Fn(usize, Range<usize>, &'r mut [T]) + Sync);

pub(crate) trait Classify<T> {
    fn bucket(&mut self, record: &T) -> usize;
}

impl<T, F: FnMut(&T) -> usize> Classify<T> for F {
    #[inline]
    fn bucket(&mut self, record: &T) -> usize {
        self(record)
    }
}

pub(crate) fn partition<'r, T, C: Classify<T>>(
    records: &'r mut [T],
    radix: usize,
    classifier: C,
    buffers: &mut Buffers<T>,
    visit: ClassifierVisit<'_, 'r, T, C>,
) -> Vec<usize> {
    if records.len() < 2 || size_of::<T>() == 0 {
        return Vec::new();
    }
    assert!((1..=MAX_RADIX_BITS).contains(&radix));
    let buckets = 1 << radix;
    let cap = max_pass_records(size_of::<T>(), buckets, 1);
    if records.len() > cap {
        return partition_chunks(records, radix, cap, classifier, buffers, visit);
    }
    let size = block_size::<Serial>(records.len(), size_of::<T>(), 1, buckets);
    partition_in_blocks(records, radix, size, classifier, buffers, visit)
}

#[cfg(feature = "rayon")]
pub(crate) fn partition_parallel<'r, T: Send, C: Classify<T> + Clone + Send>(
    records: &'r mut [T],
    radix: usize,
    cls: C,
    buffers: &mut Buffers<T>,
    shards: usize,
    visit: BucketVisit<'_, 'r, T>,
) -> Vec<usize> {
    assert!((1..=MAX_RADIX_BITS).contains(&radix) && size_of::<T>() != 0 && records.len() >= 2);
    let (shards, buckets) = (shards.clamp(1, records.len()), 1 << radix);
    let size = block_size::<Parallel>(records.len(), size_of::<T>(), shards, buckets);
    if shards.min((records.len() / size).max(1)) == 1
        || records.len() > max_pass_records(size_of::<T>(), buckets, shards)
    {
        return partition(records, radix, cls, buffers, &mut |b, r, c, _| {
            visit(b, r, c)
        });
    }
    partition_sharded::<true, _, _>(records, radix, cls, buffers, shards, size, Some(visit))
}

#[cfg(feature = "rayon")]
pub(crate) fn partition_sharded<
    'r,
    const PARALLEL: bool,
    T: Send,
    C: Classify<T> + Clone + Send,
>(
    records: &'r mut [T],
    radix: usize,
    classifier: C,
    buffers: &mut Buffers<T>,
    shards: usize,
    size: usize,
    visit: Option<BucketVisit<'_, 'r, T>>,
) -> Vec<usize> {
    use rayon::prelude::*;
    assert!((1..=MAX_RADIX_BITS).contains(&radix) && size_of::<T>() != 0 && records.len() >= 2);
    let (input, input_len, full) = (records.as_mut_ptr(), records.len(), records.len() / size);
    let shards = shards.clamp(1, input_len).min(full.max(1));
    let mut locals: Vec<_> = (1..shards).map(|_| Buffers::new()).collect();
    let (mut tasks, mut first) = (Vec::with_capacity(shards), 0);
    for (i, buf) in core::iter::once(buffers).chain(&mut locals).enumerate() {
        let blocks = full / shards + usize::from(i < full % shards);
        let len = if i + 1 == shards {
            input_len - first * size
        } else {
            blocks * size
        };
        // SAFETY: disjoint consecutive block-aligned subranges derived from `input`.
        let part = unsafe { core::slice::from_raw_parts_mut(input.add(first * size), len) };
        tasks.push((
            Partition::new(part, 1 << radix, size, buf),
            classifier.clone(),
        ));
        first += blocks;
    }
    fn run<'a, 'w, T, C: Classify<T>>(
        (mut p, c): (Partition<'a, 'w, T>, C),
    ) -> Partition<'a, 'w, T> {
        let _ = p.step(c);
        p
    }
    let mut parts: Vec<_> = if PARALLEL {
        tasks.into_par_iter().map(run).collect()
    } else {
        tasks.into_iter().map(run).collect()
    };
    // SAFETY: completed shards cover `0..input_len` in order from `input`.
    let mut c = unsafe { build_completion::<T, Parallel>(input, input_len, &mut parts) };
    if PARALLEL {
        c.buckets
            .par_iter_mut()
            .for_each(|b| b.finish(&c.storage, visit));
    } else {
        c.buckets
            .iter_mut()
            .for_each(|b| b.finish(&c.storage, visit));
    }
    c.buckets.iter().map(|b| b.band.end).collect()
}

fn rotate_buckets<T>(slice: &mut [T], a: &[usize], b: &[usize], lo: usize, hi: usize) {
    if hi - lo <= 1 {
        return;
    }
    let mid = lo + (hi - lo) / 2;
    let (a0, b0) = if lo == 0 {
        (0, 0)
    } else {
        (a[lo - 1], b[lo - 1])
    };
    let (a_lo, a_hi, b_lo) = (a[mid - 1] - a0, a[hi - 1] - a[mid - 1], b[mid - 1] - b0);
    if a_hi > 0 && b_lo > 0 {
        slice[a_lo..a_lo + a_hi + b_lo].rotate_left(a_hi);
    }
    let (left, right) = slice.split_at_mut(a_lo + b_lo);
    rotate_buckets(left, a, b, lo, mid);
    rotate_buckets(right, a, b, mid, hi);
}

fn run_oversize<T, C: Classify<T>>(
    records: &mut [T],
    cap: usize,
    buckets: usize,
    depth: u32,
    cls: &mut C,
    buffers: &mut Buffers<T>,
) -> Vec<usize> {
    if records.len() <= cap {
        if records.len() < 2 {
            let b = cls.bucket(&records[0]) & (buckets - 1);
            return (0..buckets).map(|i| usize::from(i >= b)).collect();
        }
        let size = block_size::<Serial>(records.len(), size_of::<T>(), 1, buckets);
        let mut sorter = Partition::new(records, buckets, size, buffers);
        let _ = sorter.step(|r: &T| cls.bucket(r));
        return complete_serial(&mut sorter, None);
    }
    let nd = depth.saturating_sub(1);
    let mut mid = if depth > 0 { records.len() / 2 } else { cap };
    let mut ends = run_oversize(&mut records[..mid], cap, buckets, nd, cls, buffers);
    while mid < records.len() {
        let step = if depth > 0 {
            records.len() - mid
        } else {
            (records.len() - mid).min(cap)
        };
        let sub = &mut records[mid..mid + step];
        let next = run_oversize(sub, cap, buckets, nd, cls, buffers);
        rotate_buckets(&mut records[..mid + step], &ends, &next, 0, buckets);
        ends.iter_mut().zip(&next).for_each(|(l, &r)| *l += r);
        mid += step;
    }
    ends
}

#[cold]
#[inline(never)]
fn partition_chunks<'r, T, C: Classify<T>>(
    records: &'r mut [T],
    radix: usize,
    chunk_cap: usize,
    mut classifier: C,
    buffers: &mut Buffers<T>,
    visit: ClassifierVisit<'_, 'r, T, C>,
) -> Vec<usize> {
    let ends = run_oversize(records, chunk_cap, 1 << radix, 15, &mut classifier, buffers);
    let (mut rest, mut start) = (records, 0);
    for (bucket, &end) in ends.iter().enumerate() {
        let (band, tail) = rest.split_at_mut(end - start);
        rest = tail;
        if !band.is_empty() {
            visit(bucket, start..end, band, &mut classifier);
        }
        start = end;
    }
    ends
}

pub(crate) fn partition_in_blocks<'r, T, C: Classify<T>>(
    records: &'r mut [T],
    radix: usize,
    block_size: usize,
    cls: C,
    buffers: &mut Buffers<T>,
    visit: ClassifierVisit<'_, 'r, T, C>,
) -> Vec<usize> {
    assert!((1..=MAX_RADIX_BITS).contains(&radix));
    let mut sorter = Partition::new(records, 1 << radix, block_size, buffers);
    let mut cls = sorter.step(cls);
    complete_serial(&mut sorter, Some(&mut |b, r, c| visit(b, r, c, &mut cls)))
}

struct ScatterPos(usize, usize);

struct Refill<'a, T> {
    input: *mut T,
    block_size: usize,
    scratch_blocks: usize,
    full_blocks: usize,
    pos: &'a mut ScatterPos,
    links: &'a mut [u32],
    wp: &'a mut [u32],
}

impl<T> Refill<'_, T> {
    #[cold]
    #[inline(never)]
    fn next_block(&mut self, bucket: usize) -> BucketWriter<T> {
        assert!(self.pos.1 < self.full_blocks);
        let physical = self.scratch_blocks + self.pos.1;
        // SAFETY: recycled input block `pos.output < full_blocks` was already read in full.
        let out = unsafe { self.input.add(self.pos.1 * self.block_size) };
        self.links[self.wp[bucket] as usize] = physical as u32;
        self.wp[bucket] = physical as u32;
        self.pos.1 += 1;
        trace::emit(|| Event::Writer { bucket, physical });
        BucketWriter {
            next: out,
            // SAFETY: recycled full input block holds `block_size` records.
            end: unsafe { out.add(self.block_size) },
        }
    }
}

struct BucketWriter<T> {
    next: *mut T,
    end: *mut T,
}
// SAFETY: raw cursors are used exclusively by the owning partition.
unsafe impl<T: Send> Send for BucketWriter<T> {}

pub(crate) struct Buffers<T> {
    scratch: Vec<MaybeUninit<T>>,
    block_links: Vec<u32>,
    writers: Vec<BucketWriter<T>>,
    writer_physical: Vec<u32>,
}

impl<T> Buffers<T> {
    pub(crate) fn new() -> Self {
        Self {
            scratch: Vec::new(),
            block_links: Vec::new(),
            writers: Vec::new(),
            writer_physical: Vec::new(),
        }
    }
}

struct Partition<'a, 'w, T> {
    buffers: &'w mut Buffers<T>,
    input: *mut T,
    input_len: usize,
    block_size: usize,
    scratch_blocks: usize,
    block_count: usize,
    bucket_count: usize,
    pos: ScatterPos,
    owns_recovery: bool,
    input_borrow: PhantomData<&'a mut [T]>,
}
// SAFETY: exclusively owns its slice and scratch buffers.
unsafe impl<T: Send> Send for Partition<'_, '_, T> {}

impl<'a, 'w, T> Partition<'a, 'w, T> {
    fn new(
        input: &'a mut [T],
        bucket_count: usize,
        block_size: usize,
        buffers: &'w mut Buffers<T>,
    ) -> Self {
        assert!(bucket_count.is_power_of_two());
        let (scratch_blocks, full_blocks) = (2 * bucket_count, input.len() / block_size);
        let block_count = full_blocks
            .checked_add(scratch_blocks)
            .expect("block overflow");
        assert!(block_count < FINAL as usize);
        let scratch_len = scratch_blocks
            .checked_mul(block_size)
            .expect("scratch overflow");
        if buffers.scratch.len() < scratch_len {
            buffers
                .scratch
                .reserve_exact(scratch_len - buffers.scratch.len());
            // SAFETY: `MaybeUninit<T>` requires no element initialization.
            unsafe { buffers.scratch.set_len(scratch_len) };
        }
        buffers.block_links.clear();
        buffers.block_links.reserve_exact(block_count);
        buffers.block_links.resize(block_count, 0);
        trace::emit(|| Event::Begin {
            len: input.len(),
            block_size,
            buckets: bucket_count,
            scratch_blocks,
        });
        Self {
            buffers,
            input: input.as_mut_ptr(),
            input_len: input.len(),
            block_size,
            scratch_blocks,
            block_count,
            bucket_count,
            pos: ScatterPos(0, 0),
            owns_recovery: false,
            input_borrow: PhantomData,
        }
    }

    fn step<C: Classify<T>>(&mut self, classifier: C) -> C {
        assert!(!self.owns_recovery);
        self.buffers.writers.clear();
        self.buffers.writers.reserve_exact(self.bucket_count);
        self.buffers.writer_physical.clear();
        self.buffers
            .writer_physical
            .reserve_exact(self.bucket_count);
        let base = self.buffers.scratch.as_mut_ptr().cast::<T>();
        for physical in 0..self.bucket_count {
            // SAFETY: `physical < bucket_count < scratch_blocks`; each scratch block holds `block_size` records.
            let (next, end) = unsafe {
                let out = base.add(physical * self.block_size);
                (out, out.add(self.block_size))
            };
            self.buffers.writers.push(BucketWriter { next, end });
            self.buffers.writer_physical.push(physical as u32);
            trace::emit(|| Event::Writer {
                bucket: physical,
                physical,
            });
        }
        self.owns_recovery = true;
        self.scatter(0, classifier, C::bucket)
    }

    fn bucket_blocks(&self, bucket: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        let w = &self.buffers.writers[bucket];
        let last = self.buffers.writer_physical[bucket] as usize;
        // SAFETY: `w.next` and `w.end` delimit the same reserved block.
        let tail_len = self.block_size - unsafe { w.end.offset_from(w.next) as usize };
        core::iter::successors(Some(bucket), move |&p| {
            (p != last).then(|| self.buffers.block_links[p] as usize)
        })
        .map(move |p| (p, if p == last { tail_len } else { self.block_size }))
    }

    #[inline(never)]
    fn scatter<C, F: FnMut(&mut C, &T) -> usize>(
        &mut self,
        mut begin: usize,
        mut state: C,
        mut classify: F,
    ) -> C {
        let (input_ptr, input_len, block_size) = (self.input, self.input_len, self.block_size);
        let buckets = self.buffers.writers.as_mut_slice();
        let mut refill = Refill {
            input: input_ptr,
            block_size,
            scratch_blocks: self.scratch_blocks,
            full_blocks: self.block_count - self.scratch_blocks,
            pos: &mut self.pos,
            links: self.buffers.block_links.as_mut_slice(),
            wp: self.buffers.writer_physical.as_mut_slice(),
        };
        let mask = buckets.len() - 1;
        while refill.pos.0 * block_size < input_len {
            let begin_rec = refill.pos.0 * block_size;
            // SAFETY: unread input block within `0..input_len`.
            let source = unsafe { input_ptr.add(begin_rec) };
            let length = block_size.min(input_len - begin_rec);
            let mut write = |offset: usize| {
                // SAFETY: `offset < length` is an initialized unread record.
                let b = classify(&mut state, unsafe { &*source.add(offset) }) & mask;
                // SAFETY: `b <= mask < buckets.len()`.
                let bucket = unsafe { buckets.get_unchecked_mut(b) };
                let (next, end) = (bucket.next, bucket.end);
                // SAFETY: `next` points to an unused slot in the reserved output block.
                let next = unsafe {
                    ptr::copy(source.add(offset), next, 1);
                    next.add(1)
                };
                bucket.next = next;
                trace::emit(|| Event::Scatter {
                    input: begin_rec + offset,
                    bucket: b,
                    physical: refill.wp[b] as usize,
                    // SAFETY: `next` and `end` delimit the same block.
                    slot: block_size - unsafe { end.offset_from(next) } as usize - 1,
                });
                if next == end {
                    *bucket = refill.next_block(b);
                }
            };
            let group = (4 * size_of::<usize>() / size_of::<T>().max(1)).clamp(1, 4);
            let complete = begin + (length - begin) / group * group;
            for start in (begin..complete).step_by(group) {
                for off in 0..group {
                    write(start + off);
                }
            }
            for off in complete..length {
                write(off);
            }
            refill.pos.0 += 1;
            begin = 0;
        }
        state
    }
}

impl<T> Drop for Partition<'_, '_, T> {
    fn drop(&mut self) {
        if self.owns_recovery {
            if self.pos.0 * self.block_size < self.input_len {
                // SAFETY: `next` and `end` belong to the same block.
                let held: usize = self
                    .buffers
                    .writers
                    .iter()
                    .map(|b| self.block_size - unsafe { b.end.offset_from(b.next) as usize })
                    .sum();
                self.scatter(
                    self.pos.1 * self.block_size + held - self.pos.0 * self.block_size,
                    (),
                    |_, _| 0,
                );
            }
            complete_serial(self, None);
        }
    }
}

struct Source {
    location: AtomicU32,
    len: u32,
}

struct Bucket {
    cache: usize,
    pending_sources: Range<usize>,
    band: Range<usize>,
}

struct Completion<T, M: SyncMode> {
    storage: Storage<T, M>,
    buckets: Vec<Bucket>,
}

impl<T, M: SyncMode> Drop for Completion<T, M> {
    fn drop(&mut self) {
        for b in &mut self.buckets {
            b.finish::<T, M, fn(usize, Range<usize>, &mut [T])>(&self.storage, None);
        }
    }
}

struct Storage<T, M: SyncMode> {
    scratch_bases: Vec<*mut T>,
    local_scratch_shift: u32,
    input: *mut T,
    scratch_blocks: usize,
    block_size: usize,
    owners: Vec<M::Cell<u32>>,
    sources: Vec<Source>,
    free: Vec<M::Cell<Vec<u32>>>,
}

// SAFETY: owner locks protect source relocation; final writes target disjoint bands.
unsafe impl<T: Send, M: SyncMode> Sync for Storage<T, M>
where
    M::Cell<u32>: Sync,
    M::Cell<Vec<u32>>: Sync,
{
}

impl<T, M: SyncMode> Storage<T, M> {
    #[inline(always)]
    fn address(&self, physical: usize) -> *mut T {
        // SAFETY: `physical < owners.len()` addresses live scratch or input.
        unsafe {
            if physical < self.scratch_blocks {
                let sh = self.local_scratch_shift;
                (*self.scratch_bases.get_unchecked(physical >> sh))
                    .add((physical & ((1usize << sh) - 1)) * self.block_size)
            } else {
                self.input
                    .add((physical - self.scratch_blocks) * self.block_size)
            }
        }
    }

    fn take_free(&self, current: usize, local: &mut Vec<u32>) -> usize {
        if let Some(p) = local.pop() {
            return p as usize;
        }
        let buckets = self.free.len() - 1;
        assert!(buckets > 0);
        loop {
            if let Some(p) = M::acquire(&self.free[buckets]).pop() {
                return p as usize;
            }
            if let Some(p) = (1..buckets).find_map(|off| {
                M::try_acquire(&self.free[(current + off) % buckets]).and_then(|mut f| f.pop())
            }) {
                return p as usize;
            }
            std::thread::yield_now();
        }
    }

    fn protect_band(
        &self,
        band: Range<usize>,
        init: usize,
        local: &mut Vec<u32>,
        cache: usize,
    ) -> bool {
        let (mut skipped, full) = (false, self.owners.len() - self.scratch_blocks);
        for b in (band.start / self.block_size)..((band.end - 1) / self.block_size + 1).min(full) {
            if self.scratch_blocks + b == init {
                skipped = true;
            } else {
                self.protect(self.scratch_blocks + b, local, cache);
            }
        }
        skipped
    }

    fn transfer(&self, logical: usize, start: usize, local: &mut Vec<u32>, cache: usize) -> usize {
        let src = &self.sources[logical];
        let (slen, lid) = (src.len as usize, logical as u32);
        let init = src.location.load(Ordering::Acquire) as usize;
        let skipped = self.protect_band(start..start + slen, init, local, cache);
        loop {
            let physical = src.location.load(Ordering::Acquire) as usize;
            let mut owner = M::acquire(&self.owners[physical]);
            if *owner != lid {
                continue;
            }
            // SAFETY: `[start..start + slen)` fits `input` and overlapping destinations were protected.
            let output = unsafe { self.input.add(start) };
            let (src_ptr, overlapped) = (self.address(physical), skipped && physical == init);
            trace::emit(|| Event::Transfer {
                source: logical,
                physical,
                start,
                overlapped,
            });
            if overlapped {
                // SAFETY: source overlaps only its own final band; `ptr::copy` handles overlap.
                unsafe { ptr::copy(src_ptr, output, slen) };
                *owner = FINAL;
            } else {
                // SAFETY: verified source block is disjoint from `[start..start + slen)`.
                unsafe { ptr::copy_nonoverlapping(src_ptr, output, slen) };
                *owner = FREE;
                local.push(physical as u32);
            }
            return slen;
        }
    }

    fn protect(&self, physical: usize, local: &mut Vec<u32>, cache: usize) {
        loop {
            {
                let mut owner = M::acquire(&self.owners[physical]);
                if *owner >= FINAL {
                    if *owner == FREE {
                        *owner = FINAL;
                        trace::emit(|| Event::Final { physical });
                    }
                    return;
                }
            }
            let free = self.take_free(cache, local);
            if free == physical {
                *M::acquire(&self.owners[physical]) = FINAL;
                trace::emit(|| Event::Final { physical });
                return;
            }
            let (a, b) = (physical.min(free), physical.max(free));
            let (ga, gb) = (M::acquire(&self.owners[a]), M::acquire(&self.owners[b]));
            let (mut owner, mut free_owner) = if physical < free { (ga, gb) } else { (gb, ga) };
            if *free_owner != FREE {
                continue;
            }
            if *owner < FINAL {
                let logical = *owner as usize;
                let len = self.sources[logical].len as usize;
                // SAFETY: `physical` and `free` are locked, distinct, and `free` is unowned.
                unsafe {
                    ptr::copy_nonoverlapping(self.address(physical), self.address(free), len)
                };
                *free_owner = logical as u32;
                self.sources[logical]
                    .location
                    .store(free as u32, Ordering::Release);
                trace::emit(|| Event::Relocate {
                    source: logical,
                    from: physical,
                    to: free,
                });
            } else {
                local.push(free as u32);
                trace::emit(|| Event::Final { physical });
            }
            *owner = FINAL;
            return;
        }
    }
}

impl Bucket {
    fn finish<'r, T: 'r, M: SyncMode, V: FnOnce(usize, Range<usize>, &'r mut [T])>(
        &mut self,
        storage: &Storage<T, M>,
        visit: Option<V>,
    ) {
        if self.pending_sources.is_empty() {
            return;
        }
        let (mut pos, slot) = (self.band.start, self.cache.min(storage.free.len() - 1));
        for logical in self.pending_sources.clone() {
            pos += storage.transfer(
                logical,
                pos,
                &mut M::acquire(&storage.free[slot]),
                self.cache,
            );
        }
        self.pending_sources.start = self.pending_sources.end;
        trace::emit(|| Event::Band {
            bucket: self.cache,
            start: self.band.start,
            len: self.band.len(),
        });
        if let Some(visit) = visit {
            // SAFETY: all sources for this disjoint `band` are retired.
            let s = unsafe {
                core::slice::from_raw_parts_mut(storage.input.add(self.band.start), self.band.len())
            };
            visit(self.cache, self.band.clone(), s);
        }
    }
}

unsafe fn build_completion<T, M: SyncMode>(
    input: *mut T,
    input_len: usize,
    partitions: &mut [Partition<'_, '_, T>],
) -> Completion<T, M> {
    let (block_size, local_scratch) = (partitions[0].block_size, partitions[0].scratch_blocks);
    let bucket_count = partitions[0].buffers.writers.len();
    assert!(block_size <= u32::MAX as usize && local_scratch.is_power_of_two());
    let (scratch_blocks, full_blocks) = (partitions.len() * local_scratch, input_len / block_size);
    let count = scratch_blocks + full_blocks;
    let max_sources = full_blocks + partitions.len() * bucket_count;
    assert!(count < FINAL as usize && max_sources < FINAL as usize);
    let scratch_bases = partitions
        .iter_mut()
        .map(|p| p.buffers.scratch.as_mut_ptr().cast::<T>())
        .collect();
    let (mut owners, mut sources, mut buckets, mut start) = (
        (0..count).map(|_| M::new(FREE)).collect::<Vec<_>>(),
        Vec::with_capacity(max_sources),
        Vec::with_capacity(bucket_count),
        0,
    );
    for bucket in 0..bucket_count {
        let (first_source, mut len) = (sources.len(), 0);
        for (idx, p) in partitions.iter().enumerate() {
            // SAFETY: shard inputs are block-aligned subranges of `input`.
            let first_block = unsafe { p.input.offset_from(input) } as usize / block_size;
            for (local, prefix) in p.bucket_blocks(bucket) {
                if prefix == 0 {
                    continue;
                }
                let physical = if local < local_scratch {
                    idx * local_scratch + local
                } else {
                    scratch_blocks + first_block + local - local_scratch
                };
                *M::exclusive(&mut owners[physical]) = sources.len() as u32;
                trace::emit(|| Event::Source {
                    bucket,
                    physical,
                    len: prefix,
                });
                sources.push(Source {
                    location: AtomicU32::new(physical as u32),
                    len: prefix as u32,
                });
                len += prefix;
            }
        }
        buckets.push(Bucket {
            cache: bucket,
            pending_sources: first_source..sources.len(),
            band: start..start + len,
        });
        start += len;
    }
    assert_eq!(start, input_len);
    let mut reserve = Vec::with_capacity(if M::LOCAL_CACHES {
        count - sources.len()
    } else {
        count
    });
    for (p, o) in owners.iter_mut().enumerate() {
        if *M::exclusive(o) == FREE {
            reserve.push(p as u32);
        }
    }
    let mut free = Vec::with_capacity(if M::LOCAL_CACHES { bucket_count + 1 } else { 1 });
    if M::LOCAL_CACHES {
        free.extend(buckets.iter().map(|b| {
            let l = b.pending_sources.len();
            M::new(Vec::with_capacity(l + usize::from(l != 0)))
        }));
    }
    free.push(M::new(reserve));
    partitions.iter_mut().for_each(|p| p.owns_recovery = false);
    Completion {
        storage: Storage {
            scratch_bases,
            local_scratch_shift: local_scratch.trailing_zeros(),
            input,
            scratch_blocks,
            block_size,
            owners,
            sources,
            free,
        },
        buckets,
    }
}

fn complete_serial<'r, T>(
    partition: &mut Partition<'r, '_, T>,
    mut visit: Option<Visit<'_, 'r, T>>,
) -> Vec<usize> {
    assert!(partition.owns_recovery);
    let (input, len) = (partition.input, partition.input_len);
    // SAFETY: `completion` finishes or drops before `partition` or its scratch ends.
    let mut c =
        unsafe { build_completion::<T, Serial>(input, len, core::slice::from_mut(partition)) };
    c.buckets
        .iter_mut()
        .for_each(|b| b.finish(&c.storage, visit.as_deref_mut()));
    c.buckets.iter().map(|b| b.band.end).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_completion_keeps_non_send_records_and_extractors() {
        use core::cell::Cell;
        use std::rc::Rc;
        let len = 257;
        for panic_at in [None, Some(1), Some(65), Some(len)] {
            let mut records: Vec<_> = (0..len).map(Rc::new).collect();
            let calls = Rc::new(Cell::new(0));
            let count = calls.clone();
            let mut buffers = Buffers::new();
            let result = unwind::catch(|| {
                partition(
                    &mut records,
                    2,
                    move |record: &Rc<usize>| {
                        let call = count.get() + 1;
                        count.set(call);
                        assert_ne!(Some(call), panic_at, "serial classifier panic");
                        **record % 4
                    },
                    &mut buffers,
                    &mut |bucket, _, band, _| {
                        assert!(band.iter().all(|record| **record % 4 == bucket))
                    },
                )
            });
            assert_eq!(result.is_err(), panic_at.is_some());
            assert_eq!(calls.get(), panic_at.unwrap_or(len));
            let mut ids: Vec<_> = records.iter().map(|record| **record).collect();
            if panic_at.is_none() {
                let mut expected: Vec<_> = (0..len).collect();
                expected.sort_by_key(|record| record % 4);
                assert_eq!(ids, expected);
            }
            ids.sort_unstable();
            assert_eq!(ids, (0..len).collect::<Vec<_>>());
            assert!(records.iter().all(|record| Rc::strong_count(record) == 1));
        }
    }

    #[test]
    fn sparse_bands_publish_ledger_ranges() {
        for (len, block_size) in configs() {
            let mut records: Vec<_> = (0..len)
                .map(|id| (if id % 3 == 0 { 5 } else { 1 }, id))
                .collect();
            let mut expected = records.clone();
            expected.sort_by_key(|record| record.0);
            let mut ends = Vec::new();
            let mut end = 0;
            for bucket in 0..8 {
                end += records.iter().filter(|record| record.0 == bucket).count();
                ends.push(end);
            }
            let mut seen = [false; 8];
            let actual_ends = partition_in_blocks(
                &mut records,
                3,
                block_size,
                |record: &(usize, usize)| record.0,
                &mut Buffers::new(),
                &mut |bucket, range, band, _| {
                    let start = if bucket == 0 { 0 } else { ends[bucket - 1] };
                    assert_eq!(range, start..ends[bucket]);
                    assert_eq!(band, &expected[range]);
                    assert!(!band.is_empty());
                    assert!(!core::mem::replace(&mut seen[bucket], true));
                },
            );
            assert_eq!(actual_ends, ends);
            assert_eq!(seen, [false, true, false, false, false, true, false, false]);
            assert_eq!(records, expected);
        }
    }

    #[test]
    fn integer_root_rounds_up() {
        let descriptor = descriptor_bytes::<Serial>();
        let table = [
            (0, 0),
            (1, 1),
            (2, 1),
            (3, 2),
            (7, 2),
            (8, 2),
            (9, 3),
            (199, 10),
            (200, 10),
            (201, 11),
        ];
        for (len, expected) in table {
            assert_eq!(
                balanced_block_size_integer(len, descriptor / 2, 1),
                expected
            );
        }
        assert_eq!(balanced_block_size_integer(20, descriptor * 5, 1), 1);
        assert_eq!(balanced_block_size_integer(21, descriptor * 5, 1), 2);
    }

    fn numbered(len: usize) -> Vec<(u32, u32)> {
        (0..len as u32)
            .map(|id| (id.wrapping_mul(0x9e37_79b9), id))
            .collect()
    }

    fn ids(records: &[(u32, u32)]) -> Vec<u32> {
        let mut ids: Vec<u32> = records.iter().map(|record| record.1).collect();
        ids.sort_unstable();
        ids
    }

    fn scatter_until_panic(len: usize, block_size: usize, at: usize) {
        let mut records = numbered(len);
        let mut expected = records.clone();
        expected.sort_by_key(|record| {
            if (record.1 as usize) + 1 < at {
                record.0 & 3
            } else {
                0
            }
        });
        let mut buffers = Buffers::new();
        let mut calls = 0;
        let panic = unwind::catch(|| {
            let mut sorter = Partition::new(&mut records, 4, block_size, &mut buffers);
            sorter.step(&mut |record: &(u32, u32)| {
                calls += 1;
                if calls == at {
                    std::panic::panic_any(0x71u32);
                }
                (record.0 & 3) as usize
            });
        })
        .expect_err("classifier did not panic");
        assert_eq!(*panic.downcast::<u32>().unwrap(), 0x71);
        assert_eq!(calls, at, "key called after it panicked");
        assert_eq!(records, expected, "unwind recovery at call {at}");
    }

    fn configs() -> Vec<(usize, usize)> {
        let record_bytes = core::mem::size_of::<(u32, u32)>();
        let mut configs = vec![(29, 4), (32, 4)];
        if cfg!(miri) {
            return configs;
        }
        let long = [
            (4093, block_size::<Serial>(4093, record_bytes, 1, 4)),
            (4096, block_size::<Serial>(4096, record_bytes, 1, 4)),
            (8193, block_size::<Serial>(8193, record_bytes, 1, 4)),
        ];
        for &(len, block_size) in &long {
            assert!(
                len / block_size >= 8,
                "{block_size}-record blocks leave too few full blocks at {len}"
            );
        }
        assert!(!long[2].1.is_power_of_two(), "the root formula must decide");
        configs.extend(long);
        configs
    }

    #[test]
    fn scatter_panic_keeps_records() {
        for (len, block_size) in configs() {
            let mut points: Vec<usize> = (1..=len).step_by((len / 61).max(1)).collect();
            for at in [
                1,
                block_size - 1,
                block_size,
                block_size + 1,
                2 * block_size,
                len - 1,
                len,
            ] {
                if (1..=len).contains(&at) {
                    points.push(at);
                }
            }
            points.sort_unstable();
            points.dedup();
            for at in points {
                scatter_until_panic(len, block_size, at);
            }
        }
    }

    #[test]
    fn callback_panic_keeps_records() {
        for (len, block_size) in configs() {
            for at in 1..=4 {
                let mut records = numbered(len);
                let mut buffers = Buffers::new();
                let mut visited = 0;
                let payload = {
                    let mut sorter = Partition::new(&mut records, 4, block_size, &mut buffers);
                    sorter.step(&mut |record: &(u32, u32)| (record.0 & 3) as usize);
                    let mut callback = |_: usize, _: Range<usize>, bucket: &mut [(u32, u32)]| {
                        assert!(
                            bucket
                                .iter()
                                .all(|record| (record.0 & 3) as usize == visited)
                        );
                        visited += 1;
                        if visited == at {
                            std::panic::panic_any(0x71u32);
                        }
                    };
                    let payload =
                        unwind::catch(|| complete_serial(&mut sorter, Some(&mut callback))).err();
                    assert!(!sorter.owns_recovery, "compaction did not finish");
                    payload
                };
                assert_eq!(
                    *payload
                        .unwrap_or_else(|| panic!("callback {at} was not called"))
                        .downcast::<u32>()
                        .unwrap(),
                    0x71
                );
                assert_eq!(visited, at, "callbacks continued after the panic");
                assert_eq!(ids(&records), (0..len as u32).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "pure arithmetic equivalence; covered natively")]
    fn balanced_forms_agree() {
        let lengths = (1..=600).chain([1 << 10, 4096, 10_000, 1 << 16, 1 << 20, 1 << 24]);
        for len in lengths {
            for record_bytes in [1, 2, 4, 8, 16, 24, 32, 64, 128] {
                for radix in 1..=MAX_RADIX_BITS {
                    assert_eq!(
                        ((descriptor_bytes::<Serial>() as f64 * len as f64)
                            / (2.0 * (1usize << radix) as f64 * record_bytes as f64))
                            .sqrt()
                            .ceil() as usize,
                        balanced_block_size_integer(len, record_bytes, radix),
                        "len {len}, {record_bytes}-byte records, {radix} bits"
                    );
                }
            }
        }
    }

    #[test]
    fn chunked_coalescing_preserves_stability_singletons_and_panic_recovery() {
        use std::rc::Rc;
        for chunk_cap in [3, 5, 8, 13] {
            for len in [1, 2, 3, 4, 15, 16, 17, 37] {
                let mut records: Vec<_> = (0..len)
                    .map(|id| ((id * 73 + 11) % 8, Rc::new(id)))
                    .collect();
                let mut expected = records.clone();
                expected.sort_by_key(|r| r.0);
                let mut buffers = Buffers::new();
                let mut visited = Vec::new();
                let ends = partition_chunks(
                    &mut records,
                    3,
                    chunk_cap,
                    |r: &(usize, Rc<usize>)| r.0,
                    &mut buffers,
                    &mut |bucket, range, band, _| {
                        assert_eq!(band.len(), range.len());
                        assert!(band.iter().all(|r| r.0 == bucket));
                        visited.push((bucket, range));
                    },
                );
                assert_eq!(records, expected);
                assert_eq!(ends.last().copied().unwrap_or(0), len);
                assert!(records.iter().all(|(_, id)| Rc::strong_count(id) == 2));
                drop(expected);
                assert!(records.iter().all(|(_, id)| Rc::strong_count(id) == 1));
            }
        }

        for panic_at in [1, 5, 6, 11, 19] {
            let len = 19;
            let mut records: Vec<_> = (0..len).map(Rc::new).collect();
            let mut buffers = Buffers::new();
            let mut calls = 0;
            let res = unwind::catch(|| {
                partition_chunks(
                    &mut records,
                    2,
                    5,
                    |r: &Rc<usize>| {
                        calls += 1;
                        assert_ne!(calls, panic_at, "chunk panic");
                        **r % 4
                    },
                    &mut buffers,
                    &mut |_, _, _, _| {},
                )
            });
            assert!(res.is_err());
            assert_eq!(calls, panic_at);
            let mut ids: Vec<_> = records.iter().map(|r| **r).collect();
            ids.sort_unstable();
            assert_eq!(ids, (0..len).collect::<Vec<_>>());
            assert!(records.iter().all(|r| Rc::strong_count(r) == 1));
        }

        let mut records: Vec<_> = (0..123usize)
            .map(|id| ((id * 37 + 5) % 8, Rc::new(id)))
            .collect();
        let mut expected = records.clone();
        expected.sort_by_key(|r| r.0);
        let mut buf = Buffers::new();
        let ends = run_oversize(
            &mut records,
            3,
            8,
            2,
            &mut |r: &(usize, Rc<usize>)| r.0,
            &mut buf,
        );
        assert_eq!(ends.last().copied(), Some(123));
        assert_eq!(records, expected);
    }
}
