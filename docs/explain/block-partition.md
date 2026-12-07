# 4. The block partition

The block partition splits a large node stably without an n-record buffer. It is adapted from Robert Clausecker's `radixsort_permuted.c`, described in [*Parallel O(√n) Overhead LSD Radix Sort*](https://arxiv.org/abs/2607.05302) by Clausecker and Schintke. Tessera runs one pass per node, on the digit or equality classification the [planner](routing.md#nodes-and-tiles) chose.

## The idea

A counting pass needs an output buffer because each bucket must be contiguous while it is written. The block partition drops that requirement during the pass:

- Memory is cut into **blocks** of b records. Each bucket writes a **chain** of blocks, one block at a time.
- When a bucket's block fills, the bucket links the next **input block that has already been read**. The input is read front to back, so read blocks appear as fast as buckets need them.
- After the pass, a **completion ledger** copies each bucket's chain into its final range of the input, moving any block that is still needed out of the way first.

The extra memory of one pass is 2R scratch blocks plus per-block metadata: O(√n) up to fixed scratch and ledger caps, and O(1) beyond them through bounded in-place chunk coalescing (see [below](#choosing-the-block-size)).

## Step by step

A bucket is not an array of its own. Each record's bucket is one digit of its key, and a pass with a d-bit digit has R = 2^d buckets, numbered by the digit's value; the [planner](routing.md#nodes-and-tiles) chooses d for each node. A bucket is a singly linked list of fixed-size blocks: its records sit in the blocks it has filled, in input order. The head is the bucket's scratch block, each full block's link names the next block, and the bucket keeps a write cursor in its last block. The links live in one side array indexed by physical block, not inside the blocks, so a block holds only records. After the pass the ledger records which blocks each list holds.

The figure runs the engine's own serial block partition, compiled to WebAssembly, on two-digit keys 0–39. The digit is the tens place, so R = 4 and a key's tens digit is its bucket. It calls the partition directly, past the [routing](routing.md#budgeted-insertion) that would send an input this short to insertion sort, and its blocks hold 2–4 records instead of the [derived size](#choosing-the-block-size). The engine reports each step it takes; [`blockPartition.ts`](../.vitepress/theme/sim/blockPartition.ts) only draws them. Its tests check that the replay ends in the engine's stable order and that every frame holds each record exactly once.

<BlockPartitionDemo />

How to read the figure:

- **Rows.** The top row is the input slice with each position's index. `I0`, `I1`, … are its full blocks; the last, partial block is the *tail*, which is read but never becomes an output block. `S0`–`S3` are the first block of each bucket and `S4`–`S7` the reserve that completion needs: 2R scratch blocks in all. The bottom rows show each bucket's chain, the same records as above in chain order. Hovering a block marks it in both views.
- **Cells.** A coloured cell is a live record: its key, with the tens digit in bold, and its input position below. A grey cell is a stale copy left behind after the record moved. Stale bytes are never read as a record again.
- **Labels.** Each tinted box is one block of b slots. During scatter, `k writes` marks bucket k's last block, the one it is filling, and `next X` under a full block is its link to the next block of the same bucket. From the ledger on, a block is a `source` (coloured by its bucket), `free`, or `final` (no unread source remains in it), and coloured bars under the input mark each bucket's final band, whose positions the bucket's row lists.
- **Steps.** The phase buttons jump to scatter, the ledger or completion; Play steps on its own at the chosen speed. Clicking an input position jumps to the step that reads it, and clicking a block in a bucket row during completion jumps to the step that copies it.

## Scatter

Each bucket k starts its chain in scratch block `Sk`; blocks `SR`…`S(2R−1)` stay free for completion. The input is read front to back. Each record is classified and copied to the next slot of its bucket's current block. When the block fills, the bucket links the next input block in order (`I0`, then `I1`, …) and continues there.

Why that block has always been read: a bucket links the k-th input block only when k blocks have filled, so at least k·b records have been read, and the first k input blocks are therefore read completely. Records enter their bucket's chain in input order, which makes the partition stable. Every record moves once.

## Completion

The ledger turns the chains into a flat list of **sources**, one per nonempty block prefix, bucket by bucket. Bucket k's **final band** starts where bucket k−1's ends. Every block that holds no source is free. Then each bucket copies its sources, in chain order, into its band:

1. **Protect.** Every full input block the next copy will overwrite is made safe first. A free block becomes final. A block still holding another source has that source moved into a free block, then becomes final.
2. **Copy.** The source is copied into the band and its block becomes free. If the source's own block lies inside its destination, it is skipped by protection and copied with one overlapping move, after which the block is final.

Once a bucket's sources are all copied, its band is contiguous and the callback receives it. A serial partition finishes a tile-sized band right then, while its records are still in cache; larger bands are routed after the partition returns.

Each copy writes at most a block of records, so after g copies a bucket has touched at most g + 2 destination blocks. The R free scratch blocks cover that slack: protection never runs out of free blocks.

## Parallel roots

The optional Rayon path uses the serial engine below 1 MiB of records or in a one-thread pool. A larger root scatters disjoint input shards independently, one per 256 KiB of records up to the pool width, clamped to the number of full blocks. Each shard has its own 2R scratch blocks. One ledger joins the chains bucket by bucket in original shard order, so the result is stable whichever worker finishes first.

Each bucket completes movement as an independent task, protecting and copying its own sources while peers move disjoint records. Once a bucket's band is contiguous, balanced unfinished buckets finish inside that movement task; oversized unfinished buckets skip child sorting during the callback and continue in parallel after the parent partition finishes and releases its finisher pool, following the [deferred continuation schedule](../design/engine.md#progress-recovery-and-retained-scratch). A root with a frequent sampled key uses the same sharded scatter and completion with the [equality classification](routing.md#repeated-key); the complete equal band skips its callback. The figure shows the serial path; the Rust parallel tests cover sharded ledgers and every bucket order. Locking, recovery and the progress argument belong to the [engine reference](../design/engine.md#parallel-root-completion).

## Choosing the block size

The block size b trades scratch against metadata. In Rust, each full input block costs d = 20 bytes of serial ledger metadata (`finish::serial_descriptor_bytes`): a `u32` chain link (4 B), an `UnsafeCell<u32>` owner cell (4 B), a `Source { AtomicU32, u32 }` entry (8 B), and a `u32` free-reserve slot (4 B); physical block addresses are computed directly from the shard scratch base pointers rather than stored in an address table. For n records (within a single pass) of s bytes and R buckets:

$$
\text{memory}(b) = \underbrace{2 R\, b\, s}_{\text{scratch blocks}} + \underbrace{\frac{d\, n}{b}}_{\text{ledger}}
$$

The sum is smallest where the two terms are equal:

$$
b^{*} = \sqrt{\frac{d\, n}{2 R s}}, \qquad \text{memory}(b^{*}) = 2\sqrt{2 d\, R\, s\, n}.
$$

With b = c·b\*, the total is (c + 1/c)/2 times the minimum. Minimum memory is not minimum time: every block costs an ownership check and a copy at a scattered address, whatever its size. With the compact 20-byte serial ledger, `block_size` takes **3·b\*** (rounded up), keeping roughly the same block transfer size as `2·b*` under the earlier 52-byte descriptor (`3·√(20/52) ≈ 1.86`) while cutting metadata by 2.6×. ([PR #202](https://github.com/Yikai-Liao/tessera-order/pull/202) had earlier halved the 52-byte scale from 4 to 2 to reduce memory at a 2–8.8% time cost.)

Two floors bound b from below, and two caps bound auxiliary memory to **O(1)** in n from above:

- **Floors:** at least **1,024 bytes** of records (`BLOCK_BYTES_FLOOR`) and at least **32 records** (`BLOCK_RECORDS_FLOOR`) per block (`block_floors(s) = max(⌊1024 / s⌋, 32)`), so block copies and bookkeeping stay amortised for both narrow and wide records.
- **Per-shard scratch cap (`MAX_SCRATCH_FLOOR_BLOCKS = 1,024`):** `max_block_size(s, R) = block_floors(s) · max(1, ⌊1024 / (2R)⌋)`, bounding per-shard scratch at 1,024 floor-blocks (1 MiB for `s ≤ 32` at `R ≤ 256`) and at the floor (`2R · block_floors(s) · s`, up to 8 MiB at 12 bits) for wider digits.
- **Single-pass ledger cap (`MAX_PASS_BLOCKS = 32,768`):** one ledger pass spans at most `max_pass_records(s, R, q) = q · 32,768 · max_block_size(s, R)` records (at most 640 KiB of serial per-block descriptors). When a requested radix cannot be narrowed further and `n` exceeds `max_pass_records`, `collect_chunk_bands` partitions bounded chunks reusing the same scratch and ledger tables, then stably merges adjacent chunks in place via recursive slice rotations (`rotate_buckets`) on a binary-carry stack capped at `MAX_CARRY_LEVEL = 15` (at most 17 live `R`-entry bucket-end tables, zero key evaluations).

[Routing](routing.md) widens a digit only over bits some key varies in and within `max_pass_records`, so multi-bit keys avoid chunk coalescing whenever bits remain. A parallel root balances the same metadata against the scratch of all shards, b\* = √(dn / (2qRs)) for q shards, with the same scale, floors and per-shard caps.

<BlockSizeChart />

The chart models the serial Rust constants (`d = 20` B, scale `3`, 1,024 floor-blocks of scratch and 32,768 blocks per pass). At small n the 1,024-byte floor decides b and scratch dominates; across medium inputs `3·b*` grows as √n; once n reaches the single-pass cap, b and per-pass memory flatten to a constant ceiling.

## What the port adds to the C reference

| C reference | Tessera |
|---|---|
| sorts integer pairs, so scratch can be zero-initialized | any record type: scratch is `MaybeUninit<T>`, and only a block's live prefix is ever read |
| all digits, LSD | one pass per node, on the top digit or an equality classification, with a callback for each finished band |
| scatters every digit | the engine has already removed [constant bits](keys.md#varying-bits) |
| no unwinding | on a key-function panic, scatter appends the unread suffix to bucket 0 without calling the key function again, the ledger completes every band, and the panic resumes ([ownership and panics](safety.md)) |

The paper's future work (Section 7) reports that an MSD use of the scheme runs into partial blocks: each recursion level consumes one partial block but can produce up to R new ones, so the overhead grows. It proposes compacting the partial blocks into dense ones after each level. Tessera instead completes every partition before its buckets go further: the ledger copies each bucket into a contiguous band of the input, so no partial block outlives its pass.

## Invariants

Debug builds check the first two in `Partition::validate` after scatter; the model checks every frame.

1. Each physical block appears in at most one chain.
2. The chains, read with their prefix lengths, hold every record exactly once.
3. A block becomes an output block only after every record in it has been read.
4. Inside each bucket, records appear in input order.
5. A destination block is final before any record is copied into it, so a copy never overwrites an unread source.
