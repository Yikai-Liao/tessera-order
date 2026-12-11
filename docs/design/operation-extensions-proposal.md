# Operation extensions proposal

This page owns the public operation admission rules and the record of rejected or unadmitted candidates; the [user guide](../guide/getting-started.md), [ordering semantics](../../conformance/semantics.md), [engine reference](engine.md) and [roadmap](../../ROADMAP.md#operation-extension-experiment) own shipped entry points, contracts, implementation boundaries and open work.

## Release surface alignment

Admit a public operation only when a mature precedent establishes its **name, parameters, and result** together (including what is returned and what happens to the input), with Tessera's stable tie order stated as a small delta from that precedent under [key encoding](../../conformance/semantics.md#key-encoding). When conventions differ on parameters, mutation or return value, keep the mechanism private rather than choosing a public signature to fit the engine.

An addition must also save work that a composition of existing calls or the standard library cannot, and reuse an existing engine operation without exposing a second planner, workspace or movement protocol. Stability remains the default (`stable_sort`, `stable_sort_by_key`, `par_stable_sort` and `par_stable_sort_by_key` stay deprecated aliases for the `sort` and `par_sort` names); reserve `_unstable` for a genuinely weaker tie contract.

The following families were removed before 0.2 because a familiar term did not establish a single contract ([migration guide](../guide/getting-started.md#migrate-from-earlier-development-snapshots), [serial baseline](evidence.md#serial-slice-operation-baseline), [category baseline](evidence.md#stable-category-partition-baseline)):

| Family | Ambiguity |
|---|---|
| Predicate partition | [Rust's `Iterator::partition`](https://doc.rust-lang.org/std/iter/trait.Iterator.html#method.partition) takes a predicate and returns two collections; [NumPy's `partition`](https://numpy.org/doc/stable/reference/generated/numpy.partition.html) takes ranks and returns a reordered copy, while the draft Tessera calls mutated a slice or exposed an internal fan-out limit. |
| Top-k | [`itertools::k_smallest`](https://docs.rs/itertools/latest/itertools/trait.Itertools.html#method.k_smallest) takes a count and returns a sorted `Vec`, whereas mutating a slice into a sorted prefix and unsorted remainder is a separate contract choice. |
| Partial sort | [C++ `partial_sort`](https://eel.is/c++draft/partial.sort) specifies a prefix ending at `middle`, while [Rust's experimental version](https://doc.rust-lang.org/std/primitive.slice.html#method.partial_sort_unstable) takes an arbitrary rank range that must distinguish an empty range from a membership cut. |
| Multiple selection | NumPy accepts a sequence of ranks and returns an array, whereas an in-place batch call must decide duplicate/unsorted rank semantics and return shape. |
| Chunk sorting | Fixed `chunk_len` must choose short-tail behavior ([`chunks_mut` versus `chunks_exact_mut`](https://doc.rust-lang.org/std/primitive.slice.html#method.chunks_mut)), while an offset list describes variable-length segments. |

Unadmitted candidates and deferred directions:

| Candidate | Reason |
|---|---|
| `par_sort_by_cached_key` | Rayon has the name, but the engine lacks parallel cached-key distribution; revisit only with an expensive-key consumer. |
| Index selection (NumPy `argpartition`) | Building every index to return one rank saves little; waits for [read-only small results](../../ROADMAP.md#operation-extension-experiment). |
| `par_select_nth` | No precedent; single-rank selection is bandwidth-bound and already skips unrelated bands. |
| `sort_unstable` | A radix engine saves nothing by dropping stability, so the name would not denote a weaker contract. |
| Unique values and counts | No Rust slice precedent fixes the result shape; waits for a consumer of [full-key counts](../../ROADMAP.md#operation-extension-experiment). |
| Variable-length keys in Go and Python | Rust ships [prefix-tie continuation and byte-slice sorting](../guide/getting-started.md#sort-strings-and-byte-slices) ([ordering semantics](../../conformance/semantics.md#serial-slice-operations), [explanation](../explain/operations.md#prefix-ties-and-byte-slices)); Go and Python bindings remain scoped to fixed-width keys. |

Incremental prefix sessions (retaining only completed range and progress facts across calls under a concrete workload and state bound), external sorting and Wavelet matrix construction remain separate future work.
