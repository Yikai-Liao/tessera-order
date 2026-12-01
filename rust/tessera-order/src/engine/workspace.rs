// SPDX-License-Identifier: BSD-2-Clause

//! Capacity owned by one invocation and lent to complete movement operations.
//! Tile and block storage retain their separate restoration protocols. A call
//! can reuse capacity only after those operations return or finish unwinding;
//! no live scratch-backed records or cross-call progress live in this owner.

use super::{block, tile};

/// Lazy storage shared across serial subproblems of the owning invocation.
/// Parallel finishers borrow separate owners from the invocation-local pool.
pub(in crate::engine) struct Workspace<T> {
    pub(super) tile: tile::Scratch<T>,
    pub(super) block: block::Buffers<T>,
}

impl<T> Workspace<T> {
    /// Creates an empty owner; the complete operations allocate as needed.
    pub(super) fn new() -> Self {
        Self {
            tile: tile::Scratch::new(),
            block: block::Buffers::new(),
        }
    }
}

/// Invocation-local pool of reusable finisher workspaces for parallel tasks.
/// Locks are never held across user callbacks, and the pool drops before
/// deferred oversized child recursion.
#[cfg(feature = "rayon")]
pub(super) struct WorkspacePool<T>(std::sync::Mutex<alloc::vec::Vec<Workspace<T>>>);

#[cfg(feature = "rayon")]
impl<T> WorkspacePool<T> {
    pub(super) fn new() -> Self {
        Self(std::sync::Mutex::new(alloc::vec::Vec::new()))
    }

    pub(super) fn take(&self) -> Workspace<T> {
        let mut pool = self.0.lock().unwrap_or_else(|e| e.into_inner());
        pool.pop().unwrap_or_else(Workspace::new)
    }

    pub(super) fn put(&self, workspace: Workspace<T>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(workspace);
    }
}
