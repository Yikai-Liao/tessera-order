// SPDX-License-Identifier: BSD-2-Clause

//! Test helpers for panic recovery and owned-record lifetime tracking.

use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::any::Any;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The payload a caught panic carries.
pub(crate) type Payload = Box<dyn Any + Send>;

/// Catches a test panic without imposing unwind bounds on its fixture.
pub(crate) fn catch<R>(body: impl FnOnce() -> R) -> Result<R, Payload> {
    std::panic::catch_unwind(core::panic::AssertUnwindSafe(body))
}

/// Per-record drop counters shared with a batch of [`Tracked`] records.
pub(crate) struct Drops(Arc<Vec<AtomicUsize>>);

/// An owned heap-backed record (`Box<usize>`) with a unique `id`, caller
/// test state `value`, and destructor checks against premature or duplicate
/// drops across both serial and `Send` Rayon tests.
pub(crate) struct Tracked<T = ()> {
    pub(crate) id: usize,
    pub(crate) value: T,
    boxed: Box<usize>,
    drops: Arc<Vec<AtomicUsize>>,
}

impl Drops {
    /// Creates `len` tracked records and their shared drop ledger.
    pub(crate) fn records<T>(
        len: usize,
        mut make: impl FnMut(usize) -> T,
    ) -> (Self, Vec<Tracked<T>>) {
        let drops = Arc::new((0..len).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>());
        let records = (0..len)
            .map(|id| Tracked {
                id,
                value: make(id),
                boxed: Box::new(id),
                drops: Arc::clone(&drops),
            })
            .collect();
        (Self(drops), records)
    }

    /// Asserts that no record has dropped yet and `records` is a permutation
    /// of `0..len` with intact heap payloads.
    pub(crate) fn assert_live<T>(&self, records: &[Tracked<T>]) {
        assert!(self.0.iter().all(|c| c.load(Ordering::SeqCst) == 0));
        assert_eq!(records.len(), self.0.len());
        let mut ids: Vec<usize> = records
            .iter()
            .map(|r| {
                assert_eq!(*r.boxed, r.id);
                r.id
            })
            .collect();
        ids.sort_unstable();
        assert!(ids.into_iter().eq(0..self.0.len()));
    }

    /// Drops `records` and asserts that every original record dropped once.
    pub(crate) fn assert_dropped<T>(self, records: Vec<Tracked<T>>) {
        assert!(self.0.iter().all(|c| c.load(Ordering::SeqCst) == 0));
        drop(records);
        assert!(self.0.iter().all(|c| c.load(Ordering::SeqCst) == 1));
    }
}

impl<T> Drop for Tracked<T> {
    fn drop(&mut self) {
        assert_eq!(*self.boxed, self.id);
        let prev = self.drops[self.id].fetch_add(1, Ordering::SeqCst);
        if !std::thread::panicking() {
            assert_eq!(prev, 0, "record {} dropped more than once", self.id);
        }
    }
}
