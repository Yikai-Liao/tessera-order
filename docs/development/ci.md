# Continuous integration

[`ci.yml`](../../.github/workflows/ci.yml) decides which engine, comparison, benchmark and site checks a change needs, runs the repository-wide checks and folds every result into the one required check, `ci-ok`. Each language's checks are a reusable workflow called only when its paths changed. [`ci_changes.ts`](../../.github/scripts/ci_changes.ts) holds the rules and their tests: the router diffs against the merge base and takes the first matching row of its `ROUTES` table, one row per path owner. Formatting, tooling type checks and tooling tests run on every change; other jobs follow the changed boundary:

| Changed boundary | Additional automatic checks |
|---|---|
| Library source or library manifest | Rust validation, Python validation, PR revision measurement and Docs (the figures replay the engine) |
| Library tests or Rust validation workflow | Rust validation |
| Python binding or Python CI workflow | Python validation |
| Root `Cargo.lock` | Rust validation, implementation comparison checks and PR revision measurement |
| Root `Cargo.toml`, `rust-toolchain` / `rust-toolchain.toml` or `.cargo/` | Rust validation, Python validation, implementation comparison checks and PR revision measurement |
| Native adapters or implementation-session tooling | Implementation comparison checks |
| Go benchmark worker (`bench/go/`) | Implementation comparison checks and Go PR revision measurement |
| Shared benchmark input digests | Implementation comparison checks |
| Shared benchmark Rust inputs, adapter kernels, plan selection/expansion, sampling or build configuration | Implementation comparison checks and PR revision measurement |
| Revision execution or shard validation | PR revision measurement |
| Reports, status, local experiment commands or publication tooling | Repository tooling checks only |
| Python public-call benchmark fixtures | Repository tooling checks only; run the installed-package experiment locally |
| Markdown, site inputs, shared figure templates or the figure engine (`rust/tessera-trace/`) | Docs |
| Go module (`go/tessera/`) | Go validation, implementation comparison checks and [Go PR revision measurement](continuous-benchmarks.md#go-pull-requests) |
| Go rules or the Go CI workflow | Go validation |
| Shared golden vectors (`conformance/vectors/`) | Rust and Go validation |

Rows that select PR revision measurement for shared tooling (plan, sampling, catalog, build configuration, package and Cargo manifests) select it for Go as well, since Go preparation runs the same plan and sampler; Rust engine sources select only the Rust measurement. Go module changes also rerun the implementation harness because its Go worker imports the module through a local replace directive. A Rust-engine-only PR fetches no native sources, installs no TBB and skips the implementation harness (`Implementation harness (Rust, C++ and Go)`, job ID `comparison`): its automatic checks are library correctness and the `prepare → measure → report` revision measurement. Comparator-only changes skip the library platform, Miri and sanitizer jobs. Shared build inputs select both.

Issue and PR templates, Dependabot configuration, agent skills (`.agents/` and `skills-lock.json`, refreshed manually with `npx skills update -p -y`), `fuzz/`, manual diagnostics and the separate title, DCO and release workflows select no extra lane. A path no row names, an unavailable base and manual dispatch select all lanes, so a new kind of file needs a row. The opt-in [main performance workflow](continuous-benchmarks.md#main-long-term-tracking) is independent of these lanes and `ci-ok`. PR updates cancel obsolete runs; each main push has its own concurrency group, so a later non-docs push cannot cancel a pending site deployment.

### Reuse of verified lanes

A PR push skips a selected lane when an earlier run of the same PR passed that lane with identical inputs, so a documentation-only push after a verified engine change runs formatting, lints and Docs only. The router fingerprints each lane's inputs: the mode and blob ID of every tracked file whose `ROUTES` row selects the lane, including unrouted files, plus all of `bench/` and `tools/`. A row says when a change alone needs the lane. Tooling such as report classification can still change a lane's result or verdict without scheduling the lane. Checks fingerprint the tested merge commit. Measurement fingerprints the PR head together with its merge base, because a new base changes the comparison without changing the head.

When `ci-ok` passes, the `record` job uploads one artifact per selected or reused lane, named by lane and fingerprint. The next push looks those names up. It accepts an artifact only if the artifact's run tested a commit of this PR after the merge base, and only if no commit in that range changed `.github/`, `.env*`, `package.json`, `bunfig.toml` or `tsconfig.json`. These are the files that decide reuse, and a run whose deciding code was altered could record a fingerprint it did not verify. Artifacts, unlike cache entries, name the run that uploaded them. A failed lookup runs the lane. A reused measurement carries to the new head the `Benchmarks (rust)` or `Benchmarks (go)` check that the marker's run published or carried in the [PR benchmark workflow](../../.github/workflows/pr-benchmarks.yml)'s `report` job. Measurement is reused only where reports publish checks, so Dependabot and fork PRs measure every time, and the `changes` job summary links the run each reused lane came from. Pushes to `main` never reuse.

## Lanes

Keep lanes bounded: the account's 20 concurrent slots are shared by benchmarks, checks, other PRs and other repositories, with no priority or preemption. Continuous measurement builds once and takes its matrix width from [`CONTINUOUS_SHARDS`](../../bench/continuous/paired.ts); no test waits for it ([capacity](continuous-benchmarks.md#capacity-and-recovery)). Go measurement takes the smaller of its prepared case count and [`GO_CONTINUOUS_SHARDS`](../../bench/continuous/paired.ts) as its width and runs beside the Rust shards without reducing them.

| Check | Pull request | `main` |
|---|---|---|
| Repository-wide formatting, lints, type checks and CI scripts | `lint` | the same |
| Library tests | Linux stable and MSRV, macOS stable, Windows stable | all four platforms, stable and MSRV |
| Miri: serial backend and Rayon ownership fixtures | two parallel jobs | the same |
| AddressSanitizer | two parallel jobs (serial and Rayon) | the same |
| `cargo package` | in `rust / lint` | the same |
| Go tests, each with formatting and vet | Linux amd64 and macOS arm64 in scalar (`GOEXPERIMENT=nosimd`) and SIMD modes, Windows amd64 scalar; at most three cells run at once | the same |
| Go race detector (both build modes), a 20-second run of each fuzz target | `go / Go race and fuzz` on Linux | the same |
| Paired continuous measurement | one preparation job and the configured complete-case shards, inputs up to 1M | none; independent opt-in absolute-time tracking on relevant pushes |
| Implementation harness tests, doctests, native smoke checks and report generation | `comparison`, for affected comparison/shared inputs | the same |
| Python binding lint, Rust tests, stub check (`mypy --strict`) and wheel tests | Linux 3.13 `abi3` (with and without NumPy), Linux 3.10, macOS 3.13 `abi3`, Windows 3.13 `abi3` | the same; release wheels cover the remaining platform/ABI combinations |

Cargo caches are saved from `main` only. Pull requests, including those into long-lived branches, restore `main`'s copies and save nothing, so each key keeps one copy within GitHub's 10 GB repository limit, and PR copies cannot evict the caches every PR restores. A PR that changes a cache key builds that cache cold until it merges. PR benchmark preparation shares the [aligned-build dependency cache](continuous-benchmarks.md#capacity-and-recovery) with main static Rust tracking, saving from PRs only while automatic main tracking is disabled.

### Architecture and repository policies

`bun run lint:architecture` runs the [source checker](../../.github/scripts/check-architecture.ts) in the repository-wide lint job across tracked sources, non-ignored worktree additions and canonical repository symlinks.

- Keep the Rust engine private. The checker rejects visible modules other than `thresholds` and glob re-exports in the [engine facade](../design/engine.md#knowledge-boundaries), so `engine/mod.rs` alone lists what adapters can reach; it requires `pub(in crate::engine)` on the top-level `Workspace` in `engine/workspace.rs` and flags direct paths from the engine to `algorithms` or imports of the crate root.
- Scope Rust safety-lint exceptions locally. `allow` and `expect` (including inside `cfg_attr`) must name individual lints rather than `warnings` or lint groups covering protected safety lints, and exceptions to `unsafe_op_in_unsafe_fn`, `clippy::missing_safety_doc` and `clippy::undocumented_unsafe_blocks` require a function, statement or direct block tail expression and a nonempty `reason`.
- Keep the Go module self-contained and portable. Non-test files in `go/tessera/` import only the Go standard library or `go/tessera/internal/engine`, `internal/engine` never imports `go/tessera`, no file under `go/` imports `simd/archsimd`, and `go/tessera/` rejects `//go:linkname` and every `unsafe` symbol except `unsafe.Sizeof`.
- Keep tooling boundaries, headers and pins synchronized. TypeScript sources in `bench/`, `tools/` and `.github/scripts/` allow no circular runtime imports, non-test `bench/plot/` modules import only sibling plot files or browser-safe packages, dependency-free bootstrap scripts (`ci_changes.ts`, `check-dco.ts`, `verify_dependabot.ts`, `check_pr_title.ts`) import only `node:*` built-ins or sibling scripts, tracked sources keep leading `BSD-2-Clause` headers (plus Clausecker's notice in `block.rs` and `block.go`) and canonical `CLAUDE.md`/`README.md`/`LICENSE` symlinks, and [`policy.test.ts`](../../.github/scripts/policy.test.ts) verifies toolchain pins and path classification.

The checker works on parsed source before macro expansion and name resolution; Rust, Clippy, Go vet and TypeScript still check language-level privacy, types and lints.

### Rust tests

Each test cell tests only `tessera-order`, with the SIMD backend and the `rayon` entry points, also on Rust 1.89. There are no scalar or no-std configurations. The test cells and AddressSanitizer jobs disable debug information (`CARGO_PROFILE_*_DEBUG=0`) to save compilation, at the cost of less informative backtraces; Miri and release builds are unaffected. Rayon tests cover sharded root scatter, caller-pool bucket scheduling, the one-thread fallback, task panics and record preservation. Miri uses [bounded safety fixtures](../../CONTRIBUTING.md#validation), leaving exhaustive arithmetic to native tests. The two Miri jobs interpret the serial and Rayon ownership fixtures, the latter including sequential fixtures for parallel storage and bucket handoff; native tests cover threaded scheduling. The serial Miri job starts its longest rank-refinement fixture first so it overlaps the rest of the suite on the same runner. AddressSanitizer runs the library's serial and Rayon builds in unoptimized dev mode with `debug_assertions` enabled; benchmark executables stay with the comparison job, unsanitized.

A cell's commands live in one composite action, [`rust-test`](../../.github/actions/rust-test/action.yml), called by both the pull request cells and the extra `main` cells. They are two jobs over one action because a job's `if` is evaluated before its matrix expands.

The Rust lint job tests the library's native `trace` hooks. It also runs Clippy and rustdoc over all workspace features, including the benchmark's native-facing code. Clippy and rustdoc do not link binaries, so they set `TESSERA_BENCH_CHECK_ONLY=1` to skip native compilation and linker inputs, and the lint runner needs no native sources or tools. Cargo tracks the variable, so a check-only build cannot suppress a later executable build's native setup.

### Implementation harness

The comparison job owns benchmark formatting, Clippy, rustdoc and functional checks. It checks the benchmark crate with every feature (setting `TESSERA_BENCH_CHECK_ONLY` only for Clippy and rustdoc), runs its harness tests and doctests in the isolated workspace that builds the native competitors, and checks that native programs link no parallel runtime. It compiles the standalone native registry with GCC and Clang on Linux and, in a comparison-owned Windows job, with both MSVC preprocessors; native benchmarking itself supports Linux x86-64 only. The smoke check uses Rayon, exercises the shared Criterion/paired executable with tiny random/equal inputs for every available production implementation and record type (including normal memory evidence for `glidesort-sqrt`), validates the smoke plan and generates a partial report. The same job checks the Go worker in scalar and SIMD builds and runs the Go smoke cases without the clock, checking inputs against the shared digests. A library change does not rerun the benchmark crate's own tests: building the smoke benchmark against both revisions already rejects changed case identities.

The job pins Ubuntu 24.04 LTS and the image's Clang. It installs TBB headers only when absent, from a private source list naming the four Ubuntu suites on the Azure archive mirror, which [recovered from the Canonical outage](https://github.com/actions/runner-images/issues/15296) where the Kernel.org mirror timed out. Apt reads only that list and the image's keyrings, so it still verifies Ubuntu's signed metadata, and unrelated runner repositories cannot block it; retries and step and job timeouts bound the installation.

A cached Cargo target keeps workspace outputs, including native objects, keyed by the [native build inputs](../design/benchmark-tooling.md#ownership) and the runner image version; pinned native sources are cached separately and revalidated by the fetcher. Functional checks use development profiles with the benchmark alignment flags; comparisons and revision measurement use optimized builds.

### Docs and diagnostics

The docs workflow builds and lints the figure engine for WebAssembly, runs the model and replay tests and site type checks, then builds the site and checks its links.

The [benchmark diagnostics workflow](../../.github/workflows/bench-diagnostics.yml) runs only by manual dispatch: fixed-work counters or a five-layout sample on the four serial inputs of the diagnostics plan, with an optional baseline. It has read-only permissions, no Cloud submission and a 45-minute timeout, and keeps results and logs as 14-day artifacts.

## Optional faster local tests

For a local correctness iteration, disable test-profile debug information for one command:

```sh
CARGO_PROFILE_TEST_DEBUG=0 cargo test -p tessera-order --lib --tests --features rayon
```

Backtraces may be less informative. Still run the normal validation commands, and never apply this to benchmark or release builds.

## Adding a language

- Add a reusable workflow and a job in `ci.yml` that calls it, gated by `ci_changes.ts` so changes outside the language skip it.
- Cover each supported instruction set and build mode in a bounded matrix. Keep commands in the workflow when one job owns them, as in [`go-ci.yml`](../../.github/workflows/go-ci.yml). If additional cells run only after merge, use a second job gated by `if: github.event_name != 'pull_request'` and share the commands through an action, as in [`rust-ci.yml`](../../.github/workflows/rust-ci.yml).
- Keep the pull request matrix at four cells or fewer. If it cannot shrink, cap it with `strategy: max-parallel` so the workflow queues its own cells instead of holding every slot.
- Report the language's checks into `ci-ok`; it is the aggregate CI check. DCO and PR-title checks are separate merge requirements.

## Reproducing locally

Run the [commands in `AGENTS.md`](../../AGENTS.md#commands) before pushing; a pull request adds Miri, the MSRV, the benchmarks and one test cell per operating system, and `main` the remaining platform cells. CI's operations are CLI commands; workflows add only event attribution, runners, artifacts, credentials and publication:

| Task | Command |
|---|---|
| Reproduce change routing | `bun run --silent tools ci changes --base main --head HEAD` |
| Validate a PR title | `bun run --silent tools ci title 'fix(bench): validate source snapshots'` |
| Check every commit's DCO sign-off | `bun run --silent tools ci dco main HEAD` |
| Preview hosted benchmark jobs | `bun run --silent tools continuous matrix`, or `--prepared DIR` to size it from a prepared pair |
| Reproduce the comparison checks | `bun run --silent tools ci check --native` |
| Fetch and verify pinned native sources | `bun run --silent tools native fetch` |
| Validate a release tag | `bun run --silent tools release verify --tag rust/v0.1.0` |
| Print the notes held in a release tag | `bun run --silent tools release notes --tag rust/v0.2.0` |

Benchmark commands are in the [protocol](benchmarking.md#command-capabilities). `ci check` is a functional smoke check with one-millisecond samples, not an experiment: it materializes HEAD and working-tree copies, runs harness tests and doctests, validates the smoke plan, measures one `u64/random` group, checks native linkage under `--native` and generates a partial report. Routing, title and DCO also have dependency-free entry points in `.github/scripts/`; DCO runs the base commit's trusted code without installing PR code.
