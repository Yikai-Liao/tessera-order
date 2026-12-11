# Engine reference

This page owns the engine's code boundaries and invariants in `rust/tessera-order`. Routing rules, thresholds and their reasons live on the [explanation pages](../explain/index.md); [engine evidence](evidence.md) keeps failed experiments and open measured losses.

Full sorting and single-rank selection share node planning, leaf finishing and stable block movement. Selection can skip refinement of bands that do not contain the requested rank. Cached-key sorting can use stable distribution without ordered refinement.

## Vocabulary

| Term | Meaning |
|---|---|
| Key | The unsigned integer a record sorts by. Signed integers, floats and `Reverse` keys are encoded into unsigned keys whose integer order is the requested order. |
| Digit | A window of key bits handled by one pass: a shift and a width. |
| Subproblem | An exclusive record slice, candidate key bits and a requirement to finish all positions or one local rank. A completed digit leaves the mask even if a key function changes its answers. |
| Bucket | A logical, stable classification group. It may span physical blocks; once complete it is a contiguous subproblem, not necessarily a task or a tile. |
| Block | A physical storage and ownership-transfer unit of the stable partition. Its size and metadata costs belong to the block mechanism. |
| Node | A subproblem larger than the tile capacity, split by a stable block partition or by existing ordered runs. |
| Tile | A subproblem within a record capacity derived once from the byte budget; routing compares lengths, not bytes. [Tiles](../explain/tiles.md) defines the budget. Tiles finish in scratch memory. |
| Cursor table | One `u16` position per bucket of a tile pass, bounded by the tile and cursor budgets. |

## Knowledge boundaries

`src/lib.rs` documents the crate and reexports its public API. `src/algorithms.rs` and its submodules implement the public ordering operations. They supply extractors or build index and key buffers; they do not assemble rank requests, manage engine workspace or name movement modules. The private `engine/` module resolves complete sorts, rank cuts, source permutations and cached distributions. With Rayon it also provides `par_sort` and `par_argsort`. `engine/mod.rs` reexports these operations without forwarding calls or a policy trait. The paths below are relative to `src/engine/`.

Keeping every module at crate root allowed an adapter to depend on a block directory or a tile guard. The module boundary removes that dependency possibility without changing execution. A separate public engine crate would force lifetime, extractor and allocation contracts to stabilize before the current consumers have established them; that remains deferred.

The [Rust architecture policies](../development/ci.md#rust-architecture-policies) check this boundary in CI.

| Owner | Complete responsibility | Consumers need to know |
|---|---|---|
| `../algorithms.rs` | Expose serial sort, prefix-tie continuation, argsort and selection through the engine operations | Their public contracts, key extractors and tie finishers |
| `../algorithms/bytes.rs` | Encode 15-byte + clamped-length `u128` prefixes, skip shared common prefixes and schedule bounded-depth / O(√n) iterative byte-slice sorting over `*_by_prefix` | Complete prefix-tie sort and argsort operations, not internal tile or block state |
| `../algorithms/cached.rs` | Cache encoded keys, detect order and variation, and choose distribution or an index permutation | Complete distribution or sort, not their scratch or intermediate boundaries |
| `../algorithms/parallel.rs` | Define the feature-gated parallel sorting, prefix-tie and argsort APIs and their record and extractor bounds | Complete parallel sort and argsort, not their scheduling or ownership transfer |
| `refine.rs` | Reusable `Workspace` (`tile::Scratch` + `block::Buffers`), finite-category `distribute`, bounded `KeySample` and executable `NodePlan` decisions, `TieSink` leaf tie dispatch (`()` for fixed-width sorts), selection bounds, rank projection, root preparation, default tile budget, candidate-bit progress, 128-bit `KeyHalf` narrowing (`key.rs`) and ordered refinement | Final band ranges and complete partition, distribution and finishing operations |
| `order.rs` | Direct-key `DirectKeys` SIMD dispatch (`>= SIMD_MIN`) and scalar ascending, descending, equality and candidate-masked variation scans, plus stable insertion loops | Extractors supply keys or `DirectKeys` function tables; callers invoke one unified entry per scan or insertion pass |
| `tile.rs` | Capacity, complete leaf digit planning (`TilePlan`, `plan_digits`), scratch allocation, cached classification, counting passes and restoration | Finish a cursor-bounded slice; no raw pointer, cursor layout or guard crosses the boundary |
| `block.rs` | Physical block storage, stable bucket chains, `SyncMode`-parameterized serial/parallel relocatable-source ledger (`descriptor_bytes`), sharded scatter, completion and recovery | A `Classify` bucket per record goes in; bucket boundaries and completed bands come out |
| `refine/spans.rs` | Discover a bounded sparse permutation and apply its contiguous spans | Every long span belongs to one monotone source sequence. Key evaluation ends before record movement starts. |
| `refine/parallel.rs` | Shard count, task scheduling, scratch pooling and parallel argsort prefix packing/tie refinement for the shared decisions | Exclusive bucket borrows and the planner's decision, not a second cost model |

A change to sampled occupancy or a leaf estimate stays in planning and does not touch record movement. A change to tile scratch layout stays with its counting and recovery operation. Tile cursor size, record capacity, alignment padding and table capacity derive from the cursor type and the shared byte budget, and planning consumes those facts. Block metadata costs are derived beside the physical representation (`block::descriptor_bytes::<Serial>()`), not copied into the strategy model.

## Category distribution

When the [cached keys](../../conformance/semantics.md#cached-keys) vary only within one distribution's bit window, that window already determines final key order. `engine::distribute` bypasses ordered refinement and classifies each record's window at its bit offset once in input order, so `sort_by_cached_key` replays its cached keys by call count without calling the user's extractor again. Wider keys take the adapter's index-permutation path.

A bounded tile uses `Scratch::counting_passes`: one counting pass with the existing cached-ID storage and restoration guard, discarding the cursor ends. A larger input uses `block::partition` and returns after every band retires. That shared operation still builds the ends and invokes a band finisher for full refinement; distribution discards the ends and supplies a no-op finisher. Neither path returns boundaries to the cached-key caller.

## Cost model

The planner keeps exact facts, advisory estimates and empirical budgets apart. A bucket-table entry, a record pass and a parallel task have different costs, and no unmeasured weight converts between them.

| Decision | Facts and constraints | Estimate or empirical policy |
|---|---|---|
| Flat digit plan | Remaining varying positions and maximum width | Fewest passes, then fewest table slots over legal splits |
| Tile table width | Cursor size and actual tile bytes | A minimum width and a bucket-per-record cap |
| Tile MSD versus LSD | Width-bounded windows over remaining bits and direct-key SIMD eligibility | Finish short flat plans or override two-pass LSD with one MSD pass per [tile digit planning](../explain/tiles.md#digit-planning); otherwise partition the highest digit and inspect actual children |
| Node digit width | Tile capacity and block fan-out limit | Target children of a fraction of a tile; widen a concentrated digit using sampled occupancy |
| Equality partition | Repeated complete keys in the bounded sample | A sample-share threshold, sampled only on nodes of several tiles |
| Block size | Metadata bytes, bucket count, record size and input length | Storage owns its balanced-memory formula, scale and floors |

The values are on the [routing](../explain/routing.md), [tile](../explain/tiles.md) and [block partition](../explain/block-partition.md) pages.

Node samples choose partitions; they never certify ownership, equality of actual records or recursion completion. Tiles do not sample: full child scans restrict actual variation to the remaining candidate mask, and constant children finish after that scan. Execution and scheduling consume decisions without reproducing the planner's thresholds.

## Pipeline

| Stage | Rule and rationale | Code owner |
|---|---|---|
| Order probe, budgeted insertion, varying bits, constant and flat inputs | [Routing an input](../explain/routing.md) | `refine.rs` |
| Child order, equality, run, contiguous and two-run packed (`key::PackedRuns`) top-digit partitions, counted window | [Nodes and tiles](../explain/routing.md#nodes-and-tiles) | `refine.rs` |
| Stable block partition, completion ledger, block size | [The block partition](../explain/block-partition.md) | `block.rs` |
| Tile leaves, digit planning, cached bucket IDs | [Finishing tiles](../explain/tiles.md) | `tile.rs` |
| Key encoding and digit meaning; varying-bit scans | [Keys as unsigned integers](../explain/keys.md) | `key.rs`; `order.rs` |

A stage's rule changes on its page, in the code and in the page's model together. Structural facts across stages:

- `prepare` owns in-place serial roots, while index roots probe order and varying bits directly on `values` before materializing indices: serial `order_indices` runs `insertion_probe` within a single index tile and `SourceOrder::for_node` on larger inputs before scattering into uninitialized capacity, whereas eligible `par_argsort` calls pack prefix words directly after order and variation probes without insertion or sparse-source admission; in-place parallel roots and deferred parallel children use `prepare_parallel` (sharing `sample_order_pairs`, `insertion_probe` and `finish_ordered` while preserving serial `prepare`/`probe_order` IR). Parallel preparation confirms order by recursive bisection over disjoint `&mut [T]` leaves after a `<= 64`-record serial prefix check catches early inversions (reusing serial `confirm_order`; called only after pair sampling passes, on flat-sampled nonconstant slices or below `ORDER_SAMPLE_MIN_LEN`, bounded by one `confirm_order` call on the prefix plus one per leaf and two boundary reads per confirmed leaf, `<= n + 65 + 3 * leaves` total scalar extractor calls), scans varying bits in 4x growing parallel waves (`scan_varying_waves`, shared with `par_argsort` huge-tie unmasking; extra reads past a serial early exit at `k` stay within one wave), and reverses strictly descending slices in tile-sized mirrored leaves without heap allocation. `insertion_probe` owns insertion eligibility, its window and budget, including contract-appropriate finishing for small inputs.
- `finish_ordered` owns ascending completion and strict or stable descending reversal, for the root probe, deferred flat confirmation and partition children.
- Serial root, node-child and tile-child variation share `order::scan_varying_bits` (dispatching `DirectKeys::bits` SIMD scans for direct keys `>= SIMD_MIN` and scalar batches for user callbacks), and constant-middle checks share `order::confirm_equal`; key digit windows have one representation in `key::Digit`.
- Serial and parallel execution consume one `NodePlan` decision once. Parallel roots shard equality and digit partitions; an existing-run split runs serially without resampling.
- A `Direct` extractor on a `RadixKey::TRUSTED` self-key (exposing `DirectKeys::count`) may finish a covering digit by counting, because every trusted built-in encoding is a bijection on bit patterns; `PrefixWords` sets `Extract::DIRECT` (implying `Extract::PURE_KEY`) for uncached deterministic passes and `usize` SIMD finishing on packed `[prefix | index]` words while omitting `DirectKeys::count` to decline counted reconstruction, trusted `Indexed` extractors inherit `Extract::PURE_KEY` without `DIRECT` for uncached deterministic tile passes, and `ByKey` as well as untrusted `RadixOrder` projections leave `PURE_KEY` false and cache classifications.
- Scratch is created only after the root fast paths, so confirmed ordered and constant inputs never allocate.

## Ordered rank requirements

`sort` and `select_nth` share private ordered refinement. The requirement is either `All` or `Nth(index)`, with the index local to the current slice. Selection validates the root index before mutation or key calls, then returns three disjoint borrows after refinement. For argsort and wide-window cached-key sorting, `refine/indices.rs` owns the stable source permutation. Argsort requests indices and cached-key sorting applies spans or cycles to records. See [argsort](../explain/operations.md#argsort).

A rank in a root larger than one tile can finish from a one-sided boundary or a bounded ordered end. A serial finisher can resolve a node with a dominant key or, in a full sort, sparse inversions as source spans instead of partitioning it. See [sparse source order](../explain/routing.md#sparse-source-order) and [selection shortcuts](../explain/operations.md#select-one-rank).

`Requirement::project` keeps `All` for every nonempty band. For `Nth`, it keeps only the band containing the rank and subtracts that band's start. Projection uses final parent-relative ranges, independent of callback order; for existing runs these are the ranges after rotation. An equal-key band is already finished: its stable movement establishes ranked identity within the band.

Every partition completes movement for every band. Only further analysis and finishing may be skipped. Node planning does not depend on the requirement, and requested tiles still finish with the complete insertion, counting or LSD/MSD sort. Root preparation can also finish more than the selected position. Prepared key facts and child candidate masks pass directly to execution. A serial invocation reuses one workspace internally; parallel tasks borrow capacity from their invocation-owned pool.

## Parallel root completion

With the optional `rayon` feature, in-place parallel sorting uses the serial engine below the [parallel layout](../explain/block-partition.md#parallel-roots)'s byte threshold or in a one-thread pool, and larger roots use `prepare_parallel` (see [Pipeline](#pipeline)) before `sort_root`; `par_argsort` applies its own index-tile and record-or-index byte eligibility gate, probes order and varying bits across `&[T]` in parallel waves, then packs spare index-word bits and reuses `sort_root` (see [argsort](../explain/operations.md#argsort)). The [parallel layout](../explain/block-partition.md#parallel-roots) owns the in-place byte gate, shard clamps and block sizing.

Each shard scatters its own input range with its own scratch. `Partition` borrows the reusable `Buffers` directly: record scratch stays in that allocation, and its capacity cannot change until completion and recovery finish. The source ledger is built directly from the shard chains: bucket prefixes in original shard order, over each shard's own scratch. Shard guards own recovery until every ledger table exists, then hand it over without a fallible step; no packed output is allocated.

An equality decision partitions with `KeyRank` (wrapping `Rank`), a contiguous digit decision with `KeyDigit`, and a two-run sparse digit decision with `KeyRuns`. Both use the same sharded partition and band callbacks. The callback receives the bucket index and final range, skips complete or unrequested bands, and continues requested unfinished buckets without the top bit. Existing public parallel sorts request All.

### Ledger movement

Serial and parallel partitions use one relocatable-source ledger. A flat source table owns initialized prefix lengths and atomic physical locations; buckets hold source ranges and final input ranges, not private buffers.

- A source transfer first protects every destination block, except the source's own initial block if it lies inside the destination. It then reloads and locks the source's verified current owner.
- If the source is still in its skipped block, an overlap-safe copy moves the prefix and marks that block final. Otherwise the source is disjoint from its destination, and its block becomes free. A relocated source's new owner lock also observes its old block becoming final.
- Physical-owner locks are taken in increasing ID order. *Final* means no unread source remains, not that the block is filled. Adjacent bands may share block fragments but never live record slots.

Once all of a band's sources retire and every destination block is protected, the movement task lends its bucket index, parent-relative range and exclusive records with all locks released. The range comes directly from the ledger's final start and length, not from callback order. Empty buckets publish no borrow; their cumulative ends remain in the returned directory. After rank projection, one callback owns child analysis: order probing and completion, candidate-masked variation for unfinished children, constant completion, deferred flat confirmation, then node or tile routing. Tile storage owns the [whole-child allowance](../explain/tiles.md#parallel-child-allowance); larger children keep ordinary descendant tiles. No queue or second job retains the borrow. Serial partitions finish tile-sized bands in the same callback position while they are cache-hot.

### Progress, recovery and retained scratch

In parallel completion, every per-bucket free cache is registered before jobs start and stays discoverable until movement and recovery finish. Writers try their own cache, then the shared reserve, then peers without blocking. A free search holds no physical-owner lock, and no cache, owner or scratch-pool lock spans user code.

After retiring g source prefixes, a bucket touches at most g + 2 destination blocks; while waiting to protect the next one, at most one extra is final. With q shards and R buckets, the ledger starts with at least qR free blocks, so at least qR − R genuinely free blocks remain to cover the other buckets' at most R − 1 checked-out candidates when q ≥ 2. Lock holders perform finite movement without callbacks or Rayon scheduling. This rules out an internal resource wait cycle, given returning callbacks and eventual execution of runnable work; it does not cover arbitrary user blocking or starvation.

Serial output advances in bucket order on one thread, so all buckets share one free-block stack (slot 0) with no per-bucket caches or peer lookup. After g retired prefixes, at most g complete input blocks are final; with at least R initially free blocks the stack stays at least R blocks deep and the next prefix protects at most one new block. Because each physical block can appear in the stack at most once at any time, pre-reserving the total physical-block count keeps both normal movement and unwind recovery allocation-free without a two-shard premise.

One partition also supports unordered bucket jobs: every bucket has only full source blocks followed by at most one partial prefix. The first nonempty band starts at zero, so it stays block-aligned until its last prefix. If all unfinished movement jobs wait for a free candidate, that band has at most g₀ final blocks after g₀ retired sources; each other band has at most gᵢ + 1. Thus the total is at most g + R − 1 and the initial R free blocks leave at least one genuinely free block. It is either in the reserve or in a discoverable cache; a waiting job holds an empty cache, and callbacks hold none. A job holding a candidate or owner lock instead has finite movement left, so it is not part of this all-waiting state. Relocation preserves prefix lengths, and final blocks are never reused as sources.

Serial completion uses exclusive `RefCell` metadata, which keeps non-`Send` records and mutable extractors; parallel completion uses mutexes under the same exclusive-access contract. A bucket empties its pending-source range after all movement, before publishing its borrow; recovery skips that retired range even if child sorting unwinds.

- A callback panic unwinds through its child sorter, which restores that band first. Parallel jobs join before the parent completion guard restores unpublished bands; no per-bucket panic payload is stored.
- After any execution failure, once all jobs join, the completion guard finishes every unpublished band without callbacks. Recovery never touches a published band.
- Once all ledger tables and bucket ends exist, each shard clears `owns_recovery` before movement begins; the ledger then owns restoring the whole input. Shard scratch stays alive until completion and recovery return, and stale source bytes are never treated as live records.
- Building the ledger during scatter-panic recovery can allocate; once built, its recovery moves records without allocating or calling user code.

Root scratch, the shard links and the ledger use O(√(nP)) space for pool width P. Reentrant callbacks can suspend up to R finishers, not merely P, and each checked-out or pooled scratch allocation stays charged: tile records, cached IDs, block scratch and serial continuation metadata. The tile allowance bounds one complete child independently of n, not all finisher storage. Nested public calls own separate scratch. Unfinished children larger than `max(len / shards, MIN_PARALLEL_BYTES / size_of::<T>(), 4 * tile_len)` skip the movement callback and continue sequentially through `prepare_parallel` and `sort_root` only after `partition_parallel` completes, drops the extra shard buffers and ledger, and drops the parent finisher pool (reusing shard 0's `Buffers`), keeping one active parallel phase per invocation within the [recursive-parallel resource model](evidence.md#recursive-parallel-nodes).

### Narrow direct keys

When the root digit covers all remaining variation in at most eight bits, direct self-keys with `DirectKeys::count` (`RadixKey::TRUSTED`) use the `KeyCounts` summary that serial counting uses: one count per bucket and one encoded key with its window bits cleared. Each worker summarizes a disjoint shard and a reduction combines the summaries. Disjoint destination runs are then filled with keys decoded from the shared outside bits and each bucket's digit, serially or as parallel tasks; only `Send` is required. Trusted built-in encodings are bit-exact bijections, so decoded keys preserve the exact multiset, including NaN payloads, signed zeros and `Reverse`. User-key records, `RadixOrder` projections and packed index words decline because equal keys or prefixes do not identify the whole record. Narrowed 128-bit extractors delegate with the original bit offset. Histograms use O(PR) space.

## Insertion and scans

Every insertion pass, a budgeted probe or the finish of a tile or bucket, runs `order::insertion_loop`: find the first descending adjacent pair, lift the later record into a `Hole` guard, shift predecessors right by one slot while their keys exceed it, then drop the guard to write the held record into the sole vacated slot and resume scanning at the lifted record's former slot. A probe returns its logical shift count and may stop at its budget. `finish_insertion` has no budget and returns `()`, so no unused count crosses a target-feature boundary. The loop receives an inversion scan alongside the extractor: user-key scans use the same mutable extractor, direct-key passes capture the backend selected before entering the loop. No insertion-only extractor carries a SIMD token.

| Pass | Implementation |
|---|---|
| Key function (`sort_by_key`) | Short slices and wide cache-line-spanning records scan one pair at a time; longer narrow-record slices check an initial scalar prefix of adjacent pairs before scanning four successive keys per step while retaining the earliest inversion |
| Primitive direct keys, probe and finish | Vector scan, instruction set selected once per pass |
| Primitive direct keys, directional and bit-variation scans | Four-vector scans in `portable_simd.rs` (`confirm_ascending`, `confirm_descending`, `confirm_equal`, `scan_varying_bits`, `first_inversion_slice`) |
| `Reverse<K>` direct keys | Encoded-order vector load/store via bitwise complement of `K`'s encoding |

Slices shorter than 32 records (64 for insertion, constant-middle, bit-variation and MSD tile finishing), 128-bit keys, `bool`, `char`, `NonZero<T>`, [byte arrays](../../conformance/semantics.md#key-encoding) and tuple keys scan one pair at a time (one lane; see [SIMD MSD tile finishing](../explain/tiles.md#inside-a-pass) for finishing eligibility); pointer-sized keys (`usize`, `isize`) delegate to their fixed-width integer counterpart.

Order confirmation (`confirm_order`) lets its first three keys establish a direction or rule out both; if they tie, the last key selects the direction to check, and equal endpoints require every intervening key to match via `order::confirm_equal`. The scalar ascending and descending continuations in `order.rs` extract four successive keys and combine their comparisons, while direct keys use four-vector SIMD continuations in `portable_simd.rs` for ascending and descending (`>= 32`) and constant-middle (`>= 64`) checks, preserving exact tie detection. Each direct key type supplies its vector type (`SimdBase::LEN` lanes), encoded scalar splat (`SimdKey::splat_encoded`) and total-order vector load/store; one scan owns block traversal, mask aggregation and the scalar tail, and the same vector encoding feeds [SIMD MSD tile finishing](../explain/tiles.md#inside-a-pass) on eligible backends. Integer comparison and float encoding use explicit `fearless_simd` operations rather than autovectorization. `Reverse<K>` keeps the lane count of `K` by bitwise-complementing `K`'s encoded vector over transparent views, also for nested `Reverse`.

Dispatch happens once per insertion pass and the loop is inlined into the dispatched function: per-scan dispatch repeats overhead on short runs, and a SIMD token outside its target-feature context loses the intended code generation. Every build requires `std` and uses `fearless_simd`; there is no backend switch. User-key tiles keep scalar callbacks rather than materializing a key array. The [SIMD constraints](evidence.md#rejected-or-on-hold) were measured outside the paired protocol and support no formal speedup claim.

## Record handling

Records move by bitwise copies between the input and `MaybeUninit<T>` scratch. Every record has exactly one live owner at any time; stale bytes of moved non-`Copy` records are never dropped, borrowed or returned.

A counting pass reads each key twice, for the histogram and for the scatter:

- **User key functions and `RadixOrder` projections** (`sort_by_key`, and `sort` when the key type projects through `RadixOrder`). The histogram stores a two-byte bucket per record and the scatter reads it back. Bucket ranges are disjoint, so each output slot is written exactly once whatever the key function or projection returns, and whole records move without key reconstruction. This keeps `String`, `Box<T>`, `&mut T` and payload-carrying `RadixOrder` records safe on one path.
- **Deterministic uncached extractors** (`Extract::PURE_KEY`: `sort` on built-in and composite keys with `RadixKey::TRUSTED`, internal `PrefixWords`, and `Indexed` over a `PURE_KEY` extractor). Extraction is deterministic and panic-free, so tile scratch allocation reserves record storage without a two-byte bucket-ID buffer, and both the histogram and the scatter compute digits from the keys.

Three separate capabilities govern direct optimization: `Extract::PURE_KEY` controls the storage and scatter-source decision (omitting the two-byte bucket-ID buffer during scratch allocation so scatter recomputes digits after the histogram), `Extract::DIRECT` supplies optional SIMD scan and SIMD MSD tile-finishing hooks, and `DirectKeys::count` separately permits counted key reconstruction. Built-in `RadixKey::TRUSTED` self-keys (and their narrowed halves) enable all three because their encodings are bijective on whole records; `PrefixWords` sets `DIRECT` (and thus `PURE_KEY`) without `count` because distinct source indices can share a packed key prefix; trusted `Indexed` inherits `PURE_KEY` without `DIRECT`; and `ByKey` and `RadixOrder` projections set none of them (combinators propagate `K::TRUSTED` from their inner keys), so tile scratch reserves the bucket-ID buffer, scatter reads those cached IDs instead of re-evaluating user code, and whole records move with their payloads intact.

The research prototype skipped stored buckets for `Copy` records by filling scratch with valid records first. The port stores them for every record type; the [measured cost](evidence.md#port-parity-baseline) is within 3% of the prototype forced onto cached IDs.

## Panic safety

Key functions are user code and may panic. On a panic:

- the block partition guard retains bucket cursors and input-block progress; on unwind its destructor derives the unread suffix, appends it to bucket 0 without calling the failed classifier, and completes the chains through the source ledger;
- a tile keeps a pointer to the complete record set of the last finished pass and copies it back if needed;
- during insertion, `order::Hole` holds the lifted moving record and tracks the sole vacated slot; on normal exit, budget exhaustion or unwind, its destructor writes that record back into the vacancy without calling the key function;
- during ordered-prefix tail merging, `order::MergeTail` moves the sorted suffix once into `MaybeUninit<T>` scratch before comparing keys, partitioning the live records across `base[..left_len]` (unmerged prefix), `scratch[..right_len]` (unmerged suffix), and `base[left_len + right_len..]` (merged output) around the sole contiguous vacated hole `base[left_len .. left_len + right_len]`; both key evaluations complete before either length changes or any record moves, and on normal left-side exhaustion or unwind its destructor copies `scratch[..right_len]` back into the vacancy without calling the key function;
- ordinary unwinding propagates the panic after the guards restore ownership.

The slice then holds every record once, in an unspecified order. Every build uses this recovery; there is no abort-only variant.

## Stack usage

Each tile-local MSD level keeps a cursor table of up to 32 KiB on the stack, at most ⌈key bits / 6⌉ levels (22 for 128-bit keys). Node recursion is bounded by the key width too: equality, run and digit splits remove the top varying bit from every unfinished child, so a node nests at most once per key bit, with its frame and boundary vector. Actual frame sizes depend on the compiler.

## Go engine

The Go implementation in `go/tessera/internal/engine` uses one `Uint128` encoded-key representation and ordinary typed slices. Only the record type is generic; key widths and constant padding are facts in masks, so there are no encoded-width dispatchers, conversion hierarchy or half-key state. Each public entry binds its codec before observing records. Direct integer codecs also bind variation, histogram and digit-classification operations, matching Rust `Extract::scan_varying_bits` (`portable_simd::scan_varying_bits` / `order::scan_varying_bits`), `key::KeyCounts` and `tile::counting_pass`. Their loops read native records without indirect per-key callbacks; the universal representation, shared batch schedule and count/fill meaning remain unchanged. Integer user-key scans retain the previous native key, following Rust `order::by_key`, while preserving callback access to the original records. They do not acquire direct-key counting privileges.

Full sorting, single-rank selection and argsort use the same preparation, node planning, stable block movement and tile finishing. Selection refines only the band containing its rank. Argsort caches the high varying key prefix in spare output-index bits, sorts those words through the ordinary engine and restores complete equal-prefix groups before refining their remaining keys. Singleton groups are already final and skip refinement: entering the parallel scheduler would otherwise heap-allocate its extractor even when its short-slice branch immediately returns. Both schedulers share the packing plan and tie restoration; there is no separate high-byte partition or parallel group directory.

Cached sorting collects each key exactly once, together with exact direction and variation facts. Native keys no larger than `Uint128` retain their compact width; larger padded layouts are encoded before caching, so padding cannot amplify the cache beyond one encoded key per record. Ascending inputs finish without indices. A complete narrow distribution replays frozen observations through ordinary stable movement without a permutation. Other inputs allocate source indices and use the same prepared-facts prefix packing and finishing operation as argsort, retaining descending completion and the core insertion probes without rediscovering source variation. Source records move only after extraction and index ordering finish.

Selection first proves an existing cut when possible. An endpoint scan finds the stable first minimum or last maximum and discovers peers of the displaced endpoint in the same pass. Without a peer, two record positions swap; otherwise a stable rotation preserves ties. For a short end of wide records, a candidate batch bounded by a metadata tile and the square root of the input is ordered with the Go standard library. A map tracks first or last outside peers of original end keys. Only when displaced records cross no such peer does a sparse permutation move the selected and displaced slots, leaving every background record untouched. Other cases continue through ordinary refinement.

When records are wider than cached key/source entries and the shared node plan finds neither a dominant key nor an already certified cut, whole-order nodes also reuse Rust `SourceOrder::for_node` surviving-run discovery to remove bounded inverted pairs, then sort their cached key/source entries with the Go standard library. A complete hypothetical output scan certifies key and source order before any movement; if the ordered background would shift, ordinary refinement continues. Certified operations move only the exceptional positions through the same sparse permutation used by short-end selection. Its square-root budget charges the actual entry, run, position and permutation metadata; no payload stash is needed. Dense cached movement and sparse movement share one cycle operation.

Tiles use the same stable histogram, prefix-sum and scatter operation. Each pass caches one bucket ID per record for both direct and user keys, so scatter does not repeat Go's encoded-key callback or digit classification. Native bulk classification fills only this existing ID buffer; the shared caller counts the compact IDs and retains cursor arrays on its stack. Passing those cursor arrays through an unknown function value would instead make Go allocate each table on the heap. Deterministic self-keys admit native integer scans. When one digit resolves the entire key, a bounded representative histogram fills identical direct values without block movement or inverse encoders. Its representative storage is allocated only after admission, so keyed wide records do not reserve a large unused table. Eligible parallel roots follow Rust `key::count_keys`: workers summarize disjoint input shards, join before merging their histograms, and fill disjoint final runs through the same range and fill operation as serial counting. Parallel calls prepare through the ordinary engine, scatter root shards with a bounded worker pool and finish disjoint completed buckets through ordinary child refinement. Below the byte budget they use serial refinement. Scratch uses Go's ordinary allocation and garbage collection; temporary record copies need no Rust-style restoration protocol.

Block writers own their current destination slice and record cursor, following Rust `BucketWriter`. Refill chooses scratch or input once per acquired block; completion consumes the same cursor as the final block prefix. The slice header adds per-bucket metadata rather than per-block metadata, so the block-size cost model is unchanged.

Go retains savings through shared representations and complete operations. Additional specializations require complete-operation Go evidence and their maintenance cost explained; [rejected candidates](evidence.md#go-representation-and-call-boundaries) record prior blockers. The [roadmap](../../ROADMAP.md#go) records remaining language differences. Go has no route-event observer; tests protect behavior and movement invariants. Its optional SIMD files implement neutral scan operations with scalar fallbacks.
