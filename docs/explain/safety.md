# 6. Ownership and panics

Tessera sorts records of any type: `String`, `Box<T>`, `&mut T`, structs with destructors. It never requires `Copy`, `Clone` or `Default`. A sort that moves records with raw copies has to make sure that no record is dropped twice, leaked, or read while half-moved. That has to hold even when the user's key function returns inconsistent keys or panics. This page explains the rules that make this work.

## One live owner per record

Records move by bitwise copies between the input slice and scratch memory of type `MaybeUninit<T>`. After a copy, the old bytes are a **stale copy**: they look like a record but are never dropped, borrowed or returned. In the [block partition figure](block-partition.md#step-by-step), stale copies are the grey cells.

At every point, each record has exactly one **live** copy, and the engine always knows which copy it is:

- in the block partition, the bucket chains and then the completion ledger name every live block prefix ([invariants](block-partition.md#invariants));
- in a tile, the `RestoreTile` guard remembers whether the complete set is in the tile or in scratch;
- during insertion, the `Hole` guard holds the lifted moving record and points to the single vacated slot while predecessors shift right ([engine reference](../design/engine.md#panic-safety)).

The key function only ever borrows a live record.

## Inconsistent key functions

A counting pass reads each key twice: once for the histogram and once for the scatter. If the key function returns a different digit the second time, the histogram's bucket sizes no longer match the records sent to each bucket. Two records could then be written to the same slot, and one slot would never be written.

`sort_by_key` — and `sort` when the key type projects through a user-defined `RadixOrder` implementation (directly or inside `Option`, `Reverse`, `Wrapping`, `Saturating` or tuples) — therefore **caches bucket IDs**: during the histogram it stores each record's bucket as a `u16`, and the scatter reads that value instead of calling the key function or projection again. The bucket ranges are disjoint and their sizes match the stored IDs, so every output slot is written exactly once and whole records move without key reconstruction, whatever user code returns. The block partition calls the key function once per record and pass, so it has nothing to cache.

`sort` on trusted built-in keys sorts the keys themselves with Tessera's own encoders, which are deterministic, bijective and cannot panic, so it recomputes keys and stores nothing ([engine reference](../design/engine.md#record-handling)).

An inconsistent key function can therefore produce an unsorted result, but never a lost, duplicated or uninitialized record. The contract also lets the sort panic in that case, as Rust's standard sorts may; the records are then restored as after a [panicking key function](#panicking-key-functions).

## Panicking key functions

A key-function panic propagates only after every live record is back in the input slice:

- **During a block scatter**, the partition guard retains the writers and input-block progress. On unwind its destructor works out how far the pass got from the bucket cursors and the number of input blocks consumed. It then finishes the pass **without calling the key function again**, sending every unread record to bucket 0. The result is a valid, unsorted pass, and the [completion ledger](block-partition.md#completion) copies every record back into the input.
- **During a tile pass**, `RestoreTile` copies the last complete record set back into the tile if it was in scratch. The interrupted pass only wrote stale copies into the other buffer.
- **During an insertion pass**, `Hole` writes the lifted moving record back into the single vacated slot without calling the key function ([engine reference](../design/engine.md#panic-safety)).
- **During a completion callback** (a band finished while cache-hot), ordinary unwinding reaches the completion guard after parallel jobs join. The guard completes unpublished bands without callbacks and never accesses a band already lent to a callback.

Afterwards the slice holds every record exactly once, in an unspecified order.

Every build requires `std`, so this recovery always applies; there is no abort-only variant ([engine reference](../design/engine.md#panic-safety)).

## Where this is tested

The tests in [`rust/tessera-order/tests`](../../rust/tessera-order/tests) and the engine's unit tests cover owned records with drop tracking, `&mut` records under panicking and changing key functions, over-aligned and zero-sized records, and key-function panics at many points of a sort. Miri and AddressSanitizer run them in CI.
