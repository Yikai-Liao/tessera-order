# Engine evidence

This page keeps only what code and Git history cannot: placement lessons, rejected or paused directions, open measured losses on landed changes, retained workload baselines, and the engine's structure analysis. Full measurements of accepted changes belong in their PR descriptions; raw runs, commands and result paths stay outside Git. Entries describe their recorded revision and environment, not current-head validation. Follow the [benchmark protocol](../development/benchmarking.md#run-an-experiment) for new measurements, and delete an entry once a change makes it obsolete.

## Reading small-case results

Process-level and three-block screens flag changes to investigate; only linked in-process comparisons with independent copies separate a source change from code placement, and even those do not bound all layouts. Identical instructions at another address moved short inputs by 20–90%:

| Investigation | Observation | Conclusion |
|---|---|---|
| Port vs prototype, ordered `u32`/`u128` | Ratios 0.53–1.28 initially, 0.79–1.86 after a comment-only rebuild, 0.98–1.06 with `-x86-branches-within-32B-boundaries` | Skylake-SP keeps branches crossing 32-byte boundaries out of the µop cache (JCC erratum). Redirecting six identical probe functions to one address removed the `u32` gap. |
| Low-fanout tiles (`e0ecd94` → `54926ca`), `random/48` | Identical copies differed by 21–22% against A/A of ±1.4–3.8%; moving the candidate's `sort_tile` body 160 bytes to the baseline address returned 282–287 ns/sort to 243–247 (baseline 237–243) | Tile code placement; the Intel runner's mechanism is unidentified. |
| Serial CI artifacts (`fafaaa2` → `a26cac4`), `row_u64/equal/48` | Alert +6.9%; candidate/baseline 1.0231 against A/A 0.9672–1.0328; both executables ran the same 348 instructions | Placement sensitivity; a small whole-binary cost cannot be excluded. |
| Eight-core parallel | Same-entry A/A 0.80–1.20 with inherited masks, 0.90–1.10 pinned, 0.78–1.22 on the pinned repeat | No stable detection window for a 5–10% source gain on that host. |

PR builds combine 64-byte function entries with LLVM's 32-byte x86 branch-boundary alignment. Replays across two Xeons and an EPYC narrowed `u64/random/49` on PR #241 from +6.6%..+39.5% to −0.6%..+2.6%, and on PR #248 narrowed `u64/random/49` from −5.2%..−0.3% to +0.1%..+1.1% and `row_u32/random/49` from −1.2%..+60.9% to +1.9%..+2.7% ([PR #241 replay](https://github.com/Yikai-Liao/tessera-order/actions/runs/44876013127), [PR #248 replay](https://github.com/Yikai-Liao/tessera-order/actions/runs/44876213334)). These controls support the PR build choice on the observed runners without isolating either flag or bounding future layouts. Branch alignment itself moved the prototype by −30% to +69% across small cases; stable Rust has no alignment attribute, so placement control belongs in the [benchmark harness](../development/benchmarking.md#additional-source-attribution-controls), not the crate.

## Rejected or on hold

Do not repeat these directions without a construction that addresses the recorded blocker.

### Root preparation, order probes and insertion

- **Moving insertion-key cache, on hold.** Caching the moving record's encoded key across shifts helped local keyed-row screens, but hosted [PR #210](https://github.com/Yikai-Liao/tessera-order/pull/210) measured `row_u32/random/49` +79.1% without improvement alerts elsewhere; linked local runs did not reproduce the loss. The same case is a hosted outlier without the cache ([PR #224](https://github.com/Yikai-Liao/tessera-order/pull/224): +63.9% hosted, −15.1% on rerun, 0.879 [0.838–0.922] locally). Treat a solo alert on `row_u32/random/49` as hosted variance unless reproduced, and reopen the cache only with cross-placement and hosted evidence.
- **Precomputed insertion point plus rotation, rejected.** Preserved panic safety without a hole guard and helped wide records, but slowed small direct-key insertion substantially. Reopen only with a construction that keeps the small-record cost.
- **Pair insertion for short leaves, rejected.** Added two unwind guards and regressed highly skewed inputs in hosted runs despite helping random short leaves.
- **Flat samples as ordinary order candidates (R2), rejected.** Removing `Order::Flat` ([PR #105](https://github.com/Yikai-Liao/tessera-order/pull/105)) lost the vectorizable constant-input scan: local baseline/current `u64/equal/65536` 0.839/0.834 and `row_u64/equal/65536` 0.925/0.921 (A/A ±0.6%; `hot50`, `runs`, `two_values` neutral), and hosted serial `u64/equal/65536` +70.0%, four-thread `u64/equal/1M` +82.0% (without placement controls). A replacement must keep the constant-input scan; whether losses are confined to all-equal inputs (leaving nonconstant flat-sample inputs unsettled) is unproven.
- **Always-stable reversal (R5), rejected.** Dropping `Descending { strict }` ([PR #136](https://github.com/Yikai-Liao/tessera-order/pull/136)) made every hosted `reverse` case 1.74–2.25× slower (`f64/reverse/1000` +125%, four-thread `u64/reverse/1M` +115%). Strictness, already observed during confirmation, is what skips the equal-run scan.
- **Separate root insertion shortcut and unit-return finishing (R4/X4), retained.** Consolidating root insertion into `insertion_probe` kept both low-level insertion entries: deleting the shortcut slowed `u64/random/48` by ~49.5% (baseline/current 0.6691/0.6692, A/A ±0.13%), and routing unlimited finishing through the counted entry changed code generation across the direct-extractor dispatch boundary.
- **Direct argsort preparation without `0..len` prefill ([#286](https://github.com/Yikai-Liao/tessera-order/pull/286)), closed.** Probing directly on source slices to avoid pre-filling `0..len` before `scatter_indices` measured hosted 65,536-record random `argsort` slower (`u64` +7.3% [1.049–1.089], `{u64,u32}` +3.9%) against one hosted gain (`u64` 1% far swaps −10.0%; local gains were on inputs outside the hosted plan) and altered `sort`'s root codegen. Reopen only if random `argsort` stays at least parity with `main` without perturbing `sort`.
- **Closure-routed cached varying-bit reuse in `prepare` ([#290](https://github.com/Yikai-Liao/tessera-order/pull/290)), closed.** Parameterizing `prepare`'s variation scan through a closure changed `sort`'s optimized root IR and measured hosted `u64/reverse/48` +21.5%, against small non-alerting cached-route gains (65,537-category `u64` −2.2% [0.962–0.986], `{u64,u32}` −2.9% [0.953–0.979]). Duplicating `prepare` with a macro to preserve `sort`'s IR was not worth skipping one key scan on the cached wide-key route.
- **Other rejected root/probe micro-variants:** first-distinct-key order confirmation (14–29% slower on 1,000-record constant inputs); ascending-first `confirm_order` (+6.6% instructions, 8–13% slower on `f64/sorted/65536`); streaming scalar 99%-sorted budgeted insertion (`u64/sorted99/65536` 1.288 vs A/A ±1.1%); out-parameter strict descent (2.4–5.3% slower on `u64/equal/65536` and `{u32,u32}/random/49`); early insertion finish for tiny inputs; geometric collection of insertion-probe keys; exact-length key collection for cached grouping.

### Tiles, counting and selection

- <span id="recomputed-tile-buckets-rejected">**Recomputed tile buckets, rejected.**</span> Recomputing `ByKey` buckets during tile scatter instead of caching `u16` bucket IDs removed 30 net lines and ~20% of 8-byte-row tile heap scratch, but needed up to 32 KiB of stack bucket bounds and slowed several 8-byte-row groups by 8–10% and owned `String` by ~5%. The cache is tile-bounded, not `O(n)`.
- **MSD-only tile finishing (T2), rejected on a cost model.** Replacing two-pass LSD with one top-digit MSD pass ([PR #138](https://github.com/Yikai-Liao/tessera-order/pull/138)) slowed hosted serial `u32/random/1M` by +55.5% and `u64/random/65536` by +7.2%. Both move records twice on uniform tiles, but LSD is branch-free while insertion over random small buckets mispredicts almost every inversion (1M random `u32`: −8% instructions but ~10× branch misses, 0.185 vs 0.019/record, explaining ~2/3 of extra cycles). Reopen only for non-uniform tiles with a branch-free second level whose table work stays below LSD's two windows.
- **Tile-level micro-variants, rejected:** removing the histogram maximum and testing insertion eligibility from bucket ends (regressed `random/49` by 11–24% and `u64/random/1M` by ~14%); sample-weighted child work in tile planning (`bimodal/1000` 1.316 → 1.057, `random/1000` +2.7–3.5%); individually sorting every small MSD bucket instead of one contiguous tile insertion sweep (18–31% slower on short/medium keys and rows).
- <span id="tile-local-selection-experiment">**Tile-local selection and classified-prefix follow-up, rejected.**</span> Running a top-digit MSD pass for partial requests and finishing only requested bands slowed every partial operation in the continuous plan: on 65,536 random `u64`, multiple selection +59%, rank range +38%, single selection/prefix/top-k +19–20%, and `row_u64` +6–24%; skipping empty/singleton buckets or narrowing the initial digit did not recover the random-row loss against one contiguous insertion sweep. In the [PR #236](https://github.com/Yikai-Liao/tessera-order/pull/236) follow-up, a full cursor walk more than doubled small single-selection time, so the prototype switched to binary search over completed cursors and kept contiguous insertion whenever all buckets were insertion-sized (without isolating binary search as a source win); a runtime block scatter limit also added ~8.5% data reads on Zipf2 argsort (eliminated by a static limit), and the former binary-partition API flagged an unresolved +40.4% slowdown on 65,536 random `u64` before removal in [PR #239](https://github.com/Yikai-Liao/tessera-order/pull/239). Reopen tile-local selection only with a workload and design that beat full tile sorting.
- **Pre-root 11-bit histogram + three-way `block::partition` for dense interior `select_nth`, rejected.** Against `1d6e35f`, locating the rank key with a read-only 11-bit histogram before one three-way `block::partition` ahead of `prepare` slowed 9 of 12 serial 65,536-record rank-32,768 cases across `u64`, 16-byte rows and 128-byte records (`u64/zipf2` 3.21× [3.19–3.22], `row_u64/zipf2` 2.94× [2.90–2.97], `u64/d16` 2.67× [2.59–2.80], `record128/random` 1.31× [1.17–1.36]; only `record128/far_swaps` won at 0.911×; process-level `compare commit`, i7-11700B, CPU 2, ASLR off, Rust 1.99.1; [retained report](https://github.com/Yikai-Liao/tessera-order/pull/285#issuecomment-7110150468)). Bypassing `prepare` lost `try_count_window`, `SourceOrder` and `NodePlan::Equal` while adding a full read pass on uniform inputs.

### Nodes, movement and unstable contracts

- **Bucket-order detection inside the block partition (N2), on hold.** Skipping movement requires knowing bucket order before scatter, which is the scan `two_runs` already stops on the first violation; folding it in saves no scan and loses the rotated `1*0*` route (`sorted_tail`, `bimodal`, `far_swaps`). Reopen only if rotation is kept without adding a scan to unordered nodes.
- **Unstable node-partition kernel and unstable public APIs, retired.** An in-slice swap-based unstable node partition (against `0499d35`, sharing preparation, planning and stable tiles; i7-10875H, 9-block linked screen at 1M records) traded streaming single-classification block passes for a histogram plus dependent swaps and reclassification: it ran 1.74–2.35× slower on `u64` (`random`/`zipf2`; `d16` 1.00×) and 16-byte rows (`random`/`d16`/`zipf2`) and 1.07× slower on 128-byte `random`, winning only on repeated-key 128-byte records (`d16` 0.723×, `zipf2` 0.687×; peak heap 8.1/2.0/34.6 MB → 42/4/95 KB). Delegating only small leaves to `slice::sort_unstable` improved mainly 16–48-record full sorts while leaving all 90 rank cases within A/A noise and identical heap; rejecting frozen callback keys there (where non-total-comparator panics are permitted) does not weaken cached bucket IDs in raw counting scatter, which remain a memory-safety requirement. Reopen unstable APIs only with a generally applicable primitive; if pursued, keep one recursive engine with a compile-time node-movement choice rather than duplicating planning or adding a strategy trait.
- **Serial scatter micro-variants, rejected:** binary-partition prefix replay and suffix-only distribution with leading-run rotation; fixed four-record scatter groups (slower on wide records than width-scaled grouping); deriving writer positions from block ends (extra arithmetic and cold-path division).

### SIMD

- **MSD tile finishing simplification ([PR #299](https://github.com/Yikai-Liao/tessera-order/pull/299)), local cross-revision screens.** Keep four independent vector carries and the direct-key MSD planning override while restoring records inside the counting pass before in-place finishing. This removes the cross-buffer finishing and guard handoff. Against the original `fddc90e`, a nine-block linked screen of serial `u32`/`u64` random and `f64` finite-signed full sorts at 65,536 and 1,000,000 records (Xeon Gold 6140 VM, CPU 2, Rust 1.99.1) gave baseline/current geometric means of 1.0005 and 0.9586 for the two baseline placements; current-copy/current was 0.9916. Per-case A/A spans ranged from ±7.3% to ±23.5%, so this supports a bounded local trade-off, not strict equivalence or source attribution. Three-block screens of single-stream streaming, single-stream in-place repair and removal of the planning override did not establish parity; retain their savings rather than treating shorter code as sufficient. A separate unlinked local whole-revision screen against `fddc90e` (which also reverted the earlier two-record `confirm_order` adjustment alongside the tile-finishing changes, without short-input placement A/A controls) observed slower short-input timings (`u64/equal/48` baseline/current 0.890 and 0.916, `row_u64/equal/48` 0.794 and 0.777 across two baseline placements); those revision-level differences are not isolated to `confirm_order` and stay separate from hosted acceptance against `main`. A separate 12-case process-paired screen against `fddc90e` gave current/baseline geometric means of 1.0103 serially and 0.9983 with four threads, with no slowdown alerts; the largest point-estimate loss was `u32/random/1M/t4` at 1.0497 (99% median interval 0.9394–1.2060). Against `618d139`, the same 12-case process-paired coverage gave current/baseline geometric means of 0.9289 serially and 0.9167 with four threads; four `u32` cases alerted faster (0.8137–0.8277), with no slowdown alerts. These screens used alignment-controlled default builds, not forced AVX2 builds. Four streams remain provisional: this does not isolate an optimal stream count. The hosted comparison of head `6248136` against baseline `e918e73` passed with 12 faster and no slowdown alerts ([hosted report](https://github.com/Yikai-Liao/tessera-order/pull/299#issuecomment-7181978592)); later heads require their own head-matched hosted check, and cross-machine equivalence plus any controlled attribution for the local short-input revision-level observations remain open.
- **Signed-integer lane comparison for `f32`/`f64`, rejected.** Against `1d6e35f`, encoding floats as `bits ^ ((zero - (bits >> (BITS - 1))) >> 1)` for signed SIMD lanes produced no win across 48 serial cases (`u64`/`f64`/`reverse_u64`/`reverse_f64` × `random`/`sorted`/`sorted99`/`far_swaps` × 1k/65k/1M, 3-block linked `compare revisions`, two placements each, i7-11700B, CPU 4, Rust 1.99.1; [report part 1](https://github.com/Yikai-Liao/tessera-order/pull/285#issuecomment-7110151405), [part 2](https://github.com/Yikai-Liao/tessera-order/pull/285#issuecomment-7110152307)): both baselines beat it on `f64/sorted99/1M` (0.942/0.958 vs copy 0.983, A/A ±1.8%), `reverse_f64/sorted/65k` (0.974/0.944 vs copy 1.059, A/A ±1.7%) and `reverse_f64/random/1k` (0.963/0.957 vs copy 1.006, A/A ±1.0%). Retain the unsigned total-order encoding.
- **SIMD constraints (AVX2, separate binaries, outside the paired protocol — not formal speedup claims):** dispatch belongs once per insertion pass (per-scan dispatch cost more than it saved on random input, and a kernel outside its `#[target_feature]` context ran 3.5× slower on sorted `u64` and 7× on sorted `f64`); materializing user keys on an 8,192-record near-sorted tile ran 1.4–1.6× slower than scalar callbacks; 16-lane prefix sums lost to 8 lanes (cross-lane swizzle); stable 3-way compress scatter of 64K `u32` took 460 µs vs 147 µs scalar, and AVX-512CD conflict detection would double the 32 KiB cursor table.

### Parallel execution

- **Job-local finisher scratch (C), rejected ([PR #181](https://github.com/Yikai-Liao/tessera-order/pull/181)).** Replacing the engine-local scratch pool with a factory/mutable-visitor protocol leaked initialization and lifetime obligations into block entry points without simplifying the interface. Reopen only for a required job-local mutable consumer or measured pool-lock cost.
- **One shared parallel free-block stack, rejected ([PR #183](https://github.com/Yikai-Liao/tessera-order/pull/183)).** Local paired comparisons reproduced parallel slowdowns, so per-bucket caches stay for parallel completion (serial completion uses one pre-reserved free stack since [PR #281](https://github.com/Yikai-Liao/tessera-order/pull/281)). Reopen parallel free-stack consolidation only with a construction that removes peer-cache discovery while preserving the retained design's measured cost.
- **Cache-lock batching for repeated-key parallel roots, rejected.** The earlier cache-lock batching variant was dropped; see [repeated-key parallel root sharing](#repeated-key-root-sharing) for the implemented sharded equality route.
- **Parallel micro-tuning, paused:** index-only leaves/indexed final writes (14.8–18.4 ms vs 11.6 ms), frozen-directory wave (15.3 ms), cache-line-padded owners (inconclusive, A/A ±9.1%), source-aware free-block placement (−15% relocation volume, timing unverified), sorted free list, and final-scatter fusions A (0.982–1.102×) and B (0.957–1.254×, slower on `u32`, against parallel A/A 0.80–1.20).

<a id="landed-with-open-losses"></a>

## Open losses and unresolved controls

These changes are in the engine; each measured loss stays open individually and no distribution or size exception creates a performance budget.

| Change | Gain that justified it | Open loss or caveat |
|---|---|---|
| Direct source-ledger completion ([#120](https://github.com/Yikai-Liao/tessera-order/pull/120)) | Retires parallel permutation/compaction recovery, keeps direct final placement | Scoped acceptance: hosted 4-thread `row_u64/skew99/1M` +9.8% (final head +8.5%), local `skew99/1M` `row_u64` +18.6% / `row_u32` +11.2% / `u64` +10.0%, and serial `u64/skew99/1000` +6.6%. Causes unresolved; see [shared ledger study](#shared-ledger-study). |
| Bounded tile planner (vs `3db3860`) | `random/49` 1.6–1.9× faster | `row_u32/random/65536` 0.977/0.982, `u64/bimodal/65536` 0.977/0.990, `u32/sparse_digits/65536` 0.959/0.961 (A/A ≤ ±1.5%); `u64/bimodal/49` current B 0.806. |
| Shared planning & required SIMD (`b8968b6` → `383ddb7`) | `d16` 0.88–0.89 | `random` 1.035 (`u64`) / 1.047 (`row_u64`), cause unidentified. |
| Shared order confirmation (vs `28e6a96`) | `sorted/1000` 1.36 (`u64`) / 1.55 (`f64`); descending −20% to −25% instructions | `u64/sorted/65536` 0.958/0.961, `f64/sorted/65536` 0.983 (+29.5% / +5.3% instructions in AVX2 scan after inlining change). |
| Candidate-masked root/child scans (vs `ce71415`) | One scan implementation | `row_u64/sorted_tail/49` 0.804/0.800 (A/A 0.855–1.145). |
| Counting-pass inlining | `u32/random/1M` −11.45% instructions, −14.42% reads | `row_u64/random/1000` 0.954/0.950. |
| Scalar insertion finishing (vs `26b340c`) | Random `u64` 0.94–0.97 (8,193 to 1M) | `u64/sorted_tail/65536` 1.0219/1.0108. |
| Ordered children & bucket-order split (vs `8bd64d9`) | `sorted_tail/65536` 0.333; scratch 8.7 MB → 64 KiB | `d16/65536` 1.1214 (tracks placement; Portable SIMD −1.1%). |
| Child order before variation ([#211](https://github.com/Yikai-Liao/tessera-order/pull/211)) | Four `sorted_tail` cases −8.1% to −19.0% | Hosted `u128/sparse8/1M` +3.3% (consistent locally), `u64/random/8193` +4.2%, `row_u64/sorted/48` +6.0% (no alerts, placement unproven). |
| Counted terminal tiles ([#214](https://github.com/Yikai-Liao/tessera-order/pull/214)) | Skips scatter scratch/copy-back; repaired initial 12–14% `u128/d256/1000` loss to −3.8% process-level | No hosted slowdown alerts; repaired head retained below-alert short random measurements (`u64/random/49` +2.7%, `row_u32/random/49` +2.2%). Equivalence across widths/placements unproven. |
| Full-sort comparison vs `rust/v0.1.0` (`c7e0aa5` vs `fd34e76`, directional process-level `paired-samples-v2` screen) | Ryzen 7 8845H, Rust 1.100.0, alignment flags (`-align-loops=64`, `-align-all-nofallthru-blocks=6`), ASLR off. Serial (CPU 2, 84 cases: `u32`/`u64`/`row_u32`/`row_u64` × 7 distributions × 48/1k/65k): 64 faster (`row_u64/random/48` 0.242× [0.242–0.243], `u64/zipf2/1k` 0.496× [0.492–0.500], `skew99/65k` 0.596–0.632×), 17 within 99% alert window (`u64/equal/48` 0.970× [0.951–0.985], `sorted99/48` 0.802–0.989×). Parallel `t4` (CPUs `0,2,4,6`, 21 1M cases): 4 faster (`u64/d4096` 0.776× [0.753–0.790], `u64/random` 0.811× [0.794–0.831], `u64/hot50` 0.814× [0.806–0.831], `u64/bimodal` 0.849× [0.842–0.878]), 17 within window, 0 slower. | Process-level screen without placement controls; 3 of 84 serial cases alerted slower, all at `len = 48`: `u64/bimodal/48` 1.267× [1.241–1.291], `row_u64/skew99/48` 1.134× [1.120–1.139], `row_u64/equal/48` 1.125× [1.119–1.140] (causes not placement-isolated). |

Neutral or accepted without recorded losses: strictly descending reversal (1.24–1.56×), direct insertion-sized roots (`u64` 0.889, rows 0.943), active block directory (0.998–1.001) and terminal parallel completion (0.9965).

### Short insertion leaves

The [width-based insertion limit](../explain/tiles.md#three-leaves) routed wider records to radix sooner, bringing random 48-record inputs to 0.62–0.76× of `slice::sort` (nine-block linked comparison across seven layouts). Halving both comparison allowance and minimum length routed 16 owned records and 32 low-cardinality floats to radix too early. Recorded linked-screen losses and subsequent directional screens:

- Random `u64` at 8, 16 and 32 records took 2.07×, 1.53× and 1.27× of `slice::sort` (stable) pre-#284; single-guard hole-shift insertion ([PR #284](https://github.com/Yikai-Liao/tessera-order/pull/284), [linked screen](https://github.com/Yikai-Liao/tessera-order/pull/284#issuecomment-7109939370)) retested these cases and still left `slice::sort` ahead. In an unlinked 3-block directional screen on `c7e0aa5` vs `std-stable` (`slice::sort_by`, stable; Ryzen 7 8845H, CPU 2, Rust 1.100.0, alignment flags, A/A ±0.6%–±14%, no placement controls), Tessera stayed ahead on `sorted99/24..49` (4.7×–8.6×), `random/48..49` (1.68×–1.95×), and `row_u64/random/8..49` (1.14×–1.92×), while tiny scalar leaves (`u32`/`u64`/`f64` at 8–32 records) still trailed `std-stable` (e.g., `u64/random/8` 1.74 vs 1.19 ns/rec, A/A 0.972–1.029).
- Nearly sorted `u32`, `u64` and `{u32, u32}` at 48 records were 18–22% slower than the previous engine in pre-#284 linked placements; #284 beat both prior placements on `u32/sorted99/48` and `u64/sorted99/48`, and the `c7e0aa5` vs `rust/v0.1.0` directional screen above measured `sorted99/48` at 0.802–0.989× across `u32`/`u64`/`row_u32`/`row_u64`. `{u32, u32}/sorted99/48` and `f64/sorted99/24` (pre-#284: 19% slower in primary placement, current copy 8% faster than primary) remain without post-#284 linked placement controls.
- Accepted for #284 only: [final hosted verdict](https://github.com/Yikai-Liao/tessera-order/pull/284#issuecomment-7121031960) measured `row_u32/random/49` +6.0% (not a budget for later changes).

<a id="repeated-key-root-sharing"></a>

### Repeated-key parallel root sharing

The sharded equality route from [PR #78](https://github.com/Yikai-Liao/tessera-order/pull/78) is shipped in `refine/parallel.rs`; current PR and `main` coverage follow the [continuous benchmark cases](../development/continuous-benchmarks.md#cases) and [main tracking](../development/continuous-benchmarks.md#main-long-term-tracking) rules. Its pre-simplification [paired screen](https://github.com/Yikai-Liao/tessera-order/actions/runs/43033277279) (`c2c84d5` vs `c168df3`) observed serial `u64/random/49` +15.2% and `u64/random/1000` +12.7% despite unchanged serial source (layout hypothesized, unproven); a [later hosted run](https://github.com/Yikai-Liao/tessera-order/pull/78#issuecomment-6798970835) did not reproduce those alerts, which remain historical observations rather than open gates. Historical dual-build and 10M gains stay in [PR #78](https://github.com/Yikai-Liao/tessera-order/pull/78#issuecomment-6755255766).

<a id="shared-ordered-finishing-controls"></a>
<a id="shared-order-confirmation-for-serial-operations"></a>

### Shared ordered finishing and order confirmation

- **R3 `finish_ordered` ([PR #107](https://github.com/Yikai-Liao/tessera-order/pull/107)):** short-input linked screens at 48 records had wide A/A noise (up to ±34% on `row_u64/equal` and ±23% on `row_u64/sorted`) and +0.30–0.56% `u64` instructions; short controls stay unresolved.
- **R4 `insertion_probe`:** short linked screens at 48 records left `row_u64/random/48` (baseline/current 0.992/0.892 vs copy 0.922, A/A ±0.65%) and `u64/random/48` (0.978/0.981, A/A ±0.88%) unresolved; no source-causal speedup claimed.
- **Order probe stride floor and grouped scalar confirmation ([PR #234](https://github.com/Yikai-Liao/tessera-order/pull/234)):** lowering the target sample to 512 pairs at all lengths regressed 1M `sorted_tail` by +19% serial and +10–15% 4-thread; keeping the [order-probe](../explain/routing.md#order-probe) stride floor restored `sorted_tail` to noise while keeping medium-input ordered savings. Short-input placement sensitivity (including `u32/sorted99/1000`) stays open.

### Shared explicit direct-key scan

[PR #126](https://github.com/Yikai-Liao/tessera-order/pull/126) (S1) replaced separate integer, float and reversed scans with one explicit `fearless_simd` scan; scalar-loop prototypes hit register-pressure and shuffle losses, whereas explicit SIMD kept parity even with LLVM loop/SLP vectorization disabled (2.1–2.75× faster than parent reversed floats without autovectorization) and ran 1.45× faster on native short sorted floats. S1 individually accepted ~6% losses on `u32/random/49` and `u64/random/49` plus unresolved short-input placement differences.

[PR #128](https://github.com/Yikai-Liao/tessera-order/pull/128) retired `VectorKeys` by passing a non-dispatching inversion scan alongside `Direct` into `insertion_loop`. Local long-input results stayed near parity; hosted alerts on `u64/two_values/65536` (+24.8%, later absent) and `u64/d4096/65536` (+12.1–12.2%, unreproduced locally or in cloud-binary replay) and 49–1,000-record differences (up to 29%, `u64/skew99/1000` +7.4%) were accepted individually for that PR without waiving later regressions.

### Operation-extension foundations

All three structural foundations passed correctness and allocation checks, leaving these short-input linked placement differences unresolved (do not tune source order to a favorable copy):

- **Foundation A** (scalar order primitives moved below `refine.rs`): independent copies disagreed on some short-input directions, while ordered `u64` immediately above the insertion boundary stayed slower in current placements.
- **Foundation B** (tile planning, scratch and restoration extracted): on sorted keyed `u64` at 48 and 49 records, the same-source current copy matched both prior placements while the primary current placement was slower; on random 48-record direct and keyed `u64`, prior placements disagreed; on random 49-record keyed `u64`, both prior placements beat primary current (with current copy also faster than primary).
- **Foundation C** (final ranges published directly from ledger start/length): both prior placements were faster on random 49-record direct `u64`, and primary prior was faster on random 49-record keyed `u64`; on sorted 49-record direct `u64`, the current copy matched both priors while primary current was slower.

#### Refinement tile-budget ownership

Moving the default tile budget into `refine.rs` kept identical peak heap across all 27 inputs (`u64`, 16B rows, 128B records × `random`/`d16`/`sorted` × 48/4,096/65,536, i7-10875H, Rust 1.99.1, 3-block and 9-block linked screens). Baseline ratios below invert the linked-report convention to `paired-current / baseline` (so > 1 favors the baseline; `A/B` lists baselines A and B). 9-block short-input differences: `record128/d16/48` (1.157 vs A, 1.012 vs B, A/A ±9.37%), `record128/random/48` (1.153 vs A, 1.011 vs B, inside wider 9-block A/A ±17.12%; 3-block 1.162/1.002 vs A/A ±3.87%), `row_u64/sorted/48` (1.178/1.152, A/A ±13.00%; 3-block 1.006/0.996 vs A/A ±0.96%) and `row_u64/random/48` (1.010 vs A, 1.001 vs B, A/A ±0.36%). Cases where a 3-block baseline win shifted direction or fell inside a wider 9-block A/A window remain unsettled rather than resolved: `row_u64/d16/48` (1.031/1.033 → 0.994/0.996; 3-block `current-copy / paired-current` 1.186), `record128/d16/4,096` (1.017/1.015 → 0.995/1.002), `record128/random/4,096` (1.011/0.998, A/A ±0.49%, favoring baseline A → 1.005/1.020, both inside 9-block A/A ±2.31%), `u64/sorted/4,096` (1.019/1.019 → 1.004/1.014, 9-block A/A ±6.75%) and `u64/d16/65,536` (1.003/1.003 → 1.009/0.990, 9-block A/A ±2.02%). Distinct current root bodies prevented isolating address placement; keep acceptance open.

## Operation and parallel baselines

### Port parity baseline

The engine is a Stable Rust port of `sort-research-rs` (`6c0877f0491dc3b8fc052aa529bce44bf8a53fa8`). Inside one Nightly binary of the prototype's harness (fixed seed, one pinned core, rotated order), median `port / prototype` was 0.984–1.004 over 27–136 cases per matrix (ranges 0.53–1.23, placement-dominated) for both `sort` and `sort_by_key` in default and `target-cpu=native`+LTO builds. Outliers stayed within 3% of the prototype forced onto cached bucket IDs (`record128` Zipf 1.3 n = 128: 1.168 vs 1.030), matching the intentional caching policy ([record handling](engine.md#record-handling)).

### Parallel completion baseline

Host: AMD Ryzen 7 8845H, CPUs `0,2,4,6,8,10,12,14` (one SMT sibling per core), `powersave`, boost and SMT on, Rust 1.99.1, release (`compare,rayon`). Whole-call speedups vs serial A/A across 9 blocks (peak heap excludes input, pool and thread stacks):

| 10M input | 8-worker speedup | Block range | Serial A/A | Parallel peak heap |
|---|---:|---:|---:|---:|
| Random `u32` | 6.01× | 4.86–6.62× | 0.981–1.019 | 12,076,304 B |
| Random `{u32, u32}` | 4.58× | 4.32–4.77× | 0.987–1.013 | 18,909,498 B |
| `d256` `u32` | 1.97× | 1.59–2.15× | 0.995–1.005 | 65,536 B |
| `d256` `{u32, u32}` | 1.83× | 1.79–1.89× | 0.976–1.024 | 15,757,602 B |
| Random `u64` | 3.80× | 3.59–4.12× | 0.996–1.004 | 18,275,618 B |
| Random `{u64, u32}` | 2.95× | 2.79–3.17× | 0.994–1.006 | 29,635,068 B |

Fivefold scaling holds for random `u32` only (4M/8M/16M: 4.09×/6.23×/5.56×; 8B rows: 4.76×/4.56×/4.09×). Adaptive single-thread roots did not scale (`zipf2` 0.96–1.00×, `sorted` 0.42–0.89×, `reverse` 0.87–0.94×; `row_u32/sorted` varied 0.42–1.41× across binaries, cause unresolved). At `7ab58c9` (10M random), relocation moved 0.76–0.79× input bytes (~40% re-relocation), lock contention was negligible, scatter reached ~39 GB/s logical traffic (STREAM: 35 GB/s cached, 56 GB/s NT), and cycles split 39% tile sorter (28% L1 store misses on 12-bit second passes), 23% scatter, 26% copies, 10% bucket finishing.

<a id="full-width-root-movement"></a>

**Memory-controller check at `bbbfaf6` (Ryzen 7 8845H, random 10M `u64`, one hardware thread per core).** Five local blocks gated all four UMCs' read/write CAS counts around the public sort, excluding input restoration and verification. Median whole-call times at 1/2/4/8 cores were 51.3/28.0/17.7/12.4 ms. At eight cores the controllers sustained 41.6 GB/s including background traffic, versus 54.4 GB/s for an ordinary streaming copy and 61.7 GB/s for non-temporal streaming writes with streaming reads. Subtracting each block's idle rate recovered 4.35 GB read and 4.29 GB written for a calibration with 4.295 GB expected each way; the eight-core sort incurred about 436 MB of read and write traffic per 80 MB input. These are system-wide counter estimates sensitive to background traffic. In a separately instrumented binary, eight-core root scatter took 3.94 ms at 47.7 GB/s and ledger completion including child sorting took 8.25 ms at 38.6 GB/s. These phase averages show higher bandwidth demand in scatter and more elapsed time in completion; shorter intervals can still saturate. Sorting on four cores with the other four streaming large arrays took 130.9 ms versus 19.4 ms idle and 19.6 ms with the same loop on L1-resident arrays. This establishes sensitivity to shared-memory contention on this workload. A twelve-block comparison of explicit next-source prefetch against an instruction-width-preserving NOP patch gave median prefetch/no-hint time ratios of 1.011 serially and 0.999 at eight workers; identical-copy A/A medians were 0.959 and 1.020. The hint did not establish a gain.

A five-block prototype screen on the same host compared complete sorts with reference outputs, using UMC bytes corrected by each block's idle rate. For 10M full-width random `u64`, aligning shard/bucket edges and placing full blocks through disjoint permutation chains took 16.73 ms at eight workers (562 MB estimated UMC traffic) versus 12.22 ms for the current engine (425 MB). Single-read bucket distribution with an 80 MB reusable arena, private overflow tails and final-band sorting in the original slice took 11.43 ms (estimated 402 MB vs 425 MB per sort), but serial took 63.07 ms vs 51.28 ms. A histogram-directed streaming scatter that left the result in a reusable second buffer took 10.94 ms at eight workers (391 MB) and 64.25 ms serially. The arena allocation was outside timing. These screens lack independent code-placement controls and do not establish a general benefit from changing the full sort's workspace contract. For 10M direct `u64` with a common high 48-bit prefix and random low 16 bits, a prototype that confirmed the prefix while counting all 65,536 suffixes and regenerated the keys took 10.44 vs 27.98 ms serially and 5.25 vs 11.25 ms at eight workers. One histogram occupied 512 KiB per shard. This is evidence for evaluating a budgeted wider counted window on direct keys; the screen covered one distribution and no arbitrary record payloads.

The same five-block study also tested 1M random 128B records with repeated maximum keys. Sorting compact key/index descriptors, then gathering payloads into an output allocation and copying back, took 102.0/44.0 ms (serial/eight workers) versus 56.1/51.5 ms for the public sort. Returning the output allocation took 94.2/35.2 ms. These linear-space paths reduced parallel elapsed time on wide records but increased serial cost; they leave the full sort's in-place workspace problem open.

**Cache-local scatter and root-only control on full-width keys.** On the same 10M random input, scattering inside 32,768-record tiles and then gathering their fragments into final bands for sorting took 12.70 vs 12.66 ms at eight workers and 63.58 vs 50.65 ms serially. This prototype used a reusable 80 MB arena. It also lost on 90%-one-key and sorted inputs without the engine's adaptive routes. In a separate seven-block diagnostic binary, replacing only the parallel root child callback with a no-op kept the real eight-bit scatter and source ledger; the resulting slice matched a reference stable sort by the high byte on every call. The root-only control took 12.91 ms versus 16.88 ms for complete sorting in that binary. Child sorting normally overlaps movement, so subtracting these times does not isolate child CPU time. Root distribution and contiguous placement alone consumed most of the elapsed time on this input.

Historical bounded staging vs materialization (block permutation + sequential 7.4 ms compaction chain) at equal root plans (8 workers, 10M random, median ms): `u32` 7.7 vs 11.1 (1.33×, only direction passing both copies), `{u32,u32}` 14.0 vs 16.8 (1.15–1.19×), `u64` 18.3 vs 17.0 (0.97–0.98×), `{u64,u32}` 35.5 vs 31.7 (0.86–0.91×). All four lay inside the [former staging window](https://github.com/Yikai-Liao/tessera-order/blob/76a985fd47275ef60b024d7b0b20c237a1069efb/docs/design/engine.md#bounded-staging); uniform roots above it remain unmeasured.

**Parallel argsort (directional 3-block screen at `c7e0aa5`, Ryzen 7 8845H, CPUs `0,2,4,6,8,10,12,14`, `powersave`, boost/SMT on, Rust 1.100.0, alignment flags, including O(n) index output allocation; no placement controls):** whole-call speedup vs paired serial `argsort` (serial A/A 0.86–1.14 at 1M random, 0.98–1.02 at 10M random, 0.76–1.24 at 1M `skew99`/`sorted`) at 4/8 workers on random 1M/10M inputs: `u64` 3.54×/5.11× (1M) and 2.91×/3.80× (10M), `{u64,u32}` 3.40×/4.15× (1M) and 2.76×/3.31× (10M), `record128` 3.54×/5.30× (1M) — 10×–37× faster than `rayon par_sort_by` on indices and within 1.02–1.50× of `par_sort` at 8 workers, with O(P√n) workspace beyond the returned index vector (10M random `u64`: 9.0 MB at `t4`, 13.7 MB at `t8`, vs `par_sort` 8.7 MB / 13.1 MB). `d16` scaled 2.0×–2.5× at 1M and 1.28×–1.40× at 10M; `sorted` scaled 1.45×–2.39× with 0 B extra workspace; `skew99` scaled 1.94×–1.97× at 10M, while 1M `u64/skew99` at `t4` ran 1.37× slower than serial `argsort` (block range 1.37–1.74×; serial hits `SourceOrder`, while `par_argsort` runs a serial `scan_varying_bits` pass over the 990k-element zero-prefix tie bucket).

<a id="sparse-order-as-source-spans"></a>

### Sparse order and stable endpoints

Local Ryzen 7 8845H ratios (reference / Tessera; full-sort reference `ddb2f6d`). Run sparse discovery *after* insertion and *after* parallel scheduling: trying it first on 65,536 1%-adjacent-swap records slowed throughput (0.31× `u64`, 0.68× 16B rows, 0.58× 128B records), and running it before parallel scheduling on 1M distant-swap records slowed 4-worker sorts (0.73×/0.80×/0.96×). On 65,536 random 128B records against `select_nth_unstable_by_key`, bounded ends reached 1.15–1.26× at ranks 1–4 and 0.67× at rank 0, while the median reached 0.48× (`random`) and 0.38× (`d16`); whole-slice tie checks (0.53×) and membership bitmaps (0.43×) still moved payloads stably. Keep the disjointness proof bounded to the end.

In `refine/indices.rs` (stable source permutations), routing packed index words through a fresh root partition was +29.7% slower than `ddb2f6d` on 65,536 random `u64`, while bare indices without packing dropped 1M random 128B argsort from 6.80× to 3.68× vs `slice::sort` index sorting; direct sparse span application raised 65,536-record 99%-skew wide-record cached-key sorting from 0.87× to 2.70× vs `slice::sort_by_cached_key`.

#### Stable endpoints

For rank 0 or `len - 1`, one forward scan tracking both the winner and whether the displaced endpoint has a peer avoids a second scan, block metadata and heap allocation (0 extra heap across all 24 screened cases). On 65,536 random 128B records, two-pass min/max search reached 0.65×/0.64× and general bounded-end permutation 0.77×/0.73× of unstable stdlib selection, vs 1.04×/0.95× for the single scan ([issue #242](https://github.com/Yikai-Liao/tessera-order/issues/242)). Cross-build Ryzen 7 8845H comparison (`ce88a8f` → single scan, unstable stdlib / stable Tessera, 9-block A/A in brackets):

| Random records | First rank | Last rank |
| --- | --- | --- |
| `u64` | 0.33× → 0.50× [0.98, 1.02] | 0.51× → 0.70× [0.77, 1.23] |
| 16-byte row | 0.62× → 0.90× [0.86, 1.14] | 0.43× → 0.68× [0.71, 1.29] |
| 128-byte record | 0.68× → 1.04× [0.96, 1.04] | 0.71× → 0.95× [0.76, 1.24] |

Reverse and `d16` endpoints improved across all three widths. In initial cross-build elapsed times, three cases took longer even where opponent-relative ratios rose: `u64/distant-swaps` first (+8%), `row/distant-swaps` last (+3%) and `u64/random` last (+10%, where the standard selector also slowed in the candidate build, raising the table's relative ratio from 0.51× to 0.70× despite slower Tessera elapsed time). Longer-sample repeats lowered last-rank elapsed times on `row/distant-swaps` (−9%) and `u64/random` (−31%), while `u64/distant-swaps` first was not repeated; cross-build timings cannot isolate the source effect. Full-sort A/A controls stayed neutral (widest A/A 0.57–1.43), leaving small costs unresolved.

<a id="serial-slice-operation-baseline"></a>
<a id="stable-category-partition-baseline"></a>

### Serial slice-operation and category baselines

These screens cover the pre-0.2 development surface (including operations [removed before 0.2](operation-extensions-proposal.md#release-surface-alignment)) and predate `refine/indices.rs`; current comparisons live on the [implementations page](../benchmarks/implementations.md).

- **Pre-0.2 serial slice operations (65,536 and 262,144 records; `u64`, 16B rows, 128B records × `random`/`d16`/`zipf2`; 9 paired blocks):** random partial workloads saved substantial work against stable full-sort references (`slice::sort`, Glidesort, Radsort), while native unstable `select_nth_unstable` beat stable selection on every measured Top-k/prefix case and most single ranks (weaker tie contract). Stable-opponent losses were concentrated in `zipf2` (argsort 0.83–0.99× vs `slice::sort`, segments/multiple-selection 0.79–0.86× vs `slice::sort`) and 128B segments vs Radsort (0.90–0.98×).
- **Removed category partition entries (i7-10875H, 3 blocks, 4,096 and 65,536 records, 2/7/257 categories):** dedicated category movement beat sorting compositions on 117/126 pairs; all 9 losses were constant-category 128B records (+5.7% to +37.5% vs `slice::sort`/Glidesort, +1.5% vs Radsort), where distribution still moved records even when all keys fell in one bucket (isolated contribution unmeasured). At 257 categories and 65,536 `u64`, peak extra heap reached 1.18 MB (> 524 KB input) from block floors.
- **Cached-key range routing vs removed count-taking partition (Xeon Gold 6140, 3 blocks; ratios = cached-key grouping + offset construction divided by count-taking movement):** routing `sort_by_cached_key` by key *type* paid for the type's full range (`u8` always allocated 256-bucket floors: 0.60–2.25 MB vs 27–211 KB; `u16` always fell back to index pairs). Routing by the cached keys' *actual varying bits* scaled heap with observed categories and finished two-category constant inputs in 0.47–0.87×, trading 0.84–2.23× at two categories and 1.36–2.12× at 7–257 categories on nonconstant grouping to remove the count-taking public API. That ratio mixes two distinct costs: the structural second pass from not knowing the category range up front (~1.4× without offset rebuilding on 65,536 `u64`), plus the extra classifier pass paid by the timed cached-key composition to rebuild returned offsets (public `sort_by_cached_key` returns no offsets and skips that pass).

## Structure analysis

Compare constructions by their rules, states and invariants, not source length. A replacement must satisfy [semantics](../../conformance/semantics.md) and the [per-case acceptance rule](../../ROADMAP.md#simplification-candidates). The maintainer-approved study ceiling is O(P^{3/2}√n) with fixed root fan-out R (excluding an n-record buffer); the public [O(P√n) bound](../../conformance/semantics.md#rust-rayon-entry-points) changes only with an explicit contract decision.

### Mechanism audit

Ownership is concentrated rather than proven minimal (paths under `rust/tessera-order/src/engine/`):

| Change | Authority and invariant | Coordinated docs/model edits |
|---|---|---|
| Sampling | `refine/plan.rs::KeySample` advises equality/occupancy (never certifies ownership/progress); `refine.rs::probe_order` samples adjacent order. | `explain/routing.md`, `sim/digits.ts` |
| Tile capacity | `tile.rs::capacity` and `finishing_capacity` derive counts from byte and `Cursor` budgets. | `explain/tiles.md`, `sim/digits.ts` |
| Partition selection | `plan_node` feeds serial `execute_node` and parallel `sort_root`; both classify with `KeyDigit`/`Rank` and `Split::equality`, consuming the top varying bit. | `explain/routing.md`, recovery/inconsistent-key tests |
| Block layout | `block.rs` owns chains, [block sizing and scratch/free-reserve split](../explain/block-partition.md#choosing-the-block-size), and scatter recovery; `block/finish.rs` owns descriptor costs and one source ledger for serial and parallel completion. | `explain/block-partition.md` (replayed via `trace.rs`) |
| Task size | `refine/parallel.rs` owns cutoff, shard quota and scratch pool; `block/parallel.rs` clamps shards and runs bucket finishing. Reentrant callbacks forbid assuming one live buffer per worker. | `design/engine.md`, parallel/memory tests |

| Structural alternative | Mechanism trade-off and disposition |
|---|---|
| **C: Direct source ledger** | **Chosen ([#120](https://github.com/Yikai-Liao/tessera-order/pull/120), [#154](https://github.com/Yikai-Liao/tessera-order/pull/154)).** Retires parallel permutation/compaction recovery and private staging within O(P√n); keeps source-protection metadata. See [shared ledger study](#shared-ledger-study). |
| **A: Independent packing** | **Rejected ([#117](https://github.com/Yikai-Liao/tessera-order/pull/117)).** Removes owner locks/free caches but adds O(P^{3/2}√(Rn)) snapshots, keeps permutation recovery, and lost up to +26.9% in 4-thread screens. |
| **B: Scattered completion** | **Modeled rejection.** Gather–append–compact adds a third full-record transfer and a post-join sequential copy ([`scatteredCompletion.test.ts`](../.vitepress/theme/sim/scatteredCompletion.test.ts)). Other scattered forms remain unexcluded. |
| **Fused order/variation scan** | **No saving-preserving construction.** Must keep masked early exit, constant vector reduction, ascending SIMD and strict-descent savings; separate modes restore current mechanisms. |
| **Block passes for tiles** | **Not prototyped.** Block scatter+materialize adds packing over alternating tile buffers and lacks an LSD replacement. |

<a id="post-ledger-simplification-proposal"></a>

### Post-ledger simplification

Evaluated against the merged source-ledger engine; [ROADMAP.md](../../ROADMAP.md#simplification-candidates) tracks remaining unimplemented candidates.

| ID | Scope | Status and conclusion |
|---|---|---|
| S1 | One explicit `fearless_simd` direct scan & non-dispatching insertion scan | **Done & accepted** ([#126](https://github.com/Yikai-Liao/tessera-order/pull/126), [#128](https://github.com/Yikai-Liao/tessera-order/pull/128)); see [above](#shared-explicit-direct-key-scan). |
| P1 | Retire private staging; stream with the bounded [whole-child tile allowance](../explain/tiles.md#parallel-child-allowance) | **Shipped ([#154](https://github.com/Yikai-Liao/tessera-order/pull/154)).** Initial hosted screens ([#152](https://github.com/Yikai-Liao/tessera-order/pull/152)/[#153](https://github.com/Yikai-Liao/tessera-order/pull/153)) vs `76a985f` showed 4T `u64/random/4M` +6.6% ordinary vs −5.0% extended, and exposed that enlarging *descendant* tiles regressed `u64/bimodal/1M` (+27.4%), motivating the whole-child-only allowance. Current regression and trend coverage follow [continuous benchmark cases](../development/continuous-benchmarks.md#cases) and [main tracking](../development/continuous-benchmarks.md#main-long-term-tracking); the 10M/8-worker private-staging comparison left open in #154 and placement-controlled source attribution remain unmeasured rather than covered by CI, without reviving pre-0.1 commits as merge gates. |
| N1/N3/N4 | Shared `Classify` (`KeyDigit`, `Rank`) and `Split` completion | **Done** ([#158](https://github.com/Yikai-Liao/tessera-order/pull/158)). Keeping classification state owned by scatter and full-width `Rank` arithmetic avoids the borrowed-extractor and partial-register hot-loop slowdowns seen before #158. |
| N5 | Shared node and tile recursion | **Stopped after tile child unification ([#145](https://github.com/Yikai-Liao/tessera-order/pull/145), −0.1% hosted).** Unifying `sort_child` with `tile::Scratch::finish_child` would either add order-confirmation scans to every MSD bucket or leak tile scratch/pointers across the tile boundary. |
| N6 | Equality digit consumes the top varying bit | **Shipped in 0.1.0 (`ecc1306`).** Fixes stack-overflow depth on peeled equality chains; ongoing coverage follows [continuous benchmark cases](../development/continuous-benchmarks.md#cases) and [main tracking](../development/continuous-benchmarks.md#main-long-term-tracking) without a retroactive pre-N6 `baa2710` gate. See below. |
| T2 | MSD-only tile finishing | **Rejected** ([#138](https://github.com/Yikai-Liao/tessera-order/pull/138)); see [above](#rejected-or-on-hold). |
| X1/X2 | Reconstruct direct keys from counts; single `Extract::DIRECT` fact | **Done** ([#146](https://github.com/Yikai-Liao/tessera-order/pull/146), −0.3% hosted; solo `u64/random/1000` +7.4% alert unreproduced locally or on rerun). See below. |
| P4 | In-place `Partition` directory; retire `ends` pool | **Done** ([#144](https://github.com/Yikai-Liao/tessera-order/pull/144), −0.3% hosted). Returning `Vec<usize>` avoids stacking parent+child block scratch during compaction callbacks. |
| P5 | Deferred parallel child continuation | **Shipped.** Oversized unfinished children skip the movement callback and continue sequentially after parent scratch drops ([parallel root completion](engine.md#parallel-root-completion)); see resource model below. |

#### Equality digit consumes the top bit

Previously, equality splits left outer bands with all candidate bits, allowing consistent keys (placing a new minimum on sampled indices) or changing keys to peel a slice to stack-overflow depth (`peeled_equality_chains_stay_shallow`). `key::Rank` now partitions into four buckets split at both the sampled key and the highest varying bit's boundary: every unfinished bucket holds the top bit constant, bounding node depth and retained boundary vectors by key width for any extractor, retiring `plan_after_equality` and parallel equality chains, and supplying the continuation bound required by P5.

#### X1/X2: Reconstruct direct keys from counts

Sealed `RadixKey` encodings are bitwise bijections (preserving NaN payloads, signed zero, `Reverse` and omitted `KeyHalf` halves). `KeyCounts` reconstructs each bucket's key from one encoded key's shared outside bits plus the bucket digit, so parallel counting reduces histograms only. `Extract::DIRECT` couples uncached tile scatter with serial/parallel count-fill eligibility through one sealed unsafe fact, preventing disagreement; widening the existing counting-window width requires a separate budgeted routing experiment (table init, reduction and O(P·2^width) space).

#### P5: Recursive parallel nodes

A restricted schedule stays within O(P√n) space: finish balanced siblings in the movement callbacks, join all parent jobs, drop the extra shard `local_buffers`, the ledger and the finisher `pool` while reusing shard 0's single `Buffers`, and then continue sequentially in DFS order on each deferred unfinished child chosen by [parallel root completion](engine.md#parallel-root-completion). Because every deferred child exceeds `len / shards`, at most `shards - 1` children defer per level, retaining only `ends: Vec<usize>` (`<= R` entries per level) and candidate masks across transitions. Key-width depth (N6) bounds recursion depth (`<= 128`) and retained boundary vectors (`O(W·R)`), only one parallel phase is live per public invocation, and no lock or permit spans user code; broader concurrent frontiers would need a new space proof.

#### Structural acceptance needs calibration

Distinguishing structural from routing changes guides evidence choice, but fixed-work instruction counts do not establish latency equivalence (they miss cache, vector width, dependency chains, dispatch and contention, and Callgrind's ISA can differ from the host). Equal instruction counts do not waive timing alerts; until a calibrated structural lane is approved, the per-case rule and [source-attribution controls](../development/benchmarking.md#additional-source-attribution-controls) stay in force.

<a id="shared-ledger-study"></a>

### Completion studies

- **Direct source ledger (C, [PR #120](https://github.com/Yikai-Liao/tessera-order/pull/120), accepted):** protects the full destination prefix before resolving its relocatable source, eliminating the first C prototype's per-bucket block temporary and mandatory streaming copy ([PR #118](https://github.com/Yikai-Liao/tessera-order/pull/118), rejected as submitted on process-level 4-thread alerts up to +22.6% on `row_u64/skew99/1M` and +13.4% on `u64/skew99/1M`, without isolating source effects). Retires parallel cycle snapshots and sequential compaction recovery within O(P√n), with the scoped `skew99/1M` exception listed under [open losses](#landed-with-open-losses). Above-window revision timing and placement-controlled skew attribution remain open.
- **Independent packing (A, [PR #117](https://github.com/Yikai-Liao/tessera-order/pull/117), rejected):** permutes blocks then snapshots unread source suffixes per segment before packing (`O(P²Rb) = O(P^{3/2}√(Rn))`, exceeding the public bound). Removed owner locks and free discovery, but kept permutation recovery and triggered process-level 4-thread alerts on wide `sparse_digits/1M` (+26.9%) and `u64/far_swaps/1M` (+15.9%), rejecting the prototype as submitted without ruling out other packing forms. Dependent frontier waiting would reintroduce coordination and deadlock hazards under suspending callbacks.
- **Scattered completion (B, modeled rejection):** per-node arenas risk linear frontier growth; a P-lane gather–append–compact arena retires staging locks but turns direct placement into three full-record transfers plus a post-join sequential materialization ([`scatteredCompletion.test.ts`](../.vitepress/theme/sim/scatteredCompletion.test.ts)). See the [full-width root measurements](#full-width-root-movement) for the costs of block permutation, tile-local scatter followed by gathering, and a reusable linear arena.

#### First child pass during parent-band placement (tested on Copy records)

A prototype at `bbbfaf6` gathered one bucket's live source prefixes in stable shard and chain order into worker scratch, retiring each source through its verified owner. After counting the child digit, it protected the whole destination and scattered from scratch directly into the final band. The first contiguous version of that band was already partitioned by the child digit. The matched control placed the parent first, then ran the identical child pass and finisher.

On 10M full-width random `u64` (Ryzen 7 8845H), a 14-bit child digit lost substantially against the public sort. A four-bit digit, preserved candidate bits and reusable tile workspace recovered near parity. In seven shuffled process blocks, the final fused/public paired latency ratio was 0.976 serial (4/7 wins) and 1.030 at eight workers (3/7 wins); against the matched child-pass control it was 0.989/0.952. There were no independent placement controls. Eight-worker idle-corrected UMC traffic was 442 MB per fused sort versus 445 MB for the public sort. All records entered the fused path with a relaxed 65,535-record cap, while none entered with the ordinary serial 8,192-word tile cap. At one million records, the final prototype also lost on random words and stable keyed rows. The fixed root bypassed adaptive skew and ordered routes.

The movement counters explain the limit: gathering a bucket early frees its own sources, but its final band still intersects other buckets' live sources. Root evacuations fell only from 69.4 to 68.8 MB (eight workers) and rose from 78.1 to 78.4 MB (serial) on an 80 MB input, compared with ordinary placement at the same root. The fused path still gathers and scatters every admitted record. Peak extra heap grew from 3.79 to 4.33 MB serially and from 11.21 to 13.76 MB in parallel. Reopen this direction with a mechanism that materially reduces cross-bucket destination conflicts or removes a full transfer without paying for another pass.

The prototype verified stable outputs for Copy words and keyed rows. General owned records need a recovery guard for scratch-held records after their sources retire, with stable shard order, frozen classification, no locks spanning user code and allocation-free restoration. A production construction also needs a proof of live scratch bounds for suspended callbacks and progress when protecting whole bands. See the [root movement measurements](#full-width-root-movement) and the other completion studies above for the alternatives already screened.

#### Striped scatter into estimated destination bands (Copy prototype, rejected as measured)

Gemini 4 Neon proposed and implemented a two-phase alternative to the source ledger. It divides estimated destination bands into disjoint rounds of stripes, reads one stripe per band, counts and groups the round in scratch, and writes each bucket into its own stripe with bounded overflow storage. Counts indexed by source band, destination bucket and round restore global input order during completion. Estimated and actual band boundaries are monotone, so overlapping destination bands induce an acyclic dependency order; backup of cross-worker stripe fragments permits independent completion ranges. A child scatter and ordinary tile-sized finishers restore the final band. When overflow or a large child exceeds the prototype's budget, it restores stable source order and invokes the existing engine. The prototype supports Copy records and consistent extractors; it does not establish the production workspace or unwind contract.

At `bbbfaf6` on Ryzen 7 8845H, three preliminary blocks screened six-bit and seven-bit roots, 4/8 KiB stripes and cached versus non-temporal stores. The best eight-worker point estimate used seven bits, 8 KiB stripes and non-temporal writes. Seven additional randomized process blocks of five complete 10M full-width random `u64` sorts each compared that geometry with equal-width bands, sampled bands and the real public sort in the same binary. Each repetition matched an independent stable reference. All records entered the candidate path, without fallback.

| 10M random `u64` | Serial ms | Eight-worker ms | Eight-worker UMC MB/sort |
|---|---:|---:|---:|
| Public sort | 56.59 | 13.50 | 436 |
| Equal-width bands | 64.64 | 18.35 | 429 |
| Sampled bands | 66.26 | 20.15 | 475 |

Paired candidate/public median latency ratios were 1.134/1.368 (equal-width) and 1.166/1.511 (sampled) serially/at eight workers, with zero wins in all seven blocks for each pairing. Idle-corrected serial UMC estimates were 546/368/365 MB respectively, but system-wide background and cache residency limit attribution. In separate phase-gated eight-worker runs, the first scatter alone took 8.39 ms and 206 MB (equal-width) or 9.36 ms and 233 MB (sampled). The lower preliminary UMC point estimate did not generalize to the seven-block result.

The geometry delivered the intended savings in destination conflicts: equal-width bands spilled about 1.00 MB and backed up 0.07 MB of cross-worker sources; sampled bands spilled 2.82 MB and backed up 1.45 MB. However, each round counts and reads its source stripes again to group records in scratch, transposes its count matrix, and writes the groups back. Completion reads fragmented source order and scatters it again. Gated cycle samples on the equal-width path placed 30% in the round scatter and 33% in band completion, with another 4% in non-temporal copies; reduction in conflict copying alone did not reduce elapsed time. Allocator measurements (one fixed seed) gave peak extra heap of 3.69/11.37 MB (public), 4.21/12.60 MB (equal-width) and 8.99/20.18 MB (sampled), serial/parallel.

Three-block one-million-record controls for sampled bands also lost on random and tie-heavy 16B rows and on sorted words (the prototype bypasses order preparation), while 90%-one-key inputs fell back. A biased word distribution (80% of keys confined to the low 60 bits, remaining keys full-width) ran 6.57 to 2.13 ms at eight workers but 4.42 to 5.74 ms serially; that narrow result does not establish a general gain. All process timings lack independent code-placement controls. Reopen striped placement with a cheaper complete round and stable completion construction, demonstrating measured traffic and whole-call savings under sampled geometry as well as the equal-width control. A production version would also need bounded spill/metadata lifetimes across input sizes, reentrant callback progress and owned-record recovery.

#### Recovering the savings of striped placement (follow-up)

A one-read round replaces the original histogram-directed compact scratch layout with fixed-capacity bucket slots and stable overflow lists. It derives each source stripe's counts from cursor differences. An initial slack-and-retry version restored the two-pass path before any source overwrite on exhaustion; the sampled geometry retried all 77 rounds in its 10M test. The subsequent overflow lists keep the single classification pass under uneven capacities. A further variant redirects each bucket's write pointer from scratch to its home stripe after that stripe has been completely read, eliminating the pending copy for later records. Both retain stable per-source counts and the original completion/fallback rules.

At `bbbfaf6`, seven randomized process blocks of five sorts per case on the same 10M uniform `u64` workload gave the following medians. The first-phase-only comparison used separate gated runs, and each complete output matched an independent reference.

| Variant | Serial ms | Eight-worker ms | Eight-worker UMC MB/sort | Eight-worker paired time ratio / wins |
|---|---:|---:|---:|---:|
| Public | 57.99 | 15.19 | 435 | — |
| Original equal-width stripes | 66.59 | 18.59 | 477 | 1.276 / 0 of 7 |
| Equal-width one-read | 69.43 | 13.37 | 374 | 1.005 / 3 of 7 |
| Sampled one-read | 72.71 | 15.03 | 404 | 1.066 / 3 of 7 |
| Equal-width incremental direct writes | 67.86 | 14.97 | 391 | 1.060 / 2 of 7 |

The equal-width one-read candidate reduced eight-worker gated first-phase time from 7.74 to 5.71 ms, with no whole-call parallel gain established by paired ratios. Its serial paired ratio was 1.248; the sampled one-read ratio was 1.254. Smaller stripes and larger slack did not establish a better combination in three-block screens. The sampled one-read and incremental variants also regressed random and tie-heavy 16B rows at one million records.

Separate five-block core-PMU measurements on the same geometry identify the cost of preserving source order. Eight-worker retired instructions per sort were 625M (public), 740M (original striped) and 766M (one-read); demand L2 data requests were 25.0M, 37.9M and 38.1M, while demand L2 misses were 2.41M, 1.77M and 1.58M. Lower off-chip volume therefore coexisted with more instructions and more on-chip accesses. Striped ordering converts each bucket from physical round order into source-band order, visiting roughly 1.26M count-matrix cells across the 77 rounds and 128 source and destination bands. Eight-worker branch misses were 0.36M public, 2.27M original striped and 2.40M one-read. Consuming the same physical stripes in round order with the same child scatter (direct-value control, still constructing the matrix) reduced branch misses to 0.33M and instructions to 693M; this control cannot preserve distinguishable equal-key records.

Three-block completion controls did not recover a general improvement. Coalescing stable fragments in a 4 KiB buffer before child scatter added local copies and lost against the ordinary one-read equal-width path (13.70 vs 12.58 ms at eight workers, with the public sort at 12.95 ms). Gathering the full band in stable order and sorting afterward took 19.89 ms vs 17.65 ms for the original fused equal-width path in its own study. Coarser 4–6-bit roots with one whole-band gather followed by cooperative parallel sorting reduced first-phase time to about 4–5 ms but took at least 25.93 ms overall, vs 13.03 ms public. Gathering in physical order, argsorting the band, and repairing equal-key indices by source-band/round rank preserved duplicate stability but ran 23.42 ms at eight workers on 10M random words (13.46 ms public); random/tie-heavy 1M rows took 3.24/16.77 ms (1.76/1.84 ms public). All were Copy-only process-level screens.

Removing the source-order count matrix entirely is valid for direct primitive values with indistinguishable equal keys. A separate seven-block screen tried this control with double-read and one-read scatter, on equal-width and sampled bands. The equal-width one-read path took 11.31 vs 13.38 ms at eight workers (paired ratio 0.819, six of seven wins; 346 vs 441 MB UMC), but 58.25 vs 54.00 ms serially (1.102). With sampled bands it took 13.27 ms (paired 0.964, four wins) and 60.52 ms serially (1.121). The double-read direct path stayed near serial parity on equal-width bands (0.985); it did not establish a general gain. A separate three-block core-PMU screen of the equal-width one-read matrix-free path measured 686M instructions, 35.8M demand L2 data requests, 1.09M demand misses and 0.44M branch misses at eight workers (public 625M/25.1M/2.40M/0.39M). The allocator-instrumented follow-up measured 2.98/11.29 MB extra heap on that path versus 3.69/11.41 MB public; sampled one-read matrix-free needed 7.77/18.92 MB. Direct-value correctness controls covered ties, skew and ordered input as well as the uniform workload. This isolates a possible gain when provenance is unnecessary, while the data-dependent sampled admission and keyed-record stability costs remain open. Reopen a general striped mechanism only with a cheaper stable construction that replaces the per-fragment work; lower payload evacuation or lower DRAM traffic alone is insufficient.

Further independent three-block screens of larger stripes (16/32/64 KiB requested, subject to the per-worker geometry cap) did not provide an inexpensive way to reduce the fragment count. With eight workers, equal-width one-read times were 17.01/23.81/22.28/21.10 ms at 8/16/32/64 KiB versus 15.81 ms public; UMC estimates rose from 371 MB to 612–764 MB with the larger requests. Serial 32 KiB improved that candidate to 60.81 from 71.52 ms (62.30 ms public), while sampled 32 KiB took 64.86 ms. The screen covered independent worker rounds; a cooperative shared round has different cache and scheduling costs.

#### Home-band block chains (second independent candidate)

Gemini 4 Neon reconsidered the striped construction and implemented monotone source-band chains. Estimated home bands are also source streams; each owns one chain per destination bucket across proportional read rounds, so concatenating chains in source-band order preserves stability without the source/bucket/round count matrix. Writers claim already-read home blocks through read and allocation cursors, use bounded overflow storage when no home block is available, and fall back to an off-home ledger when necessary. Next-digit histograms can be accumulated during root scatter; completion walks the chains into child scatter scratch or gathers the whole band for normal sorting. The working prototype uses Copy records, including distinguishable equal-key rows. It does not establish the public asymptotic scratch or callback recovery contract.

Initial three-block 10M full-width random `u64` screens showed conflict movement falling to a few MB but no complete-sort speedup. After cache-line separation, block-size and read-frontier changes, seven shuffled blocks of five sorts compared one fixed implementation with the same public entry. The default used 1 KiB blocks and 32/64 home bands serially/at eight workers; the other variants used 2 KiB blocks or full-band gather with 1 KiB blocks. Every call matched an independent stable reference, and all entered the candidate.

| 10M random `u64` | Serial ms | Eight-worker ms | Eight-worker UMC MB/sort | Eight-worker paired time ratio / wins |
|---|---:|---:|---:|---:|
| Public | 58.93 | 14.97 | 448 | — |
| Home chains, fused child scatter | 63.94 | 16.27 | 420 | 1.068 / 1 of 7 |
| Home chains, 2 KiB blocks | 63.27 | 16.51 | 437 | 1.098 / 1 of 7 |
| Home chains, full-band gather | 61.21 | 15.92 | 413 | 1.021 / 2 of 7 |

Candidate diagnostics counted 2.18 MB additional off-home/overflow and boundary movement at eight workers for the default and gather paths (1.27 MB with 2 KiB blocks; the metric is not the original ledger's evacuation counter). The prototype reported about 17 MB auxiliary workspace for the default/gather paths and 20 MB with 2 KiB blocks, above the earlier public allocator measurement. In separate gated three-block runs including plan and sliver setup, the default root took 9.31 ms and 160 MB UMC; full-band gather's root took 9.11 ms and 169 MB. The earlier public root scatter phase alone used 3.94 ms in a separate binary, so those timings motivate a matched phase comparison rather than exact source attribution.

Three-block whole-call core-PMU measurements at eight workers found public/default/gather retired instructions of 625/642/657M, demand L2 accesses 25.5/32.5/27.5M, demand L2 misses 2.78/2.51/4.23M, branch misses 0.41/0.47/0.49M, and cycles 422/479/483M. The source-order branching penalty of striped completion has disappeared, but memory accesses and execution cycles remain higher. Gated root cycle samples on the default placed about 83% in the record scatter loop and 11% in block allocation, while whole-call samples placed about 35% each in scatter and chain completion. Atomics are one cost rather than the dominant sampled root function. The 1M random/tie-heavy 16B row controls regressed even in the 2 KiB and whole-band gather variants; heavy skew and the biased input fell back, and ordered input bypassed the public adaptive route. The process screens have no independent placement controls.

A subsequent flat-chain-arena and alternative leaf-finisher prototype regressed further in a three-block screen (30.18 ms at eight workers with the default, versus 14.90 ms public); its full-band gather control took 16.18 ms. The final revised prototype, frozen after the agent's further iterations, was independently confirmed in seven more blocks. Public/default/2 KiB/gather times were 55.89/62.65/61.57/59.72 ms serial and 14.53/15.31/15.60/14.34 ms at eight workers. Paired eight-worker time ratios were 1.119/1.147/0.959 (3/0/4 wins out of seven); serial ratios were 1.136/1.096/1.073 (zero wins each). For the gather control, eight-worker corrected UMC fell from 473 to 413 MB and extra off-home/overflow/boundary movement was 2.22 MB, but prototype auxiliary accounting was 17.77 MB. One-million-record keyed random/tie-heavy row times at eight workers were 2.46/2.36 ms versus 1.84/1.76 ms public. All six focused release tests and every measured full sort passed exact reference checks. Reopen home allocation when a construction retains the inherent source order while showing both lower root scatter cost and cheaper cache-local completion. Eliminating the count matrix and most destination conflicts has not by itself established a general stable-sort improvement.

#### Exact-destination scatter from relocatable original blocks

A Copy-only prototype at `bbbfaf6` tried removing the intermediate bucket
chains altogether. An exact per-shard histogram gives every shard a stable,
disjoint final interval for each root bucket. Each shard consumes its original
logical source blocks in input order, even after relocation, and buffers a
single aligned output block per bucket. A full block goes directly to its final
physical position; the existing owner ledger evacuates any unread original
block that overlaps that destination. Partial shard/bucket edges wait until
the sources have all retired. Unlike aligned-block permutation, there is no
subsequent permutation or bucket-chain transfer.

On the Ryzen 7 8845H, three shuffled blocks of three timed repetitions compared
the ordinary eight-bit root with the direct-destination variant on 10M
full-width random `u64`. The fixed-root control used the real block partition
with no bucket callback. The fixed full sorter used that same root, calling
the public serial sorter for each completed bucket. The direct full sorter
used the identical child sorter after the root joined. Every root-only
partition matched an independent stable high-byte ordering, and every full
sort matched the complete stable reference.

| Variant | Serial ms | Eight-worker ms | Eight-worker UMC MB/sort |
|---|---:|---:|---:|
| Public full sort | 52.94 | 13.57 | 434 |
| Fixed root only | 20.36 | 11.56 | 390 |
| Direct destination, root only | 32.34 | 10.30 | 358 |
| Fixed full sort | 53.90 | 14.97 | 437 |
| Direct destination, full sort | 69.03 | 15.30 | 516 |

The direct root's paired time ratio was 1.613 serially and 0.943 at eight
workers (zero and three wins out of three); the complete sort relative to
public was 1.304/1.117 (no wins). Explicit 128- and 512-record blocks did not
recover a complete-sort gain. Separate allocator/ledger diagnostics on one
seed counted 78.04/70.23 MB of evacuation for the fixed root and 72.37/63.47 MB
for the direct root, serially/at eight workers. Peak extra heap for the direct
root was 5.23/10.22 MB versus 3.69/10.57 MB for the fixed root. Direct placement
removes the bucket-chain transfer but still moves most of an input's worth of
unread sources; the exact histogram also reads the whole input.

A follow-up borrowed each original block under its owner guard and rotated
full writer buffers into a pending list, publishing destinations only after
retiring that source. This avoids copying each original block to a private
read buffer. In three further shuffled blocks, the borrowed-source root took
26.39/11.15 ms versus the fixed root's 20.68/11.44 ms, with paired ratios
1.296/0.998. The complete borrowed-source sort took 62.88/16.82 ms versus
53.38/13.70 ms public, with no wins. Widening the borrowed-source root to nine
bits took 67.77/20.38 ms. The eight-bit borrowed-source root still evacuated
72.37/63.63 MB and needed 6.70/14.66 MB of peak extra heap in the separate
instrumented run.

To test the loss of cache-local child finishing directly, another three-block
comparison kept the existing fixed eight-bit partition and child sorter,
changing only when the child sorter ran. The deferred variant sorted the
contiguous buckets after root completion, like the direct-destination variant.

| Full sort | Serial ms | Eight-worker ms | Eight-worker UMC MB/sort |
|---|---:|---:|---:|
| Public | 54.62 | 13.79 | 443 |
| Fixed root, finish on placement | 53.79 | 14.72 | 426 |
| Fixed root, finish after join | 57.09 | 16.31 | 564 |
| Direct destination, finish after join | 63.83 | 15.01 | 492 |

Deferring the identical finisher cost a paired 1.055/1.111 times the
on-placement control, losing all three blocks at each worker count. The
direct-destination path reduces that deferred path's eight-worker point
estimate, but not the public sort's. The additional eight-worker UMC traffic
of deferred finishing is consistent with losing the cache-local overlap of
placement and child sorting. Root-only and full-sort controller counts have
different dirty-line lifetimes and overlapping work, so their differences are
not isolated child costs.

These are process-level screens without independent code-placement controls.
UMC counts are system-wide, corrected for each block's idle rate; serial
traffic is particularly noisy. The prototypes passed small stable keyed-row
checks with random, tied and skewed keys and non-block-aligned lengths; they
do not establish the general owned-record and unwind contract. Reopen direct
destination scatter only with a construction that eliminates substantial
unread-source evacuation **and** keeps child finishing local to final writes
(or avoids an intermediate root entirely). Savings from removing the root
chain transfer alone cannot be credited as a full-sort improvement.
