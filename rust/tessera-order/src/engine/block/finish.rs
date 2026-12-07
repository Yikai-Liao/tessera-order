// SPDX-License-Identifier: BSD-2-Clause

//! Direct final-band completion through one relocatable-source ledger.

#[cfg(feature = "rayon")]
use super::parallel::BucketVisit;
use super::*;
use crate::engine::trace::{self, Event};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
#[cfg(feature = "rayon")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// Supplies exclusive metadata access to the shared movement operation.
/// Serial completion uses `UnsafeCell`; parallel completion uses poison-tolerant
/// mutexes. Neither guard is held while calling a bucket finisher.
///
/// # Safety
///
/// `acquire` and `try_acquire` must exclusively access the stored value until
/// their guard drops; `exclusive` must access it without bypassing any guard,
/// and `base` must return the valid raw scratch pointer stored for `shard`.
pub(super) unsafe trait SyncMode {
    /// Whether completion uses a free-block cache per bucket.
    const BUCKET_LOCAL_CACHES: bool;
    type Cell<Value>;
    type Bases;

    fn new<Value>(value: Value) -> Self::Cell<Value>;
    fn acquire<Value>(cell: &Self::Cell<Value>) -> impl DerefMut<Target = Value>;
    fn try_acquire<Value>(cell: &Self::Cell<Value>) -> Option<impl DerefMut<Target = Value>>;
    fn exclusive<Value>(cell: &mut Self::Cell<Value>) -> &mut Value;
    fn base(bases: &Self::Bases, shard: usize) -> *mut ();
}

pub(super) struct Serial;

struct SerialGuard<'a, Value>(&'a mut Value);

impl<Value> Deref for SerialGuard<'_, Value> {
    type Target = Value;
    #[inline(always)]
    fn deref(&self) -> &Value {
        self.0
    }
}

impl<Value> DerefMut for SerialGuard<'_, Value> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Value {
        self.0
    }
}

// SAFETY: `UnsafeCell` is `!Sync`, keeping `Storage<T, Serial>` single-threaded.
// Inside `Storage`, `Bucket::finish` holds `free[0]` while `transfer` and
// `protect` borrow at most two distinct `owners` indices (`physical != free`)
// without re-borrowing `free[0]`, and every guard drops before returning or
// invoking a user callback.
unsafe impl SyncMode for Serial {
    const BUCKET_LOCAL_CACHES: bool = false;
    type Cell<Value> = UnsafeCell<Value>;
    type Bases = [*mut (); 1];

    #[inline(always)]
    fn new<Value>(value: Value) -> Self::Cell<Value> {
        UnsafeCell::new(value)
    }
    #[inline(always)]
    fn acquire<Value>(cell: &Self::Cell<Value>) -> impl DerefMut<Target = Value> {
        // SAFETY: see trait impl safety comment above.
        SerialGuard(unsafe { &mut *cell.get() })
    }
    #[inline(always)]
    fn try_acquire<Value>(cell: &Self::Cell<Value>) -> Option<impl DerefMut<Target = Value>> {
        // SAFETY: see trait impl safety comment above.
        Some(SerialGuard(unsafe { &mut *cell.get() }))
    }
    #[inline(always)]
    fn exclusive<Value>(cell: &mut Self::Cell<Value>) -> &mut Value {
        cell.get_mut()
    }
    #[inline(always)]
    fn base(bases: &Self::Bases, _shard: usize) -> *mut () {
        bases[0]
    }
}

#[cfg(feature = "rayon")]
pub(super) struct Parallel;

// SAFETY: standard mutex guards serialize access and get_mut requires exclusivity.
#[cfg(feature = "rayon")]
unsafe impl SyncMode for Parallel {
    const BUCKET_LOCAL_CACHES: bool = true;
    type Cell<Value> = Mutex<Value>;
    type Bases = Vec<*mut ()>;

    fn new<Value>(value: Value) -> Self::Cell<Value> {
        Mutex::new(value)
    }
    fn acquire<Value>(cell: &Self::Cell<Value>) -> impl DerefMut<Target = Value> {
        cell.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn try_acquire<Value>(cell: &Self::Cell<Value>) -> Option<impl DerefMut<Target = Value>> {
        match cell.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(error)) => Some(error.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }
    fn exclusive<Value>(cell: &mut Self::Cell<Value>) -> &mut Value {
        cell.get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    #[inline(always)]
    fn base(bases: &Self::Bases, shard: usize) -> *mut () {
        // SAFETY: `physical < scratch_blocks = bases.len() << local_scratch_shift`,
        // so `shard = physical >> local_scratch_shift < bases.len()`.
        unsafe { *bases.get_unchecked(shard) }
    }
}

/// A physical block without a live source or finalized band fragment.
pub(super) const FREE: u32 = u32::MAX;
/// A physical block with no unread source. Disjoint final-band fragments may
/// still be unwritten; FINAL does not mean the whole block is filled.
pub(super) const FINAL: u32 = u32::MAX - 1;

/// One initialized source prefix from a bucket chain.
pub(super) struct Source {
    location: AtomicU32,
    len: u32,
}

/// A bucket's pending source prefixes and final input range.
pub(super) struct Bucket {
    pending_sources: core::ops::Range<usize>,
    start: usize,
    len: usize,
    /// The bucket index, which also selects the bucket's cache when present.
    cache: usize,
}

/// Owns restoration after partition guards hand off their sources. Structured
/// parallel execution joins before this guard can drop, so recovery can finish
/// every unpublished band without invoking a callback.
struct Completion<T, M: SyncMode> {
    storage: Storage<T, M>,
    buckets: Vec<Bucket>,
    ends: Vec<usize>,
}

impl<T, M: SyncMode> Drop for Completion<T, M> {
    fn drop(&mut self) {
        for bucket in &mut self.buckets {
            bucket.finish(&self.storage, None::<fn(usize, Range<usize>, &mut [T])>);
        }
    }
}

/// Per-block metadata capacity that coexists with record scratch. Bucket and
/// shard descriptors add O(Rq) separately. Free-cache capacities sum to at most
/// the physical-block count plus one slot per bucket.
const fn descriptor_bytes<M: SyncMode>() -> usize {
    core::mem::size_of::<u32>()
        + core::mem::size_of::<M::Cell<u32>>()
        + core::mem::size_of::<Source>()
        + core::mem::size_of::<u32>()
}

/// Live metadata cost per full input block for exclusive completion.
pub(super) const fn serial_descriptor_bytes() -> usize {
    descriptor_bytes::<Serial>()
}

/// Live metadata cost per full input block for sharded completion.
#[cfg(feature = "rayon")]
pub(super) const fn parallel_descriptor_bytes() -> usize {
    descriptor_bytes::<Parallel>()
}

/// Physical owners, relocatable logical sources and free block candidates.
struct Storage<T, M: SyncMode> {
    scratch_bases: M::Bases,
    local_scratch_shift: u32,
    input: *mut T,
    full_blocks: usize,
    scratch_blocks: usize,
    block_size: usize,
    owners: Vec<M::Cell<u32>>,
    sources: Vec<Source>,
    free: Vec<M::Cell<Vec<u32>>>,
}

// SAFETY: no T references are shared. A physical owner mutex protects source
// relocation and gathering; final writes cover disjoint fixed record bands.
unsafe impl<T: Send, M: SyncMode> Sync for Storage<T, M>
where
    M::Cell<u32>: Sync,
    M::Cell<Vec<u32>>: Sync,
{
}

impl<T, M: SyncMode> Storage<T, M> {
    /// Computes the raw address of `physical` without a per-block pointer table.
    #[inline(always)]
    fn address(&self, physical: usize) -> *mut T {
        // SAFETY: `physical < scratch_blocks + full_blocks`, and both the shard
        // scratch allocations and `input` outlive `Completion` without resizing.
        unsafe {
            if physical < self.scratch_blocks {
                let (shard, local) = if M::BUCKET_LOCAL_CACHES {
                    let shift = self.local_scratch_shift;
                    (physical >> shift, physical & ((1usize << shift) - 1))
                } else {
                    (0, physical)
                };
                M::base(&self.scratch_bases, shard)
                    .cast::<T>()
                    .add(local * self.block_size)
            } else {
                self.input
                    .add((physical - self.scratch_blocks) * self.block_size)
            }
        }
    }

    /// Finds a free candidate in the local cache, reserve, or another bucket.
    fn take_free(&self, current: usize, local: &mut Vec<u32>) -> usize {
        if let Some(physical) = local.pop() {
            return physical as usize;
        }
        // Serial completion shares this path instead of returning early: an early
        // `expect` changed the inlined transfer loop and slowed block-partitioned sorts.
        let buckets = self.free.len() - 1;
        assert!(buckets > 0, "serial completion exhausted its free reserve");
        loop {
            if let Some(physical) = M::acquire(&self.free[buckets]).pop() {
                return physical as usize;
            }
            for offset in 1..buckets {
                let peer = (current + offset) % buckets;
                if let Some(mut free) = M::try_acquire(&self.free[peer])
                    && let Some(physical) = free.pop()
                {
                    return physical as usize;
                }
            }
            // A candidate can be checked out or its cache can be temporarily
            // locked. Hold no physical owner while waiting. Cache holders run
            // no user callbacks and can therefore finish or publish progress.
            std::thread::yield_now();
        }
    }

    /// Transfers one complete live prefix to its final input range, allowing
    /// overlap with that same source. Retires or recycles its physical block
    /// and returns the number of records written.
    fn transfer(&self, logical: usize, start: usize, local: &mut Vec<u32>, cache: usize) -> usize {
        let source = &self.sources[logical];
        let source_len = source.len as usize;
        let initial = source.location.load(Ordering::Acquire) as usize;
        let skipped = self.protect_band(start, source_len, initial, local, cache);
        let logical_id = logical as u32;
        loop {
            let physical = source.location.load(Ordering::Acquire) as usize;
            let mut owner = M::acquire(&self.owners[physical]);
            if *owner != logical_id {
                continue;
            }
            // SAFETY: the final interval fits the input. Every overlapping
            // destination block is FINAL except an explicitly skipped source.
            let output = unsafe { self.input.add(start) };
            let overlapped = skipped && physical == initial;
            trace::emit(|| Event::Transfer {
                source: logical,
                physical,
                start,
                overlapped,
            });
            let src_ptr = self.address(physical);
            if overlapped {
                // SAFETY: this owner still protects the skipped live prefix.
                // Its only overlap is with its own final range; memmove
                // transfers ownership before that block becomes FINAL.
                unsafe { ptr::copy(src_ptr, output, source_len) };
                *owner = FINAL;
            } else {
                // If the skipped source moved, acquiring its verified new
                // owner also observes the relocation making its old block
                // FINAL. The actual source is outside the protected output.
                // SAFETY: the verified owner protects a live prefix disjoint
                // from the whole final interval, even after relocation.
                unsafe { ptr::copy_nonoverlapping(src_ptr, output, source_len) };
                *owner = FREE;
                local.push(physical as u32);
            }
            return source_len;
        }
    }

    /// Evacuates an occupied destination using locks in physical ID order.
    fn protect(&self, physical: usize, local: &mut Vec<u32>, cache: usize) {
        loop {
            let mut owner = M::acquire(&self.owners[physical]);
            if *owner == FINAL || *owner == FREE {
                *owner = FINAL;
                trace::emit(|| Event::Final { physical });
                return;
            }
            drop(owner);
            let free = self.take_free(cache, local);
            if free == physical {
                // A free-list entry can become stale only after finalization.
                let mut owner = M::acquire(&self.owners[physical]);
                assert!(*owner == FREE || *owner == FINAL);
                *owner = FINAL;
                trace::emit(|| Event::Final { physical });
                return;
            }
            let (mut owner, mut free_owner) = if physical < free {
                (
                    M::acquire(&self.owners[physical]),
                    M::acquire(&self.owners[free]),
                )
            } else {
                let free_guard = M::acquire(&self.owners[free]);
                let owner_guard = M::acquire(&self.owners[physical]);
                (owner_guard, free_guard)
            };
            if *free_owner != FREE {
                assert_eq!(*free_owner, FINAL);
                continue;
            }
            if *owner != FREE && *owner != FINAL {
                let logical = *owner as usize;
                // SAFETY: both physical blocks are locked, the destination
                // was free, and the source prefix is still uniquely live.
                unsafe {
                    ptr::copy_nonoverlapping(
                        self.address(physical),
                        self.address(free),
                        self.sources[logical].len as usize,
                    );
                }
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

    /// Protects the final range except `source`, returning whether that
    /// physical block actually overlapped and was skipped.
    fn protect_band(
        &self,
        start: usize,
        len: usize,
        source: usize,
        local: &mut Vec<u32>,
        cache: usize,
    ) -> bool {
        debug_assert!(len > 0);
        let mut skipped = false;
        let first = start / self.block_size;
        let last = ((start + len - 1) / self.block_size + 1).min(self.full_blocks);
        for block in first..last {
            let physical = self.scratch_blocks + block;
            if physical == source {
                skipped = true;
            } else {
                self.protect(physical, local, cache);
            }
        }
        skipped
    }
}

impl Bucket {
    /// Streams a band without a bucket-sized buffer, then publishes its borrow.
    fn finish<'records, T: 'records, M: SyncMode, Visit>(
        &mut self,
        storage: &Storage<T, M>,
        visit: Option<Visit>,
    ) where
        Visit: FnOnce(usize, Range<usize>, &'records mut [T]),
    {
        if self.pending_sources.is_empty() {
            return;
        }
        // No allocation, user code or Rayon reentry interrupts movement, so
        // unwind recovery sees whole buckets. Transfer protects output and then
        // validates the source, which peers may have relocated. After g retired
        // prefixes a bucket touches at most g + 2 destination blocks. While it
        // waits for one of those blocks, at most g + 1 are final: with at least
        // two shards, the shared reserve still covers outstanding candidates.
        let mut offset = 0;
        let free_slot = self.cache.min(storage.free.len() - 1);
        for logical in self.pending_sources.clone() {
            let mut free = M::acquire(&storage.free[free_slot]);
            offset += storage.transfer(logical, self.start + offset, &mut free, self.cache);
        }
        // Recovery must not revisit this band if its callback retains a borrow
        // or unwinds. Completion restores the other bands after all jobs join.
        self.pending_sources.start = self.pending_sources.end;
        trace::emit(|| Event::Band {
            bucket: self.cache,
            start: self.start,
            len: self.len,
        });
        if let Some(visit) = visit {
            // SAFETY: all this band's sources are retired and every physical
            // destination is FINAL. Peers cannot read it and write only their
            // disjoint bands, even if they share a physical block fragment.
            let band =
                unsafe { core::slice::from_raw_parts_mut(storage.input.add(self.start), self.len) };
            visit(self.cache, self.start..self.start + self.len, band);
        }
    }
}

#[inline]
fn reserve_exact_total<U>(vec: &mut Vec<U>, total: usize) {
    vec.clear();
    if vec.capacity() < total {
        vec.reserve_exact(total - vec.capacity());
    }
}

struct LedgerTables<M: SyncMode> {
    owners: Vec<M::Cell<u32>>,
    sources: Vec<Source>,
    buckets: Vec<Bucket>,
    reserve: Vec<u32>,
    free: Vec<M::Cell<Vec<u32>>>,
}

#[cfg(feature = "rayon")]
impl<M: SyncMode> LedgerTables<M> {
    fn empty() -> Self {
        Self {
            owners: Vec::new(),
            sources: Vec::new(),
            buckets: Vec::new(),
            reserve: Vec::new(),
            free: Vec::new(),
        }
    }
}

/// Builds the source ledger over `partitions` using the supplied pre-sized
/// vectors and takes restoration responsibility once every table exists.
///
/// # Safety
///
/// Partitions are in input order, own their recovery and completed one scatter
/// with the same block size and fan-out. They cover `input_len` consecutive
/// records from the common raw ancestor `input`; only the last may have a tail.
/// Their scratch allocations remain alive until the returned completion drops.
unsafe fn assemble_completion<T, M: SyncMode>(
    input: *mut T,
    input_len: usize,
    scratch_bases: M::Bases,
    tables: LedgerTables<M>,
    partitions: &mut [Partition<'_, '_, T>],
) -> Completion<T, M> {
    let LedgerTables {
        mut owners,
        mut sources,
        mut buckets,
        mut reserve,
        mut free,
    } = tables;
    let block_size = partitions[0].block_size;
    let local_scratch = partitions[0].scratch_blocks;
    assert!(block_size <= u32::MAX as usize && local_scratch.is_power_of_two());
    let bucket_count = partitions[0].buffers.writers.len();
    let scratch_blocks = partitions.len() * local_scratch;
    let full_blocks = input_len / block_size;
    let count = scratch_blocks + full_blocks;
    let max_sources = full_blocks + partitions.len() * bucket_count;
    assert!(count < FINAL as usize && max_sources < FINAL as usize);

    reserve_exact_total(&mut owners, count);
    owners.resize_with(count, || M::new(FREE));
    reserve_exact_total(&mut sources, max_sources);
    reserve_exact_total(&mut buckets, bucket_count);

    let mut ends = Vec::with_capacity(bucket_count);
    let mut start = 0;
    for bucket in 0..bucket_count {
        let first_source = sources.len();
        let mut len = 0;
        for (index, partition) in partitions.iter().enumerate() {
            // SAFETY: partition inputs are block-aligned subranges of input.
            let first_block = unsafe { partition.input.offset_from(input) } as usize / block_size;
            for (local, prefix) in partition.bucket_blocks(bucket) {
                if prefix == 0 {
                    continue;
                }
                let physical = if local < local_scratch {
                    index * local_scratch + local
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
            start,
            len,
        });
        start += len;
        ends.push(start);
    }
    assert_eq!(start, input_len);

    // Every physical block appears in the free list at most once at any time.
    // Serial completion shares this single reserve without per-bucket caches,
    // so reserving `count` keeps both normal movement and recovery allocation-free.
    reserve_exact_total(
        &mut reserve,
        if M::BUCKET_LOCAL_CACHES {
            count - sources.len()
        } else {
            count
        },
    );
    for (physical, owner) in owners.iter_mut().enumerate() {
        if *M::exclusive(owner) == FREE {
            reserve.push(physical as u32);
        }
    }
    reserve_exact_total(
        &mut free,
        if M::BUCKET_LOCAL_CACHES {
            bucket_count + 1
        } else {
            1
        },
    );
    if M::BUCKET_LOCAL_CACHES {
        free.extend(buckets.iter().map(|bucket| {
            let capacity = if bucket.pending_sources.is_empty() {
                0
            } else {
                bucket.pending_sources.len() + 1
            };
            M::new(Vec::with_capacity(capacity))
        }));
    }
    free.push(M::new(reserve));
    let completion = Completion {
        storage: Storage {
            scratch_bases,
            local_scratch_shift: local_scratch.trailing_zeros(),
            input,
            full_blocks,
            scratch_blocks,
            block_size,
            owners,
            sources,
            free,
        },
        buckets,
        ends,
    };
    // No fallible step separates this complete recovery guard from retiring
    // the old guards. Scratch remains owned by those partitions until return.
    for partition in partitions {
        partition.owns_recovery = false;
    }
    completion
}

/// Builds a serial completion ledger by taking cached metadata vectors from
/// `partition.buffers`.
///
/// # Safety
///
/// `partition` owns its recovery, completed one scatter, and its input and
/// scratch remain alive and unresized until the returned `Completion` drops.
unsafe fn build_serial_completion<T>(
    partition: &mut Partition<'_, '_, T>,
) -> Completion<T, Serial> {
    let (input, len) = (partition.input, partition.input_len);
    let base = partition.buffers.scratch.as_mut_ptr().cast::<()>();
    let tables = LedgerTables {
        owners: core::mem::take(&mut partition.buffers.owners),
        sources: core::mem::take(&mut partition.buffers.sources),
        buckets: core::mem::take(&mut partition.buffers.buckets),
        reserve: core::mem::take(&mut partition.buffers.free_reserve),
        free: core::mem::take(&mut partition.buffers.free_cells),
    };
    // SAFETY: forwarded from caller for the single exclusive partition.
    unsafe { assemble_completion(input, len, [base], tables, core::slice::from_mut(partition)) }
}

/// Builds a parallel completion ledger over disjoint sharded partitions.
///
/// # Safety
///
/// The [`assemble_completion`] requirements hold.
#[cfg(feature = "rayon")]
unsafe fn build_completion<T>(
    input: *mut T,
    input_len: usize,
    partitions: &mut [Partition<'_, '_, T>],
) -> Completion<T, Parallel> {
    let bases = partitions
        .iter_mut()
        .map(|p| p.buffers.scratch.as_mut_ptr().cast::<()>())
        .collect();
    // SAFETY: forwarded from caller.
    unsafe { assemble_completion(input, input_len, bases, LedgerTables::empty(), partitions) }
}

/// Finishes serial bands with exclusive metadata and a mutable callback.
/// The completion guard restores every unfinished band before a panic escapes.
pub(super) fn complete_serial<'records, T>(
    partition: &mut Partition<'records, '_, T>,
    mut visit: Option<Visit<'_, 'records, T>>,
) -> Vec<usize> {
    assert!(partition.owns_recovery, "partition already completed");
    // SAFETY: `completion` is dropped before this function returns or unwinds,
    // and `partition` is not accessed or reused until after every band retires.
    let mut completion = unsafe { build_serial_completion::<T>(partition) };
    for bucket in &mut completion.buckets {
        bucket.finish(&completion.storage, visit.as_deref_mut());
    }
    let ends = core::mem::take(&mut completion.ends);
    partition.buffers.owners = core::mem::take(&mut completion.storage.owners);
    partition.buffers.sources = core::mem::take(&mut completion.storage.sources);
    if let Some(mut cell) = completion.storage.free.pop() {
        partition.buffers.free_reserve = core::mem::take(Serial::exclusive(&mut cell));
    }
    partition.buffers.free_cells = core::mem::take(&mut completion.storage.free);
    partition.buffers.buckets = core::mem::take(&mut completion.buckets);
    drop(completion);
    ends
}

/// Completes all scattered partitions through the parallel source ledger,
/// running bucket jobs in the caller's pool when `PARALLEL` is true or
/// sequentially for Miri tests. The completion guard restores pending bands.
///
/// # Safety
///
/// The [`build_completion`] requirements hold.
#[cfg(feature = "rayon")]
pub(super) unsafe fn complete<'records, const PARALLEL: bool, T: Send>(
    input: *mut T,
    input_len: usize,
    partitions: &mut [Partition<'records, '_, T>],
    visit: Option<BucketVisit<'_, 'records, T>>,
) -> Vec<usize> {
    use rayon::prelude::*;
    // SAFETY: forwarded from the caller.
    let mut c = unsafe { build_completion::<T>(input, input_len, partitions) };
    if PARALLEL {
        c.buckets
            .par_iter_mut()
            .for_each(|b| b.finish(&c.storage, visit));
    } else {
        c.buckets
            .iter_mut()
            .for_each(|b| b.finish(&c.storage, visit));
    }
    core::mem::take(&mut c.ends)
}

#[cfg(test)]
mod serial_tests {
    use super::*;

    #[test]
    fn serial_movement_preserves_free_stack_capacity() {
        let mut records = [(1, 0), (0, 1), (1, 2), (0, 3), (1, 4)];
        let mut buffers = Buffers::new();
        let mut partition = Partition::new(&mut records, 2, 4, &mut buffers);
        let _ = partition.step(|record: &(usize, usize)| record.0);
        // SAFETY: the scattered partition covers its full input and outlives its ledger.
        let mut completion = unsafe { build_serial_completion::<_>(&mut partition) };
        let initial_capacity = Serial::acquire(&completion.storage.free[0]).capacity();
        for bucket in &mut completion.buckets {
            bucket.finish(
                &completion.storage,
                None::<fn(usize, Range<usize>, &mut [_])>,
            );
        }
        assert_eq!(
            Serial::acquire(&completion.storage.free[0]).capacity(),
            initial_capacity
        );
        drop(completion);
        drop(partition);
        assert_eq!(records, [(0, 1), (0, 3), (1, 0), (1, 2), (1, 4)]);
    }
}

#[cfg(all(test, feature = "rayon"))]
mod tests {
    use super::super::parallel::partition_sharded;
    use super::*;
    use crate::engine::key::{ByKey, Extract, KeyDigit};
    use crate::engine::unwind::{Drops, Tracked};
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    #[test]
    fn transfers_recycle_only_sources_outside_the_final_range() {
        for (physical, start, len, expected_owner) in [(2usize, 0, 4, FREE), (1, 1, 3, FINAL)] {
            let mut input = [10u32, 11, 12, 13, 20, 21, 22, 23];
            let mut scratch = [0u32; 4];
            let input_ptr = input.as_mut_ptr();
            let expected = input[(physical - 1) * 4..(physical - 1) * 4 + len].to_vec();
            let mut owners = vec![Mutex::new(FREE), Mutex::new(FREE), Mutex::new(FREE)];
            *owners[physical].get_mut().unwrap() = 0;
            let storage = Storage::<_, Parallel> {
                scratch_bases: vec![scratch.as_mut_ptr().cast()],
                local_scratch_shift: 0,
                input: input_ptr,
                full_blocks: 2,
                scratch_blocks: 1,
                block_size: 4,
                owners,
                sources: vec![Source {
                    location: AtomicU32::new(physical as u32),
                    len: len as u32,
                }],
                free: vec![Mutex::new(Vec::new()), Mutex::new(vec![0])],
            };
            let mut free = Vec::new();
            assert_eq!(storage.transfer(0, start, &mut free, 0), len);
            assert_eq!(&input[start..start + len], expected);
            assert_eq!(
                *Parallel::acquire(&storage.owners[physical]),
                expected_owner
            );
            assert_eq!(free.contains(&(physical as u32)), expected_owner == FREE);
        }
    }

    /// Exercises final-band finishing with small storage geometries.
    fn finish_records<T: Send, E: Extract<T> + Clone + Send>(
        records: &mut [T],
        key: E,
        block_size: usize,
        shards: usize,
        finish: &(dyn Fn(&mut [T]) + Sync),
    ) {
        partition_sharded::<{ !cfg!(miri) }, _, _>(
            records,
            3,
            KeyDigit::new(key, 5),
            &mut Buffers::new(),
            shards,
            block_size,
            Some(&|_, _, band| finish(band)),
        );
    }

    #[test]
    fn sparse_buckets_keep_directory_ends() {
        for shards in [1, 2, 5] {
            let mut records: Vec<_> = (0..97u32)
                .map(|id| (32 + (id % 2) * 128 + id % 16, id.to_string()))
                .collect();
            let mut expected = records.clone();
            expected.sort_by_key(|record| record.0);
            // Only buckets 1 and 5 are populated. Derive the expected ranges
            // independently of ledger construction and callback arrival order.
            let mut ends = Vec::new();
            let mut end = 0;
            for bucket in 0..8 {
                end += records
                    .iter()
                    .filter(|record| record.0 >> 5 == bucket)
                    .count();
                ends.push(end);
            }
            let seen = Mutex::new([false; 8]);
            let actual_ends = partition_sharded::<{ !cfg!(miri) }, _, _>(
                &mut records,
                3,
                KeyDigit::new(ByKey(|record: &(u32, String)| record.0), 5),
                &mut Buffers::new(),
                shards,
                5,
                Some(&|bucket, range, band| {
                    let start = if bucket == 0 { 0 } else { ends[bucket - 1] };
                    assert_eq!(range, start..ends[bucket]);
                    assert_eq!(range.len(), band.len());
                    assert!(!band.is_empty());
                    assert!(!core::mem::replace(
                        &mut Parallel::acquire(&seen)[bucket],
                        true
                    ));
                    band.sort_by_key(|record| record.0);
                    assert_eq!(band, &expected[range]);
                }),
            );
            assert_eq!(actual_ends, ends);
            assert_eq!(
                *Parallel::acquire(&seen),
                [false, true, false, false, false, true, false, false]
            );
            assert_eq!(records, expected);
        }
    }

    #[test]
    fn callback_panic_keeps_owners() {
        for fail in [None, Some(0), Some(31), Some(96)] {
            let len = 97;
            let (drops, mut records) = Drops::records(len, |id| ((id * 7919 + 73) % 256) as u32);
            let mut expected: Vec<_> = records
                .iter()
                .map(|record| (record.value, record.id))
                .collect();
            expected.sort_by_key(|record| record.0);
            let result = unwind::catch(|| {
                finish_records(
                    &mut records,
                    ByKey(|record: &Tracked<u32>| record.value),
                    5,
                    3,
                    &|records| {
                        records.sort_by_key(|record| {
                            assert_ne!(Some(record.id), fail, "injected finishing panic");
                            record.value
                        })
                    },
                )
            });
            assert_eq!(result.is_err(), fail.is_some());
            if fail.is_none() {
                assert_eq!(
                    records
                        .iter()
                        .map(|record| (record.value, record.id))
                        .collect::<Vec<_>>(),
                    expected
                );
            }
            drops.assert_live(&records);
            drops.assert_dropped(records);
        }
    }

    #[test]
    fn changing_keys_keep_borrows() {
        let mut values: Vec<_> = (0..97).collect();
        let mut records: Vec<_> = values.iter_mut().enumerate().collect();
        let calls = AtomicUsize::new(0);
        finish_records(
            &mut records,
            ByKey(|record: &(usize, &mut usize)| ((record.0 * 7919 + 73) % 256) as u32),
            5,
            3,
            &|records| {
                crate::sort_by_key(records, |record| {
                    (calls.fetch_add(1, Ordering::Relaxed) ^ record.0) as u32
                });
            },
        );
        let mut ids = Vec::new();
        for (id, value) in records {
            assert_eq!(id, *value);
            *value += 1;
            ids.push(id);
        }
        ids.sort_unstable();
        assert_eq!(ids, (0..97).collect::<Vec<_>>());
        assert_eq!(values, (1..=97).collect::<Vec<_>>());
    }

    #[test]
    fn concurrent_borrows_keep_records() {
        // Race protection of each destination against gathering its source.
        // std threads keep dependency-level epoch reclamation out of Miri.
        let mut first = core::cell::Cell::new(10usize);
        let mut second = core::cell::Cell::new(20usize);
        let mut records = vec![(1u32, &mut first), (0u32, &mut second)];
        let input = records.as_mut_ptr();
        type BorrowedRecord<'a> = (u32, &'a mut core::cell::Cell<usize>);
        let mut scratch: Vec<MaybeUninit<BorrowedRecord<'_>>> = Vec::with_capacity(2);
        scratch.resize_with(2, MaybeUninit::uninit);
        let scratch_pointer = scratch.as_mut_ptr().cast::<BorrowedRecord<'_>>();
        let storage = Storage::<_, Parallel> {
            scratch_bases: vec![scratch_pointer.cast()],
            local_scratch_shift: 1,
            input,
            full_blocks: 2,
            scratch_blocks: 2,
            block_size: 1,
            owners: [FREE, FREE, 0, 1].into_iter().map(Mutex::new).collect(),
            sources: [2u32, 3]
                .into_iter()
                .map(|physical| Source {
                    location: AtomicU32::new(physical),
                    len: 1,
                })
                .collect(),
            free: vec![
                Mutex::new(Vec::with_capacity(2)),
                Mutex::new(Vec::with_capacity(2)),
                Mutex::new(vec![0, 1]),
            ],
        };
        let mut buckets = [0, 1].map(|bucket| Bucket {
            pending_sources: bucket..bucket + 1,
            start: 1 - bucket,
            len: 1,
            cache: bucket,
        });
        std::thread::scope(|scope| {
            for bucket in &mut buckets {
                let storage = &storage;
                scope.spawn(move || {
                    bucket.finish(
                        storage,
                        Some(
                            |bucket, range: Range<usize>, band: &mut [BorrowedRecord<'_>]| {
                                assert_eq!(range, 1 - bucket..2 - bucket);
                                assert_eq!(band.len(), range.len());
                            },
                        ),
                    );
                });
            }
        });
        drop(storage);
        drop(scratch);
        assert_eq!(
            records.iter().map(|record| record.0).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(records[0].1.get(), 20);
        assert_eq!(records[1].1.get(), 10);
        for (_, value) in records {
            value.set(value.get() + 1);
        }
        assert_eq!((first.get(), second.get()), (11, 21));
    }

    #[test]
    fn suspended_caches_keep_progress() {
        // Completed helpers retain registered free caches while suspended.
        // Later buckets must use those candidates without waiting for helpers
        // to return. No key callback needs to panic.
        const SHARDS: usize = 8;
        const BUCKETS: usize = 16;
        const BLOCK: usize = 2;
        const SHARD_LEN: usize = 256;
        const BUCKET_LEN: usize = 128;
        let mut records = Vec::new();
        for shard in 0..SHARDS {
            let (first, second) = if shard < 4 {
                (8 + 2 * shard, 1 + 2 * shard)
            } else {
                (9 + 2 * (shard - 4), 2 * (shard - 4))
            };
            for bucket in [first, second] {
                for _ in 0..121 {
                    records.push((bucket as u32, records.len()));
                }
            }
            for bucket in 0..BUCKETS {
                if bucket != first && bucket != second {
                    records.push((bucket as u32, records.len()));
                }
            }
        }
        let mut expected = records.clone();
        expected.sort_by_key(|record| record.0);
        let input = records.as_mut_ptr();
        let mut buffers: Vec<_> = (0..SHARDS).map(|_| Buffers::new()).collect();
        let mut shards = Vec::new();
        for (shard, buffers) in buffers.iter_mut().enumerate() {
            // SAFETY: these disjoint shard borrows share one retained ancestor.
            let records =
                unsafe { core::slice::from_raw_parts_mut(input.add(shard * SHARD_LEN), SHARD_LEN) };
            let mut sorter = Partition::new(records, BUCKETS, BLOCK, buffers);
            let _ = sorter.step(|record: &(u32, usize)| record.0 as usize);
            shards.push(sorter);
        }
        // SAFETY: these partitions cover the records in order from their ancestor.
        let mut completion =
            unsafe { build_completion::<_>(input, SHARDS * SHARD_LEN, &mut shards) };
        let storage = &completion.storage;
        let buckets = &mut completion.buckets;
        assert!(
            buckets
                .iter()
                .all(|bucket| bucket.pending_sources.len() == 68 && bucket.len == BUCKET_LEN)
        );
        assert_eq!(Parallel::acquire(&storage.free[BUCKETS]).len(), 192);
        // Transfer recovery responsibility to this controlled state-machine
        // fixture; all records are plain Copy values and are restored below.
        for helper in [0, 2, 4, 6] {
            buckets[helper].finish(storage, None::<fn(usize, Range<usize>, &mut [_])>);
        }
        // Concentrate unused candidates in a completed helper's registered
        // cache, forcing subsequent work to discover a suspended peer's blocks.
        for cache in 1..storage.free.len() {
            let mut free = Parallel::acquire(&storage.free[cache]);
            Parallel::acquire(&storage.free[0]).append(&mut free);
        }
        let held = Parallel::acquire(&storage.free[0]).len();
        let result = unwind::catch(|| {
            for victim in [8, 10, 12, 14] {
                buckets[victim].finish(storage, None::<fn(usize, Range<usize>, &mut [_])>);
            }
        });
        assert!(
            Parallel::acquire(&storage.free[0]).len() < held,
            "victims must steal a helper block"
        );
        // Helpers stay paused. Their registered caches must support victims
        // before any helper returns to publish or release its allocation.
        for bucket in buckets {
            bucket.finish(storage, None::<fn(usize, Range<usize>, &mut [_])>);
        }
        drop(completion);
        drop(shards);
        assert_eq!(records, expected);
        assert!(
            result.is_ok(),
            "free blocks retained by suspended helpers must remain available"
        );
    }

    #[test]
    fn streamed_borrows_reenter_and_recover() {
        use core::cell::Cell;
        for (shards, block_size) in [(2, 1), (2, 3), (2, 8), (3, 1), (3, 3), (3, 8)] {
            for fail in [None, Some(0usize), Some(31)] {
                let len = if cfg!(miri) { 37 } else { 97 };
                let mut backing: Vec<_> = (0..len).map(Cell::new).collect();
                let mut records: Vec<_> = backing
                    .iter_mut()
                    .enumerate()
                    .map(|(id, value)| (((id * 7919 + 73) % 256) as u32, id, value))
                    .collect();
                let result = unwind::catch(|| {
                    partition_sharded::<{ !cfg!(miri) }, _, _>(
                        &mut records,
                        3,
                        KeyDigit::new(ByKey(|record: &(u32, usize, &mut Cell<usize>)| record.0), 5),
                        &mut Buffers::new(),
                        shards,
                        block_size,
                        Some(&|_, _, band| {
                            if !cfg!(miri) {
                                let (a, b) = rayon::join(|| 13 * 7, || 13 * 7);
                                assert_eq!(a, b);
                            }
                            crate::sort_by_key(band, |record| {
                                assert_ne!(Some(record.1), fail, "streamed callback panic");
                                record.0
                            });
                        }),
                    )
                });
                assert_eq!(result.is_err(), fail.is_some());
                if fail.is_none() {
                    assert!(
                        records
                            .windows(2)
                            .all(|pair| (pair[0].0, pair[0].1) <= (pair[1].0, pair[1].1))
                    );
                }
                let mut ids = Vec::new();
                for (_, id, value) in records {
                    assert_eq!(id, value.get());
                    value.set(id + 1);
                    ids.push(id);
                }
                ids.sort_unstable();
                assert_eq!(ids, (0..len).collect::<Vec<_>>());
                assert_eq!(
                    backing.iter().map(Cell::get).collect::<Vec<_>>(),
                    (1..=len).collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn scheduler_panic_restores_owners() {
        use rayon::prelude::*;
        let len = if cfg!(miri) { 23 } else { 113 };
        for parallel in [false, !cfg!(miri)] {
            let (drops, mut records) = Drops::records(len, |_| ());
            let result = unwind::catch(|| {
                let mut buffers = Buffers::new();
                let input = records.as_mut_ptr();
                // SAFETY: the shard borrows all records from their ancestor.
                let records = unsafe { core::slice::from_raw_parts_mut(input, len) };
                let mut sorter = Partition::new(records, 4, 3, &mut buffers);
                let _ = sorter.step(|record: &Tracked| record.id * 37 % 4);
                let mut shards = [sorter];
                // SAFETY: one shard covers all records from their ancestor.
                let mut completion = unsafe { build_completion::<_>(input, len, &mut shards) };
                let completed = AtomicUsize::new(0);
                let run = |bucket: &mut Bucket| {
                    bucket.finish(
                        &completion.storage,
                        None::<fn(usize, Range<usize>, &mut [Tracked])>,
                    );
                    assert_ne!(
                        completed.fetch_add(1, Ordering::Relaxed),
                        0,
                        "injected scheduler panic between bucket tasks"
                    );
                };
                if parallel {
                    completion.buckets.par_iter_mut().for_each(run);
                } else {
                    completion.buckets.iter_mut().for_each(run);
                }
            });
            assert!(result.is_err());
            drops.assert_live(&records);
            drops.assert_dropped(records);
        }
    }
}
