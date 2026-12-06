# Python binding design

The PyO3 binding in `python/` exposes Tessera's stable ordering to Python. [Releasing](../../RELEASING.md) owns package versions, tags and publication; `__version__` reports the Python package version and `__core_version__` the embedded Rust crate version.

## Public contract

All functions accept `a`, `axis=-1` and keyword-only `descending=None`, `key=None`, `threads=1`. The three partition functions also require `kth` after `a`.

The API deliberately exposes the six Tessera operations directly instead of mirroring NumPy's `kind`, `order`, `stable` and `out` keywords. Tessera always provides stable ordering, structured-field ordering is supplied through `key=`, and mutation has explicit `*_inplace` functions; accepting inert NumPy options or adding a second output protocol would create compatibility surface without another ordering capability.

| Function | Result |
|---|---|
| `sort` | Sorted copy |
| `sort_inplace` | Sorts input in place; returns `None` |
| `argsort` | Stable source indices |
| `partition` | Copy with requested ranks in sorted position |
| `partition_inplace` | Partitions input in place; returns `None` |
| `argpartition` | Source indices partitioned around requested ranks |

Supported containers are `list`, standard-library `array.array` and optional `numpy.ndarray`. Value copies preserve the container category and dtype/typecode; index results are `list[int]` for lists/arrays and `np.intp` ndarrays for NumPy. NumPy outputs retain shape except when `axis=None`, which returns a one-dimensional result. Lists preserve original object identities and equal-key order.

- `axis` selects a lane. Lists and standard-library arrays accept `0` and `-1`; NumPy accepts `[-ndim, ndim)`. `None` uses logical C-order, including scalar and broadcast arrays. In-place operations reject `None` with `TypeError`. Invalid integer axes raise `ValueError`; booleans raise `TypeError`.
- `kth` accepts an integer or sequence, with negative ranks counted from the lane end. Ranks are deduplicated; an empty sequence is a no-op. Out-of-bounds ranks, including ranks on empty lanes, raise `ValueError`; booleans raise `TypeError`. Requested ranks and equal-key stability match the sorted order without requiring a full sort.
- `descending` accepts `None`/`False` for ascending and `True` for descending; other values raise `TypeError`. It changes key order rather than reversing the result. NaNs remain last in both directions, including partition ranks.
- `key` is `None` or callable. Without a callable, lists accept numeric values; arrays accept signed/unsigned 8/16/32/64-bit integers and float32/64. A callable enables arbitrary list elements, array typecodes and NumPy dtypes, including structured, object and custom dtypes. Each successful call evaluates exactly one numeric key per element; radix passes never invoke Python.
- `threads=1` uses the serial engine, `None` the Rayon global pool respecting `RAYON_NUM_THREADS`, and integers `>=2` a single cached pool of that width. Booleans raise `TypeError`; integers below one raise `ValueError`. Numeric lanes are visited serially; each lane's engine work can run in parallel.

Importing the package and using lists/standard-library arrays never imports NumPy. Unsupported containers, dtypes, keys and layouts raise explicit exceptions; there is no comparator fallback. The package includes PEP 561 stubs.

## Numeric keys

Python integers widen losslessly through `i64`, `u64`, `i128` and `u128`. Values outside those ranges, or negative keys mixed with unsigned values above `i128::MAX`, raise `OverflowError`. Mixed integer/float keys raise `TypeError` unless explicitly normalized, for example with `key=float`. Strings, `Decimal`, `Fraction` and arbitrary comparison objects are not numeric keys; extended-precision floating keys require explicit conversion.

Floating ordering differs from Rust's bitwise `total_cmp`: signed zeros are equal, all NaNs are last in either direction, equal keys retain source order, and movement preserves original bits including NaN payloads. The adapter normalizes only keys. Ordinary finite/infinite values use monotonic unsigned encodings; descending inverts that encoding, and NaNs use the maximum key in either direction. Slices without NaNs or mixed signed zeros can use the engine's direct SIMD path, including transparent `Reverse<T>` for descending order.

## Dependency boundaries

PyO3 owns buffer exports and primitive type/alignment validation; rust-numpy supplies actual ndarray metadata; NumPy owns traversal, conversion, snapshots, dtype movement and overlap analysis. Tessera owns ordering and selection. The binding maintains no general buffer-format grammar, multidimensional layout engine or exact overlap solver.

NumPy adapters use a base `ndarray.view` throughout, so subclass properties, indexing and buffer hooks cannot substitute another storage source. `moveaxis`, basic lane indexing and `ravel("C")` cover NumPy-supported dimensionality/axes, positive and negative strides, unaligned input and broadcast reads. NumPy `nditer` over a broadcast scalar streams coordinates with state bounded by dimensionality; basic indexing retains input-backed callback records in C order without iterating storage a callback may resize. Streaming lane views avoids retaining a view object for every lane. Typed Rust `ndarray` views are unnecessary and would add their element-stride/dimension constraints.

`buffer.rs` executes one aligned, native-endian, contiguous numeric lane through `PyUntypedBuffer`. Such writable in-place lanes sort directly in existing storage. NumPy converts other lanes to native aligned scratch and uses `copyto` for writeback, preserving destination byte order. Scalar NumPy inputs become one-dimensional lanes before export, avoiding PyO3 0.30's rejection of scalar buffers with null shape/strides. Standard-library arrays use base descriptors for storage and copying, including platform-dependent integer widths.

In-place NumPy operations require writable, non-overlapping storage. Contiguous arrays need no further proof. Other arrays use NumPy's exact `shares_memory` analysis between adjacent halves of each nontrivial axis; detected overlap raises `ValueError`.

Callable-key paths own independent snapshots before extraction. NumPy-authorized opaque `void` views preserve complete record bytes, including padding; reference-bearing/custom dtypes use NumPy's lifecycle-aware operations. Per-lane `take` and `copyto` apply Tessera's indices without a custom record mover or high-dimensional advanced indexing. Standard-library array records use byte slicing/joining and `frombytes` to preserve signaling NaN bits that scalar conversion could change. Lists retain strong references to original objects.

Single-rank selection delegates directly to the core. Multiple ranks refine disjoint slices around median requested ranks. This remains adapter code because the core's public interface exposes single-rank selection; a shared multi-rank API needs separate review.

## Mutation, ownership and threads

Callbacks may have side effects; failures never roll those effects back. Before writeback, adapters compare live input against snapshots and raise `ValueError` on detected changes. Lists check lengths around callbacks and element identities before writes; arrays compare base length/bytes; NumPy compares actual metadata and record bytes or dtype-aware fields/object identities. Writability is rechecked after callbacks. No array export survives a callback, allowing resize detection instead of export-induced failures.

PyO3 pins numeric storage until all Rust borrows end. Adapters establish writable, disjoint lanes before mutable borrowing. Numeric kernels hold the GIL on the calling thread until Rayon workers join; workers use pure Rust and never acquire the GIL. Owned key/index ordering can detach from the GIL. Callers must exclude simultaneous foreign C-level access to the same storage, including NumPy operations that release the GIL.

The module requires a GIL-enabled interpreter (`gil_used = true` and an import-time check when available). After POSIX `fork`, cached pools are replaced by child-local pools without dropping inherited parent pools; global-pool requests also become child-local when needed, respecting `RAYON_NUM_THREADS` or available parallelism.

## Space and validation

Contiguous native in-place sorting retains core O(√n) auxiliary data storage, or O(P√n) with P workers. Converted layouts add O(lane_len) numeric data scratch; traversal metadata is bounded by dimensions. Value copies add O(n) output, index operations add O(n) indices, and callable-key/list operations retain O(n) snapshots, keys, indices and movement storage. NumPy owns overlap-analysis and conversion workspace; the whole package does not claim the core's memory bound.

The repository's [benchmark commands](../development/benchmarking.md#python-public-calls) include installed Python public-call comparisons against standard-library/NumPy references. Repository tooling owns invocation and logs; pyperf owns measurement and results. The shared Rust engine verdict remains separate from Python call costs, including allocation, conversion and writeback.

The standalone Cargo package is excluded from the root workspace and built by maturin. Release wheels cover Python 3.9/3.10 separately and use cp311-abi3 for 3.11+, with NumPy optional at runtime. [CI](../development/ci.md) owns validation coverage and [releasing](../../RELEASING.md#workflows) owns wheel/sdist verification and publication.
