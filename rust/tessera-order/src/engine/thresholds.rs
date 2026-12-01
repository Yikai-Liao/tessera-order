// SPDX-License-Identifier: BSD-2-Clause

//! Internal engine budgets and representation limits, also exposed to benchmarks.

/// Count ceiling for stable insertion, before accounting for record movement.
pub const INSERTION_MAX: usize = 48;

/// Charge each inversion one comparison plus the inline bytes moved.
#[inline]
pub(crate) const fn insertion_limit_bytes(record_bytes: usize) -> usize {
    const COMPARISON_BYTES: usize = 16;
    let limit = INSERTION_MAX * COMPARISON_BYTES / COMPARISON_BYTES.saturating_add(record_bytes);
    if limit > 16 { limit } else { 16 }
}

/// Insertion leaf ceiling for inline records of type `T`.
#[inline]
pub(crate) const fn insertion_limit<T>() -> usize {
    insertion_limit_bytes(size_of::<T>())
}

/// Default tile budget, in bytes of records.
pub const TILE_BYTES: usize = 64 * 1024;
/// Most records in one tile, so that a `u16` cursor addresses any of them.
pub const MAX_TILE_RECORDS: usize = super::tile::Cursor::MAX as usize;
/// Largest cursor table of a tile-local pass, in bytes.
pub const MAX_CURSOR_BYTES: usize = 32 * 1024;
