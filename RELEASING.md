# Versions and releases

Each language package is versioned and released independently so fixes need not wait for other implementations. The versions below are examples.

| Object | Identifier | Identifies |
|---|---|---|
| Rust crate | SemVer, tag `rust/v0.3.1` | Rust API, implementation and fixes |
| C++ library (future) | SemVer, tag `cpp/v0.1.2` | C++ API, implementation and fixes |
| Go module | SemVer, tag `go/tessera/v0.1.0` | Go API, implementation and fixes of module `github.com/Yikai-Liao/tessera-order/go/tessera` |
| Python package | PEP 440, tag `python/v0.2.0` or `python/v0.2.0.post1` | Python API, adapters and the embedded Rust crate (`0.2.0` core version) |
| Repository | Full Git commit | All implementations, tests, docs and benchmarks together |

- Stable and unstable interfaces within one language share its package version.
- Bump only the packages whose shipped contents change. Changes to documentation or benchmarks alone do not release a library.
- There is no shared algorithm version. Rust and C++ may run the same algorithm at different versions, or differ in optimizations for a while.
- An issue that affects several languages tracks each language's affected, fixed and validated status separately. Do not call it fixed in a language that has not been validated.
- Go tags name the module directory, as the Go toolchain requires for a module in a subdirectory. The release workflow accepts major versions 0 and 1 only: a v2 module path needs a `/v2` suffix in `go.mod` and its import path, which is a separate decision.
- Python releases synchronize with the embedded Rust crate version: `python/pyproject.toml`'s `project.version` is either the Rust `X.Y.Z` or a binding-only post-release `X.Y.Z.postN` (`N >= 1`), `python/Cargo.toml` keeps `version = "X.Y.Z"` and `publish = false`, and `rust/tessera-order/` must match the published `rust/vX.Y.Z` tag on crates.io before tagging `python/v...`.

## Compatibility

| Change | From 1.0 | During 0.x |
|---|---|---|
| Bug fix, or internal change that keeps every public contract | Patch | Patch |
| New public API or capability | Minor | Minor |
| Removed API or incompatible behavior | Major | Minor, with migration notes |

Cargo treats `0.3` to `0.4` as incompatible. The size of a performance change never decides the increment.

Public contracts are stability; float, NaN and signed-zero order; supported key and record types; record preservation after a panic or exception; and documented auxiliary-space bounds. Replacing the kernel behind an unstable interface is compatible only if that interface already left equal-key order unspecified and every other guarantee holds. The release notes name the kernel change.

## Release checklist

1. Confirm the language's [CI](docs/development/ci.md) checks are green at the release commit. Performance is accepted per pull request ([performance changes](CONTRIBUTING.md#performance-changes)), so a release needs no release-time benchmark run, comparison against the previous tag or first-release baseline. Optional `main` [performance tracking](docs/development/continuous-benchmarks.md#main-long-term-tracking) records the trend but does not gate a release.
2. Write the release notes, and update the README capability table. Collect the pull requests merged since the package's previous tag that affect the package. Check shared semantics and root configuration as well as the package directory. List what users can observe, grouped as breaking changes with their migration, additions, fixes and measured performance changes, each citing evidence that measured the claimed cases (usually the pull request's hosted verdict; a claim outside its cases cites the focused comparison that measured it, or is left out); leave out `ci`, `build`, `docs`, `refactor`, `test` and `chore` changes unless users see them. Link each entry to its pull request. The repository keeps no shared changelog file, avoiding conflicts between parallel PRs.
3. Before the first publication, tell Robert Clausecker that the project builds on his block partition.
4. Create the annotated tag locally with the notes as its message (`git tag -a rust/v0.3.1 --cleanup=whitespace -F notes.md`); git's default cleanup strips Markdown headings as comments. Run `bun run --silent tools release notes --tag rust/v0.3.1` locally. For Go, use a tag such as `go/tessera/v0.3.1` and also run `bun run --silent tools release verify --tag go/tessera/v0.3.1 --commit HEAD`. For Python, run `bun run --silent tools release verify --tag python/v0.2.0 --check-published`. Before pushing a Go tag, confirm that Go CI and the Rust golden-vector test passed at that exact commit. Stop if any check or local validation fails.
5. Push the validated tag. **For Go, this is publication:** the module proxy can fetch the public tag immediately. Preflight is an operator requirement; the workflow that starts afterward cannot prevent or withdraw module publication. Rust and Python workflows validate before publishing their packages. Every language's workflow checks the annotated tag, commit and notes before creating a GitHub release; a lightweight tag, empty notes or notes with no line starting with `#` fail that check. Rust releases become the repository's latest release; Go and Python releases do not. Never move a published tag or replace a published version; fix a bad release with the next version.

Native benchmark manifests record the implementation, package version, full commit, actual kernel, toolchain and build flags, and cross-language results state whether they compare one commit or each language's latest release. Uncommitted code also needs source hashes or a patch. The installed-package [Python experiment](docs/development/benchmarking.md#python-public-calls) uses pyperf metadata and retained distributions; it does not verify source revisions or replace the native performance verdict.

## Workflows

`release.yml` routes each tag to its language's release workflow, checks release metadata and reads notes from the tag; each tag has its own concurrency group. Run the language CI on the release commit before tagging. Rust and Go publish from their reusable workflows. Python verifies the tag, builds every wheel and the sdist, and tests each wheel plus an isolated sdist install in `python-release.yml`. The `python-publish` job in `release.yml` downloads those artifacts and notes, publishes to PyPI and creates the non-latest GitHub release. Retries compare existing files byte for byte and skip matching uploads; a differing or unexpected existing artifact stops publication and requires the original tested artifacts or a new version. Interrupted GitHub uploads can be replaced before the draft is published. The PyPI publish job lives directly in `release.yml` so its OIDC `job_workflow_ref` matches the configured trusted publisher. [CI](docs/development/ci.md) owns check routing.

| Language | Active when | Release |
|---|---|---|
| Rust | Now. Publishes through crates.io [trusted publishing](https://crates.io/docs/trusted-publishing): the crate's settings name repository `Yikai-Liao/tessera-order` and workflow `release.yml`, so no registry token is stored | crates.io and a GitHub release with the `.crate` file and the tag's notes |
| Go | Now. The module proxy fetches the tag from GitHub; no registry or token is involved, and the workflow cannot withdraw a pushed tag | The workflow runs Go CI and the Rust golden-vector test, then creates a GitHub release with the tag's notes, runs a consumer pinned to that version through `proxy.golang.org` and the checksum database (retrying while the proxy indexes). A rerun accepts an existing release with identical notes |
| Python | Now. Publishes through PyPI [trusted publishing](https://docs.pypi.org/trusted-publishers/) (`pypi` environment, `python-publish` job in `release.yml`), after `tools release verify --check-published` confirms `python/vX.Y.Z` (or `.postN`) matches the embedded Rust crate version, `rust/tessera-order/` matches the `rust/vX.Y.Z` tag, and `tessera-order` `X.Y.Z` is published on crates.io | PyPI (`cp39`, `cp310`, `cp311-abi3` wheels across Linux x86-64/AArch64, macOS arm64/x86-64, Windows x64, plus sdist) and a non-latest GitHub release with the artifacts and tag notes |

C++ validation and publication workflows are added when its implementation starts rather than maintained as inactive CI.
