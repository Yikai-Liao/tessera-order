# Getting started

Tessera sorts slices by a fixed-width key (see [key encoding](../../conformance/semantics.md#key-encoding) for supported types and limits). Every operation is stable, runs in linear time for a fixed key width, and accepts records of any type. This guide covers the Rust `0.2` crate (`tessera-order`); a pure Go port sharing the same engine and golden vectors lives in [`go/tessera/`](../../go/tessera/).

## Install

```toml
[dependencies]
tessera-order = "0.2"
```

Tessera needs `std` and Rust 1.89 or newer. It selects supported vector instructions automatically; the only public feature is the optional [`rayon`](#parallel-sorting).

<a id="choose-an-operation"></a>

## Choose an operation

| You want to | Call | Signature |
|---|---|---|
| sort keys in place | `sort` | `(&mut [K])` |
| sort records by a key | `sort_by_key` | `(&mut [T], F)` |
| sort by a prefix key and finish equal-prefix ties | `sort_by_prefix` / `argsort_by_prefix` | `(&mut [T], P, F)` / `(&[T], P, F) -> Vec<usize>` |
| sort UTF-8 strings or byte slices | `sort_bytes` / `sort_by_bytes` | `(&mut [B])` / `(&mut [T], F)` |
| get sorted indices for strings or byte slices | `argsort_bytes` / `argsort_by_bytes` | `(&[B]) -> Vec<usize>` / `(&[T], F) -> Vec<usize>` |
| sort by a key evaluated at most once per record ([exceptions](#partitions-and-groups)) | `sort_by_cached_key` | `(&mut [T], F)` |
| know the sorted order without moving records | `argsort` / `argsort_by_key` | `(&[K]) -> Vec<usize>` / `(&[T], F) -> Vec<usize>` |
| find the record at one rank, such as the median | `select_nth` / `select_nth_by_key` | `(&mut [K], usize) -> (&mut [K], &mut K, &mut [K])` / `(&mut [T], usize, F) -> (&mut [T], &mut T, &mut [T])` |
| sort in place on several threads (`rayon`) | `par_sort` / `par_sort_by_key` / `par_sort_by_prefix` / `par_sort_bytes` / `par_sort_by_bytes` | `(&mut [K])` / `(&mut [T], F)` / `(&mut [T], P, F)` / `(&mut [B])` / `(&mut [T], F)` |
| get sorted indices on several threads (`rayon`) | `par_argsort` / `par_argsort_by_key` / `par_argsort_by_prefix` / `par_argsort_bytes` / `par_argsort_by_bytes` | `(&[K]) -> Vec<usize>` / `(&[T], F) -> Vec<usize>` / `(&[T], P, F) -> Vec<usize>` / `(&[B]) -> Vec<usize>` / `(&[T], F) -> Vec<usize>` |

Fixed-width and `_by_prefix` operations require `K: RadixKey` (implying `Copy + Send + Sync`): serial `_by_key` and `sort_by_cached_key` calls take `F: FnMut(&T) -> K` (`P: FnMut(&T) -> K` plus a tie finisher `F: FnMut(&mut [T])` or `FnMut(&mut [usize])` for `_by_prefix`) with no trait bounds on `T`, while parallel `_by_key` and `par_*_by_prefix` calls take `Fn(&T) -> K + Sync` (and `Fn(&mut [T]) + Sync` or `Fn(&mut [usize]) + Sync`). Byte operations do not use `RadixKey`: `sort_bytes`, `argsort_bytes`, `par_sort_bytes` and `par_argsort_bytes` take `B: AsRef<[u8]>` (such as `&str`, `String`, `&[u8]` or `Vec<u8>`), while `sort_by_bytes` and `argsort_by_bytes` take `F: FnMut(&T) -> &[u8]` (`Fn(&T) -> &[u8] + Sync` for `par_*_by_bytes`) to sort records by any borrowed byte field. Parallel in-place calls require `Send` elements (`T: Send` or `B: Send`), and parallel argsort calls require `Sync` elements (`T: Sync` or `B: Sync`). Every sort and argsort places equal keys in stable input order, while `_by_prefix` calls hand each equal-prefix band to the tie finisher in stable input or ascending source-index order so that finisher determines the final order within the band; see [ordering semantics](../../conformance/semantics.md#space) for workspace and output-memory bounds.

Supported `RadixKey` families are primitive integers (`u8`–`u128`, `usize`, `i8`–`i128`, `isize`), `f32`, `f64`, `bool`, `char`, `NonZero` primitive integers, `Wrapping<K>`, `Saturating<K>`, `Duration`, `Ipv4Addr`, `Ipv6Addr`, fixed-size byte arrays, `Option<K>`, `Reverse<K>`, tuples of supported keys, and custom fixed-width types implementing `RadixOrder`; see [key encoding](../../conformance/semantics.md#key-encoding) for exact encoding rules, width limits, array lengths and tuple limits.

## Sort keys

```rust
let mut values: Vec<i64> = vec![42, -7, 19, -7, 3];
tessera_order::sort(&mut values);
assert_eq!(values, [-7, -7, 3, 19, 42]);
```

## Sort records by a key

```rust
struct Row {
    timestamp: i64,
    name: String,
}

let mut rows = vec![
    Row { timestamp: 30, name: "c".into() },
    Row { timestamp: 10, name: "a".into() },
    Row { timestamp: 30, name: "d".into() },
];
tessera_order::sort_by_key(&mut rows, |row| row.timestamp);
let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
assert_eq!(names, ["a", "c", "d"]);
```

Records with equal keys keep their input order, so `"c"` stays before `"d"`.

The key function may run several times per record, in any order, and must return the same key for a record throughout the call. If it does not, the call may panic or leave the order unspecified, but every record is still in the slice exactly once.

## Descending order

Wrap the key in `Reverse`. Equal keys still keep their input order:

```rust
use std::cmp::Reverse;

let mut rows = vec![(2u32, "first"), (1, "middle"), (2, "last")];
tessera_order::sort_by_key(&mut rows, |row| Reverse(row.0));
assert_eq!(rows, [(2, "first"), (2, "last"), (1, "middle")]);
```

Sorting ascending and then reversing the slice would also reverse the order of equal keys.

## Floats

Floats sort in `total_cmp` order: negative NaNs, `-inf`, negative numbers, `-0.0`, `+0.0`, positive numbers, `+inf`, positive NaNs. To treat every NaN as equal, or both zeros as equal, normalize the key:

```rust
let mut values = [0.5f64, -0.0, f64::NAN, 0.0, -1.0];
tessera_order::sort_by_key(&mut values, |&x| {
    if x.is_nan() { f64::NAN } else if x == 0.0 { 0.0 } else { x }
});
// -0.0 and 0.0 are now equal keys, so they keep their input order.
assert_eq!(values[1].to_bits(), (-0.0f64).to_bits());
assert_eq!(values[2].to_bits(), 0.0f64.to_bits());
assert!(values[4].is_nan());
```

[Keys as unsigned integers](../explain/keys.md) shows how each key type is encoded.

<a id="multi-field-sorting-and-groups"></a>

## Sort by several fields

When the fields fit in a supported tuple ([key encoding](../../conformance/semantics.md#key-encoding)), return them together. Tessera orders tuples lexicographically in one call, and `Reverse` works on individual fields:

```rust
use std::cmp::Reverse;

let mut rows = [(2u32, 30u64), (1, 40), (2, 10), (1, 20)];
// Primary: user ascending; secondary: timestamp descending.
tessera_order::sort_by_key(&mut rows, |r| (r.0, Reverse(r.1)));
assert_eq!(rows, [(1, 40), (1, 20), (2, 30), (2, 10)]);
let counts: Vec<_> = rows.chunk_by(|a, b| a.0 == b.0)
    .map(|group| (group[0].0, group.len())).collect();
assert_eq!(counts, [(1, 2), (2, 2)]);
```

After sorting, `chunk_by` walks contiguous groups whenever its equality matches the sort key or a leading prefix of a tuple key. Here it compares only the primary user field (`a.0 == b.0`), not the whole tuple, so each user forms one group with its timestamps still descending.

When the combined fields exceed the [tuple limit](../../conformance/semantics.md#key-encoding), `sort_by_prefix` orders the primary prefix once and finishes only equal-prefix bands (`len >= 2`), avoiding a second full-slice pass when prefixes are mostly distinct:

```rust
let mut events = [(2u128, 30u64), (1, 40), (2, 10), (1, 20)];
tessera_order::sort_by_prefix(
    &mut events,
    |e| e.0,
    |ties| tessera_order::sort_by_key(ties, |e| e.1),
);
assert_eq!(events, [(1, 20), (1, 40), (2, 10), (2, 30)]);
```

## Sort strings and byte slices

`sort_bytes`, `sort_by_bytes`, `argsort_bytes` and `argsort_by_bytes` sort UTF-8 strings (`&str`, `String`) and arbitrary byte slices (`&[u8]`, `Vec<u8>`) stably in lexicographical byte order with O(√n) workspace:

```rust
let mut words = ["tessera", "radix", "rad", "radix", ""];
tessera_order::sort_bytes(&mut words);
assert_eq!(words, ["", "rad", "radix", "radix", "tessera"]);
```

<a id="index-output-and-chunks"></a>

## Get sorted indices

`argsort` and `argsort_by_key` leave the source in place and return the indices in stable sorted order:

```rust
let source = [(2u32, "first"), (1, "middle"), (2, "last")];
assert_eq!(tessera_order::argsort_by_key(&source, |r| r.0), [1, 0, 2]);
```

<a id="partial-sorting-and-selected-ranks"></a>

## Select one rank

`select_nth` and `select_nth_by_key` place the record at a zero-based rank and return the records before it, the record itself and the records after it. The answer is the one a full stable sort would give, including when equal keys straddle the rank, and both sides keep input order among equal keys. An out-of-range index panics before any record moves.

```rust
let mut rows = [(2u32, "first"), (1, "middle"), (2, "last")];
let (before, selected, after) = tessera_order::select_nth_by_key(&mut rows, 1, |r| r.0);
assert_eq!(before, [(1, "middle")]);
assert_eq!(*selected, (2, "first"));
assert_eq!(after, [(2, "last")]);
```

<a id="partitions-and-groups"></a>

## Group by a cached key

`sort_by_cached_key` calls the key function at most once per record: once each, in input order, unless the slice has fewer than two records or the records are zero-sized, which need no calls. Use it when the key is costly or must not run twice. Grouping by a small category is its best case: when the keys differ only in a few bits, the records are distributed in one pass.

```rust
let mut jobs = [(2, "a"), (0, "b"), (2, "c"), (0, "d")];
tessera_order::sort_by_cached_key(&mut jobs, |job| job.0 as u8);
let groups: Vec<_> = jobs.chunk_by(|a, b| a.0 == b.0).map(<[_]>::len).collect();
assert_eq!(groups, [2, 2]);
```

## Parallel sorting

Enable the `rayon` feature for `par_sort`, `par_sort_by_key`, `par_argsort` and `par_argsort_by_key`:

```toml
[dependencies]
tessera-order = { version = "0.2", features = ["rayon"] }
rayon = "1.10"  # only to configure a custom pool
```

They run in Rayon's current pool; `install` selects another:

```rust
let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
let mut records = [(2u32, "first"), (1, "middle"), (2, "last")];
pool.install(|| tessera_order::par_sort_by_key(&mut records, |record| record.0));
assert_eq!(records, [(1, "middle"), (2, "first"), (2, "last")]);
```

Small inputs and one-thread pools run serially, and sorted or constant inputs need not get faster with more threads. See the [Rayon entry-point contract](../../conformance/semantics.md#rust-rayon-entry-points) for record and key-function bounds and memory guarantees.

## When to use something else

- **An arbitrary comparator without a monotone key prefix**: use `slice::sort_by`. A pure black-box comparator cannot be turned into radix digits.
- **No allocator**: Tessera needs O(√n) scratch memory.

## Versions

0.1 has only the four full sorts, named `stable_sort`, `stable_sort_by_key`, `par_stable_sort` and `par_stable_sort_by_key`, and supports primitive integers, `f32`, `f64` and `Reverse`. 0.2 renames the sorts (keeping the old names as deprecated aliases) and adds cached-key sorting, serial and parallel argsort, selection and the remaining key types (`bool`, `char`, `NonZero` integers, byte arrays and tuples). 0.x minor releases may still change the API; see the [roadmap](../../ROADMAP.md).

### Migrate from earlier development snapshots

These functions appeared only in development checkouts before 0.2. For `_by_key` variants, use the keyed operations with the same substitutions.

| Earlier API | Replacement |
|---|---|
| `partition` | `sort_by_cached_key(&mut records, \|r\| !predicate(r))` puts matches first and preserves order on both sides. Count matches during extraction to find the split. If the predicate must run for every record, handle slices shorter than two and zero-sized records separately. Cached sorting stores one key per record. |
| `k_smallest`, `k_largest` | Sort and take `[..k]`, sorting by `Reverse` for the largest. When `0 < k < len`, you can instead select rank `k` and sort the returned `before` slice, using the reversed order in both calls for the largest. |
| `partial_sort`, `select_nth_many` | Sort once, then take the range or read the positions. For one position, use `select_nth`. |
| `sort_chunks` | Sort each of `records.chunks_mut(chunk_len)`, including a short final chunk. Pass `&mut key` to each call if the extractor is stateful. |

## Exact guarantees

The [ordering semantics](../../conformance/semantics.md) state every contract: [serial operations](../../conformance/semantics.md#serial-slice-operations), [cached keys](../../conformance/semantics.md#cached-keys), [the parallel entry points](../../conformance/semantics.md#rust-rayon-entry-points), panics and memory.
