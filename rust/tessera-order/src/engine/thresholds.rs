// SPDX-License-Identifier: BSD-2-Clause

//! Internal engine budgets and representation limits, also exposed to benchmarks.

/// Count ceiling for stable insertion, before accounting for record movement.
pub const INSERTION_MAX: usize = 48;

const INSERTION_COMPARISON_BYTES: usize = 16;

/// Charge each inversion one comparison plus the inline bytes moved.
pub(crate) fn insertion_limit<T>() -> usize {
    (INSERTION_MAX * INSERTION_COMPARISON_BYTES / (INSERTION_COMPARISON_BYTES + size_of::<T>()))
        .max(16)
}

/// Byte-parameterized insertion ceiling for figure trace queries (`feature = "trace"`).
#[cfg(feature = "trace")]
pub(crate) fn insertion_limit_bytes(record_bytes: usize) -> usize {
    (INSERTION_MAX * INSERTION_COMPARISON_BYTES
        / INSERTION_COMPARISON_BYTES.saturating_add(record_bytes))
    .max(16)
}

/// Default tile budget, in bytes of records.
pub const TILE_BYTES: usize = 64 * 1024;
/// Most records in one tile, so that a `u16` cursor addresses any of them.
pub const MAX_TILE_RECORDS: usize = super::tile::Cursor::MAX as usize;
/// Largest cursor table of a tile-local pass, in bytes.
pub const MAX_CURSOR_BYTES: usize = 32 * 1024;
