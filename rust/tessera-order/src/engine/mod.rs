// SPDX-License-Identifier: BSD-2-Clause

//! Complete ordering operations for the algorithm layer.
//!
//! Callers choose an extractor (`Direct` or `ByKey`) and invoke one of the
//! engine's complete ordering entry points. The engine owns planning, scratch,
//! stable movement and restoration: each operation returns or unwinds with
//! every record back in its slice.

mod block;
mod distribution;
mod key;
mod order;
mod portable_simd;
mod refine;
mod tile;
mod trace;
mod workspace;

#[cfg(test)]
mod unwind;

pub mod thresholds;

pub use key::RadixKey;
#[cfg(feature = "trace")]
pub use trace::{Event, partition as trace_partition, plan_tile, top_window};

pub(crate) use distribution::sort_cached;
pub(crate) use key::{ByKey, Direct};
#[cfg(feature = "rayon")]
pub(crate) use refine::parallel::{argsort as par_argsort, sort as par_sort};
pub(crate) use refine::{argsort, select_nth, sort};
