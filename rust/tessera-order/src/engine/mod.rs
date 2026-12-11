// SPDX-License-Identifier: BSD-2-Clause

//! Complete ordering and distribution operations for the algorithm layer.

mod block;
mod key;
mod order;
mod portable_simd;
mod refine;
mod tile;
mod trace;

#[cfg(test)]
mod unwind;

pub mod thresholds;

pub use key::{RadixKey, RadixOrder};
#[cfg(feature = "trace")]
pub use trace::{Event, partition as trace_partition, plan_tile, top_window};

pub(crate) use key::{ByKey, Direct, Unsigned, bit_len};
#[cfg(feature = "rayon")]
pub(crate) use refine::parallel::{
    ParTie, argsort as par_argsort, argsort_with_ties as par_argsort_with_ties, sort as par_sort,
    sort_with_ties as par_sort_with_ties,
};
pub(crate) use refine::{
    MAX_PARTITION_BUCKETS, TieFn, argsort, argsort_with_ties, distribute, order_by_cached_indices,
    select_nth, sort, sort_with_ties,
};
