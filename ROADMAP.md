# Roadmap

This page tracks unfinished work and its acceptance conditions. Current behavior belongs in the [user guide](docs/guide/getting-started.md), the [engine reference](docs/design/engine.md) and [shared semantics](conformance/semantics.md); delete an item when it lands or is rejected, after moving any conclusion later work depends on to its owner.

Pull-request performance acceptance is governed by hosted PR paired benchmarks ([performance changes](CONTRIBUTING.md#performance-changes)), while `main` tracking provides long-term absolute trends ([continuous benchmarks](docs/development/continuous-benchmarks.md#main-long-term-tracking)). Do not keep retroactive acceptance gates against historical pre-0.1 commits; record historical caveats and open trade-offs in [engine evidence](docs/design/evidence.md), and fix remaining deficits against current `main`.

## Engine

<a id="operation-extension-experiment"></a>

### Post-0.2 follow-ups

New capabilities require a concrete consumer and per-PR acceptance:

- **Parallel argsort at 10M:** compare whole `par_argsort` and `par_argsort_by_key` calls, including output allocation, against serial `argsort` and `par_sort` at 10M records in a focused local plan beyond the [hosted cases](docs/development/continuous-benchmarks.md#cases), with serial `argsort` regression checks.
- Remove the revision benchmarks' use of the deprecated 0.1 `stable_*` names once no compared baseline needs them.
- **Exact cached-key facts:** reuse order/variation facts produced during `sort_by_cached_key` collection without regressing `sort`'s root codegen (closure-routed reuse was [closed](docs/design/evidence.md#rejected-or-on-hold)) while preserving descending/near-order completion and the exactly-once contract.
- **Full-key counts:** let complete-key histograms support unique/count outputs without refilling duplicate keys first, preserving outside-bit proofs and float encoding semantics.
- **Read-only small results:** evaluate kth and small-k index outputs with bounded tile-local candidates before adding multiple-prefix scheduling or parallel rank APIs.

### Engine optimizations

Profile main-path bottlenecks across both AVX2 and AVX-512 before adding SIMD kernels; avoid dedicated fast paths that target narrow distributions or perturb small-input codegen ([SIMD evidence](docs/design/evidence.md#simd)).

- **Dense interior `select_nth`:** reduce payload movement without losing existing root fast paths, stability, panic/inconsistent-key safety or the workspace bound (a pre-root 11-bit histogram + three-way `block::partition` was [rejected](docs/design/evidence.md#rejected-or-on-hold)). Done when dense interior selection improves on narrow and wide records without regressing endpoints or full-sort controls.
- **`argsort` packing and extraction:** evaluate packing the full remaining key width within two-pass tile LSD so narrow keys avoid tie lookups, and separately evaluate whether decoupling deterministic uncached tile extraction from bijective count/refill ([direct-key reconstruction rationale](docs/design/evidence.md#reconstruct-direct-keys-from-counts)) pays off on packed index words. (Direct prefill-free preparation was [closed](docs/design/evidence.md#rejected-or-on-hold).)
- **Tiny scalar leaves (`len <= 32`):** close the remaining [short insertion leaf losses](docs/design/evidence.md#short-insertion-leaves) on tiny scalar inputs only with a general mechanism that preserves `random/48` radix wins and `sorted99`/`equal` fast paths.
- **Direct SIMD / forwarding for `NonZero<T>` and restricted-validity keys:** evaluate transparent integer-view forwarding separately from SIMD support, preserving the nonzero invariant without weakening `SimdKey` safety obligations.
- **Cached-key block-sized distribution:** revisit a movement-only block path only if timing or allocation evidence justifies removing the remaining no-op finisher / per-bucket ends.
- **Near-order, sparse-digit, skewed and cross-architecture parity:** investigate remaining deficits (including `par_argsort` skewed huge-tie overhead and cross-architecture SIMD stream-count parity) with general mechanisms against current-head continuous feedback.

### Simplification candidates

Candidates replace specialized mechanisms with more general operations; they are not promises to remove every listed path. The [structure analysis](docs/design/evidence.md#structure-analysis) owns the rationale, shipped simplifications and rejected alternatives. A new candidate lands when one mechanism replaces at least two, satisfies the [hosted performance rule](CONTRIBUTING.md#performance-changes) for every hosted alert, and lists and accepts any additional local loss up to 10% individually (never as a standing budget and never in place of hosted alert acceptance). Preserve ordering, stability, ownership, panic recovery, changing-key progress and the public memory bound.

- **Unified scratch lifecycle:** unify `tile::Scratch`, `block::Buffers` and the parallel workspace pool into one scratch lifecycle (`engine::workspace::Workspace` already pairs the first two); preserve nested/reentrant lifetimes and allocation reuse rather than assuming one buffer per worker.

Do not reopen flat-state removal, fused order/variation, block-only tiles or rejected independent packing, scattered completion and MSD-only tile finishing without a new saving-preserving construction ([evidence](docs/design/evidence.md#structure-analysis)).

### Rayon

- **Parallel `par_argsort` root preparation:** `par_sort` and `par_sort_by_key` parallelize order confirmation, varying-bit wave scans and strict descending reversal in `prepare_parallel`, while `par_argsort` and `par_argsort_by_key` still run root `probe_order` and `resolve_varying` serially on `&[T]`. Done when read-only parallel root preparation improves multi-core `par_argsort` scaling on ordered, constant or narrow-bit inputs under `T: Sync` and `Fn + Sync`, keeps zero workspace heap on already ordered/constant inputs, and does not regress random or serial controls.
- **Unify serial and parallel preparation:** `prepare_parallel` currently mirrors serial `prepare_slice`/`resolve_varying` separately so serial `prepare`/`probe_order` monomorphization stays untouched for short serial sorts (`u64/sorted/48`, `u64/equal/48`). Done when a shared preparation preserves the flat-sample confirmation policy, `T: Send` (without `Sync`) in-place parallel support, zero heap allocation on ordered/constant inputs, and hosted paired benchmarks show no regression on short serial controls or multi-core `par_sort` cases.
- **Wider host/workload coverage:** extend scaling and memory observations to additional hosts, wide records and expensive key extraction as real workloads demand.

## Python binding

The PyO3 binding in `python/` implements `sort`, `sort_inplace`, `argsort`, `partition`, `partition_inplace` and `argpartition` over `list`, `array.array` and N-dimensional `numpy.ndarray` with optional Rayon `threads=` control, synchronized with the Rust crate version; see [design](docs/design/python-binding.md).

Remaining before first release (follow-up PR #352):

- Add Python tag routing (`python/v*`), multi-platform wheel and isolated-sdist verification, and trusted PyPI/GitHub publication workflows.
- Add runnable installed Python public-call benchmarks (`tools compare python`) comparing against standard-library and NumPy references.

Remaining post-0.2 items:

- Validate a free-threaded (no-GIL) buffer access design before advertising free-threaded wheels (`#[pymodule(gil_used = true)]` currently enforces a GIL-enabled interpreter).
- Evaluate zero-callback numeric-field sorting for structured NumPy dtypes if real workloads need faster than `key=` throughput.

## Go

A pure Go port in [`go/tessera/`](go/tessera/), following the [Go rules](go/AGENTS.md); it passes the shared golden vectors.

1. **Hosted validation.** Confirm the simplified implementation and shared benchmark pipeline on the exact PR head. Earlier Go CI runs passed, but the first Go PR has no comparable main baseline. Main tracking and tag publication still need hosted validation before the first `go/tessera/v0.1.0` release; no release tag is part of this PR.

Go preserves clear work and storage savings through one shared engine and bounded representations. Additional specializations need complete-operation Go evidence and their maintenance cost explained.

Current language differences:

- **SIMD coverage.** Go 1.27's portable `simd` package has no lane shuffles, slides or mask-to-bitmask extraction, so the `u16` prefix network and SIMD MSD tile finishing stay scalar. Only order scans over direct fixed-width integer slices are vectorized; `int` and `uint` slices stay scalar because loading them as 64-bit lanes needs a copy or `unsafe` reinterpretation. Revisit when the package gains these operations.
- **Parallel preparation.** Go confirms root order and scans root variation serially, then finishes completed root buckets through ordinary child refinement. Parallel preparation needs complete-operation Go evidence and one shared analysis authority before adding another scheduling mechanism.
- **Sparse whole-order finishing.** Go certifies a sparse permutation only when the surviving background stays in its original positions. If the background must shift, Go uses ordinary refinement, while Rust can merge ordered source spans. See the [Go engine rationale](docs/design/engine.md#go-engine).
- **Sparse-span root partitions.** On 65,536 `f64` records with 16 distinct values, Go is about 7× slower than Rust, compared with about 4× on random floats. The 16 values encode across a 14-bit span, so the root chooses 4,096 buckets and reserves 8 MiB of scratch for a 512 KiB input. Go's typed allocation zeroes that scratch, whereas Rust's `MaybeUninit` scratch is never initialized eagerly. The input also never saturates the key mask, so the variation scan reads every record, and for floats it uses generic encoded-key access instead of a native loop. A CPU profile attributes roughly equal shares to the variation scan, scatter and zeroing. This points to two gaps: the cost model reserves bucket capacity the input cannot fill, and floats lack a native scan loop. It does not justify a new algorithm or an unsafe uninitialized Go buffer. Any fix needs its own complete-operation comparison.
- **Parallel ledger movement** runs under one mutex instead of Rust's per-owner locks; shard scatter and bucket refinement still run in parallel. Split the lock if the benchmarks show movement limiting scaling.

## C++

1. **C++ runner.** Measure the C++ implementation with the shared input specification and native-buffer timing. Add cross-language golden hashes in `conformance/vectors/` and verify them in both generators.
2. **C++17 header-only implementation** for trivially copyable records, with CMake install and a consumer test. Done when it passes the shared vectors and has a direct comparison with Rust.

## Benchmark tooling and investigations

- Add per-operation cross-implementation plans and release coverage (kept manual outside PR timing, which checks adapter builds and output verification only), and evaluate external opponents once approved as dependencies: Polars' stable `arg_sort` and NumPy's stable `argsort` for argsort, and ParlayLib's `counting_sort_inplace` for stable category partition with all offsets.
- Calibrate a structural acceptance lane before relaxing the per-case timing rule ([rationale](docs/design/evidence.md#structural-acceptance-needs-calibration)).
- Populate and validate manual opponent tracking runs on Bare Metal (`main-benchmarks.yml`), confirming timeout headroom (< 300 s per remote job), native runtime images, `glidesort-sqrt` scratch evidence and site rendering on the [implementation comparison](docs/benchmarks/implementations.md).
- Size local paired session sample duration and prepared-memory cap from host RAM and 10M-record runtime; investigate benchmark build invalidation without weakening provenance.
- Let the Rust comparison manifest own the expected memory-case inventory; evaluate one normalized worker request instead of parallel TS/Rust CLI rules; expose structured current-head performance summaries in `status`.
- Validate the [optional local AOT CLI](docs/development/benchmarking.md#optional-local-aot-cli) beyond offline commands (real preparation, frozen binary identity, cleanup, interruption recovery). Keep direct Bun as default and in CI.
- Add cold-cache experiments, more seeds/threshold cases and native-CPU placement controls for source A/B studies as needed.

## Integrations

Rerun the StarRocks and ClickHouse benchmarks against a released crate and link the results from the README. They contain upstream Apache-2.0 code, so they live outside this repository ([rationale](CONTRIBUTING.md#license)).

## Not planned

- A dedicated unstable kernel without a saving-preserving general primitive ([evidence](docs/design/evidence.md#nodes-movement-and-unstable-contracts)).
- Default `(key, index)` auto-projection for wide records, which requires `O(n)` extra heap and violates the public `O(√n)` space contract ([evidence](docs/design/evidence.md#nodes-movement-and-unstable-contracts)).
- vcpkg and Conan packages: on demand after C++ releases.
- A `core`-only build taking scratch from the caller instead of `alloc`: only for a real use case without a global allocator.
