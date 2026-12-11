// SPDX-License-Identifier: BSD-2-Clause

//! Consolidated integration tests so Cargo monomorphizes `tessera-order` once across suites.

mod suite {
    mod algorithms;
    mod cached;
    mod conformance;
    #[cfg(feature = "rayon")]
    mod parallel;
    mod prefix;
    mod recovery;
}
