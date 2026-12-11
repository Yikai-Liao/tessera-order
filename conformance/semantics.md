# Ordering semantics

This document defines the ordering, key-encoding, panic and space guarantees shared by Tessera implementations (`stable_sort`, `stable_sort_by_key`, `par_stable_sort` and `par_stable_sort_by_key` remain deprecated Rust aliases for the `sort` and `par_sort` names). Cross-language golden vectors in `conformance/vectors/` record key encodings and stable orderings that the Rust and Go tests check. A published crate or module lacks that directory and skips them; repository CI sets `TESSERA_REQUIRE_VECTORS=1` so a missing file fails.

## Sort contracts

`sort`, `sort_by_key`, `sort_by_cached_key`, and the in-place [Rayon sorting entry points](#rust-rayon-entry-points) order the input by key and keep records with equal keys in their input order. The engine moves records without cloning, dropping or modifying them. Changes made by the caller through a key function are retained.

Stability applies to every equal-key run, including one at the start of an otherwise strictly descending input. Sorting `[(3, a), (3, b), (2, c), (1, d)]` by its numeric key must produce `[(1, d), (2, c), (3, a), (3, b)]`.

## Key extraction

Except for [cached keys](#cached-keys), the key function may be called any number of times per record, in any order. It must return the same key for a record throughout the call to obtain the specified result. As with an inconsistent order in Rust's [`slice::sort_by_key`], inconsistent keys may cause a panic or a normal return without ordering, stability or rank guarantees. Neither outcome loses or duplicates records or causes undefined behavior. Changing keys cannot cause unbounded partition recursion. If argsort returns normally, its output is still a permutation of the source indices (for prefix argsort, provided each tie callback only permutes the index slice it receives).

### Cached keys

`sort_by_cached_key`, like Rust's [`slice::sort_by_cached_key`], evaluates the key at most once per record. Tessera specifies the order: on success it calls the key once per record in input order, unless the slice has fewer than two records or the record type is zero-sized, in which case it makes no calls. The single returned key for each record determines its ordering; the function need not be repeatable.

## Panics and unwinding

Tessera follows Rust's slice ownership guarantee, described in [`slice::sort_by_key`] and [`slice::sort_by_cached_key`]. If a key-function panic unwinds, the panic propagates after the slice again holds every original record exactly once, including changes made through interior mutability. Recovery itself does not call the key function or roll back callback side effects. Record order is unspecified: neither input order nor a sorted or partitioned partial result is guaranteed. These guarantees describe unwinding, not recovery from a process abort.

Argsort never moves the source records. If its key function unwinds, the partial index output is discarded and changes through interior mutability remain visible in the source.

[`slice::sort_by_key`]: https://doc.rust-lang.org/stable/std/primitive.slice.html#method.sort_by_key
[`slice::sort_by_cached_key`]: https://doc.rust-lang.org/stable/std/primitive.slice.html#method.sort_by_cached_key
[`slice::select_nth_unstable_by_key`]: https://doc.rust-lang.org/stable/std/primitive.slice.html#method.select_nth_unstable_by_key

## Key encoding

Each supported key maps to an unsigned integer that covers its encoded bits. Records are ordered by that integer.

| Key type | Encoding |
|---|---|
| `bool` | `0u8` for `false`, `1u8` for `true` |
| `char` | Unicode scalar value as `u32` |
| Unsigned integers | Unchanged |
| Signed integers | The sign bit is flipped |
| `NonZero<T>` (primitive integers) | Same encoding as `T` |
| `Wrapping<K>`, `Saturating<K>` (Rust) | Same encoding and width as `K` |
| `f32`, `f64` | If the sign bit is set, all bits are inverted; otherwise only the sign bit is flipped. This matches Rust's `total_cmp`. |
| 128-bit integers | Compared as a high 64-bit half, then a low 64-bit half. Signed 128-bit keys flip the sign bit of the high half. |
| `Ipv4Addr`, `Ipv6Addr` (Rust) | Network-order address bits as `u32` (32 bits) or `u128` (128 bits) |
| `Duration` (Rust) | 96-bit encoding in `u128`: `(secs as u128) << 32 \| (subsec_nanos as u128)`, with bits 30..32 and 96..128 zeroed |
| `[u8; 1]` … `[u8; 16]` | Big-endian bytes in the narrowest covering unsigned integer, with any unused high bits zeroed |
| `Option<K>` (Rust, for `K` up to 120 encoded bits) | Byte-aligned `(K::BITS + 8)`-bit encoding in the narrowest covering unsigned integer: `0` for `None`, and `(1 << K::BITS) \| encode(k)` for `Some(k)` (presence bit `K::BITS` set to `1` above the `K::BITS`-bit payload, with all bits strictly above bit `K::BITS` zeroed) |
| `Reverse<K>` | All effective bits of the encoding of `K` are inverted |
| Tuples of 2 to 16 fields (up to 128 encoded bits) | Fields are concatenated in order into the narrowest covering unsigned integer, with the first field in the highest bits and any unused high bits zeroed |
| `RadixOrder` projections (Rust) | Same encoding and width as `Self::Key`, evaluated under the [key-extraction contract](#key-extraction) without counted key reconstruction |

### Consequences for floats

The resulting order is: negative NaNs, `-inf`, negative numbers, `-0.0`, `+0.0`, positive numbers, `+inf`, positive NaNs. NaNs of the same sign are ordered by payload.

Applications that need all NaNs to compare equal, or `-0.0` equal to `+0.0`, should normalize the key in the key function, for example by mapping every NaN to one canonical NaN and `-0.0` to `+0.0`.

### Descending order

Descending order is expressed by reversing the key, not by reversing an ascending result. Reversing the result would also reverse the order of equal keys and break stability.

## Space

Implementations document the scratch memory one call needs and fixed-size storage on the stack separately. Each Rust call owns its scratch and releases it before returning or on unwind. Complete in-place sorting of already ordered or constant inputs does not allocate, except with [cached keys](#cached-keys).

The Rust implementation requires `std` and allocates heap scratch through the global allocator. One call needs O(√n) block scratch for a fixed record size and key width, plus storage whose size does not depend on `n`: a tile of records (at least one record), up to two bytes of cached bucket ID per tile record, a probe-key buffer of at most one tile of encoded keys, and cursor tables on the stack, one per tile-local MSD level, with depth bounded by the key width. Node partitions also nest at most once per key bit, whatever the key distribution. [Finishing tiles](../docs/explain/tiles.md) defines the tile and cursor-table sizes.

`sort_by_cached_key` caches every encoded key, O(n) like the standard library's cached-key sort, also for ordered or constant inputs: their order is known only after every key has been evaluated. Ordered inputs need no further storage. When the cached keys vary only within a window that one stable distribution covers, the records move once by that window, with the bound above and no further key storage. Otherwise the engine resolves a stable source permutation using one index per record plus sorting workspace. It releases the cached keys before applying the permutation.

## Serial slice operations

`argsort` and `select_nth` are available without a feature gate. Each has a direct-key form and a `_by_key` form accepting `FnMut(&T) -> K`; the latter does not require `Clone`, `Send` or `Sync` records. Let `S` be a conceptual complete stable sort of the input. Both operations use record identity, not just key equality, to define their results.

- `argsort` returns the source indices in the order of `S`. Equal keys keep increasing source-index order. It allocates O(n) for the output, plus workspace for sorting the indices.
- `select_nth` returns three disjoint mutable borrows: the records before the selected position, the record `S[index]`, and the records after it. Each outer region contains exactly its members of `S`. Equal-key records keep their original relative order throughout the slice. Within a region, the order of records with different keys is unspecified. It uses the full sort's [workspace bound](#space) and allocates no output. As with Rust's [`slice::select_nth_unstable_by_key`], `index >= len` panics, including every index on an empty slice. Tessera checks the index before moving records or calling the key function.
- `sort_by_prefix` and `argsort_by_prefix` (in Rust) order records or source indices stably by a fixed-width `RadixKey` prefix and invoke a caller-supplied `tie` finisher once on each contiguous equal-prefix run of length at least two, already in stable input or ascending source-index order. Singleton and empty groups do not call `tie`. For `argsort_by_prefix` (and `par_argsort_by_prefix`), `tie` must only permute the indices in the sub-slice it receives; overwriting, duplicating or introducing other values invalidates the output permutation. Under an inconsistent `prefix`, `tie` receives disjoint sub-slices of length at least two (holding valid source indices in `0..len` for `argsort_by_prefix`), and unwinding from `prefix` or `tie` preserves every original record in `values` provided `tie` preserves its slice on unwind.
- `sort_bytes`, `sort_by_bytes`, `argsort_bytes` and `argsort_by_bytes` (in Rust) order variable-length byte and UTF-8 string slices stably in lexicographical byte order (`[u8]::cmp`). In-place byte sorting uses the same O(√n) workspace bound (and allocates nothing when the input is already in ascending byte order), while byte argsort allocates the O(n) index output plus O(√n) workspace; see [prefix ties and byte slices](../docs/explain/operations.md#prefix-ties-and-byte-slices) for the prefix encoding and continuation rules.

## Rust Rayon entry points

The optional `rayon` feature exposes `par_sort`, `par_sort_by_key`, `par_sort_by_prefix`, `par_sort_bytes`, `par_sort_by_bytes`, `par_argsort`, `par_argsort_by_key`, `par_argsort_by_prefix`, `par_argsort_bytes` and `par_argsort_by_bytes`. All builds require `std` and use the same `fearless_simd` backend; Rayon is the only optional dependency. Small inputs and one-thread pools use the serial engine; large inputs partition the root across disjoint shards and sort root buckets in the caller's pool. Root completion streams source prefixes directly into exclusive final bands through one ownership ledger, then sorts each completed band. The same ordering, stability and [unwind guarantees](#panics-and-unwinding) apply. Other tasks may continue key evaluation after one task panics. Tasks join and all records are restored before the panic reaches the caller; if multiple tasks panic, which panic propagates is unspecified. The entry points use Rayon's current pool rather than constructing a private pool; see [parallel usage](../docs/guide/getting-started.md#parallel-sorting) and [root completion](../docs/design/engine.md#parallel-root-completion).

With pool width `P`, parallel calls use O(P√n) auxiliary space for fixed record size and key width. Root scratch uses O(√(nP)). Each of at most `R` root-bucket finishers may own serial scratch, including when suspended by a reentrant callback; `R` is the fixed root fan-out, not the worker count. A complete child may use the [bounded parallel tile allowance](../docs/explain/tiles.md#parallel-child-allowance); larger children keep ordinary tiles. Checked-out and cached scratch both count toward the call, and nested public invocations have separate bounds. Direct-key counting adds O(PR) histogram storage. No contiguous n-record output buffer or private bucket staging is allocated for in-place sorting; `par_argsort` and `par_argsort_by_key` allocate the O(n) index output plus the same O(P√n) auxiliary workspace. Rayon runtime storage and thread stacks are separate. In-place sorting records require `Send`, not `Sync`, `Copy` or `Clone`; parallel argsort borrows source records across workers and requires `Sync`, not `Send`, `Copy` or `Clone`. The by-key entry points require `Fn + Sync` rather than `FnMut`; the function need not be `Send` or `Clone`, and key values remain local to each task. Key evaluations may run concurrently and in any order. The serial APIs retain their existing bounds.

## Language adapters

### Go

The Go module in `go/tessera/` follows the ordering, stability, key-encoding and cached-key rules above, with one difference for panics. If a key function panics, the panic propagates and the contents of the slice are unspecified: records may be duplicated or missing, as with the Go standard library's sorting functions. Go's garbage collector makes this memory-safe, so the implementation does not restore records. A normal return, including one under inconsistent keys, leaves every record in the slice exactly once, and a returned argsort is a permutation.

Cached Go sorting retains native compact keys, encoding larger padded key layouts so each observation occupies at most a `Uint128`. Ascending inputs need no index output; otherwise a call may also allocate one source index per record. The callback still runs exactly once per record in input order, except for the documented empty, singleton and zero-sized-record cases. The cache and optional permutation are O(n), in addition to the shared engine's workspace bound.

### Other languages

The planned C++ implementation follows the same ordering rules. The [Python binding](../docs/design/python-binding.md) has its own adapter contract: it sorts every NaN last in both directions, treats `-0.0` and `+0.0` as equal, keeps the original value bits, and evaluates a `key=` function once per element across `list`, `array.array` and `numpy.ndarray`. These rules belong to the Python adapter and do not change the Rust encoding or key-extraction guarantees.
