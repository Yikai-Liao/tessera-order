// SPDX-License-Identifier: BSD-2-Clause

import { createHash } from "node:crypto";
import { cp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { arch, cpus, platform, release } from "node:os";
import { basename, dirname, join, relative } from "node:path";
import { parse, stringify } from "smol-toml";
import { type Execution, parseCriterionId } from "../catalog.ts";
import { buildGoWorker, goBuildInfo } from "../go.ts";
import { type Plan, parsePlan, planExecutions, planFeatures, selectCaseIds } from "../plan.ts";
import { command, diagnostic } from "../process.ts";
import { admitExecutable, fileHash, retainExecutable } from "../session.ts";
import {
  ALIGNMENT_RUSTFLAGS,
  benchmarkEnvironment,
  buildBenchmark,
  copyLibraryRevision,
  copySnapshot,
  nameLibraryPackage,
  resolveCommit,
  simdFeatures,
  sourceHash,
  type Workspace,
  withWorkspace,
  workingTreeDirty,
} from "../workspace.ts";
import {
  engineOrderingSymbols,
  type LayoutControl,
  type LayoutRun,
  parseLayoutSeeds,
  validateLayoutBuilds,
} from "./layout.ts";
import {
  assertGoBuilds,
  type LocalRun,
  type PreparedPair,
  type RevisionPair,
  readPrepared,
  revisionThreads,
  shardCases,
  summarizeLocal,
} from "./model.ts";
import { renderLocalReport } from "./report.ts";
import { measureSamples } from "./samples.ts";

interface LocalOptions {
  root: string;
  baseline: string;
  out: string;
  filter?: string;
  plan: Plan;
  cpu?: string;
  layoutSeeds?: number[];
  layoutControl?: LayoutControl;
  shard?: { index: number; count: number };
  prepareOnly?: boolean;
  language?: "rust" | "go";
}

/** Reject ambient worker controls that could change a requested experiment. */
export function assertWorkerEnvironment() {
  for (const name of [
    "LIST",
    "GROUPS",
    "PLAN",
    "IDS",
    "PARALLEL",
    "TIME_DIVISOR",
    "STUDY_SETTINGS",
    "FIXED_SORTS",
    "PAIRED",
    "EXPORT_INPUT",
    "EXPORT_RANKS",
    "INPUT_FILE",
    "INPUT_DIGEST",
    "RANKS_FILE",
    "RANKS_DIGEST",
  ])
    if (`TESSERA_BENCH_${name}` in process.env)
      throw new Error(`Unset TESSERA_BENCH_${name} before starting an experiment`);
}

/** Complete inactive optional metadata only for pre-parallel serial comparisons. */
export function serialBaselineManifest(baseline: string, current: string, parallel = false) {
  const manifest = parse(baseline);
  const features = manifest.features as Record<string, unknown>;
  if ("rayon" in features) return baseline;
  if (parallel) throw new Error("Parallel revision comparisons require a Rayon-capable baseline");
  const dependencies = manifest.dependencies as Record<string, unknown>;
  if ("rayon" in dependencies)
    throw new Error("Historical Rayon dependencies require explicit review");
  const reference = parse(current);
  const dependency = (reference.dependencies as Record<string, { optional?: boolean }>).rayon;
  if (!dependency?.optional) throw new Error("The serial baseline shim requires optional Rayon");
  features.rayon = (reference.features as Record<string, unknown>).rayon;
  dependencies.rayon = dependency;
  return stringify(manifest);
}

async function withBaselineLibrary<T>(
  root: string,
  workspace: Workspace,
  baseline: string,
  path: string,
  build: (saved: string) => Promise<T>,
  archivePath?: string,
) {
  const { tree, directory } = workspace;
  const library = join(tree, path);
  const saved = join(directory, "current-source");
  await copySnapshot(library, saved, tree);
  await rm(library, { recursive: true });
  await copyLibraryRevision(root, baseline, library, archivePath);
  const result = await build(saved);
  await rm(library, { recursive: true });
  await copySnapshot(saved, library, directory);
  return result;
}

/** Compile both revisions with one harness, lockfile, toolchain and build directory. */
export async function buildRevisions(
  root: string,
  workspace: Workspace,
  baseline: string,
  features: string[],
  layout?: { baselineSeed: number; currentSeed: number; out: string },
  control?: LayoutControl,
) {
  const { tree, directory, target } = workspace;
  const crate = join(tree, "rust/tessera-order");
  const source = {
    current: await sourceHash(crate),
    baseline: "",
    harness: await sourceHash(join(tree, "bench/rust")),
    catalog: await fileHash(join(tree, "bench/catalog.toml")),
  };
  const manifest = join(crate, "Cargo.toml");
  const map = join(directory, "layout.map");
  // Keep the map path out of -Wl's comma-separated argument list.
  const rustcArgs = (seed: number | undefined) =>
    seed === undefined
      ? undefined
      : [
          "-C",
          "linker=cc",
          "-C",
          "linker-features=-lld",
          "-C",
          "link-arg=-fuse-ld=lld",
          "-C",
          `link-arg=-Wl,--shuffle-sections=.text.*=${seed}`,
          "-C",
          "link-arg=-Xlinker",
          "-C",
          `link-arg=-Map=${map}`,
        ];
  const extraFlags =
    control === "cgu1" ? ["-Ccodegen-units=1"] : control === "aligned" ? ALIGNMENT_RUSTFLAGS : [];
  let env: NodeJS.ProcessEnv | undefined;
  const build = async (role: "baseline" | "current", seed: number | undefined) => {
    const selectedFeatures = [
      ...features,
      ...simdFeatures(await readFile(manifest, "utf8")).map(
        (feature) => `tessera-order/${feature}`,
      ),
    ];
    const args = rustcArgs(seed);
    if (extraFlags.length && !env) {
      // Cargo resolves target/build config flags before exposing them to the
      // build script. Read that result before selecting its higher-precedence
      // encoded environment source, which would otherwise discard config flags.
      const resolved = await benchmarkEnvironment(tree);
      env = {
        CARGO_ENCODED_RUSTFLAGS: [resolved.CARGO_ENCODED_RUSTFLAGS, ...extraFlags]
          .filter(Boolean)
          .join("\x1f"),
      };
    }
    let built = await buildBenchmark(tree, target, "smoke", selectedFeatures, {
      rustcArgs: args,
      env,
      noDefaultFeatures: true,
    });
    if (control === "engine-first") {
      if (!layout || !args) throw new Error("Engine ordering requires layout seeds");
      const views = await Promise.all(
        [[], ["--demangle"]].map((extra) =>
          command(
            "nm",
            ["--defined-only", "--no-sort", "--format=posix", ...extra, built.executable],
            { capture: true },
          ),
        ),
      );
      const symbols = engineOrderingSymbols(views[0], views[1]);
      if (!symbols.length) throw new Error("No out-of-line engine symbols to order");
      const order = join(directory, "engine.order");
      await writeFile(order, `${symbols.join("\n")}\n`);
      await cp(order, join(layout.out, `layout-${seed}-${role}.order`));
      built = await buildBenchmark(tree, target, "smoke", selectedFeatures, {
        env,
        noDefaultFeatures: true,
        rustcArgs: [
          ...args,
          "-C",
          "link-arg=-Xlinker",
          "-C",
          `link-arg=--symbol-ordering-file=${order}`,
        ],
      });
    }
    return built;
  };
  const binaries = {
    baseline: join(directory, `baseline-${layout?.baselineSeed ?? "default"}`, "worker"),
    current: join(directory, `current-${layout?.currentSeed ?? "default"}`, "worker"),
  };
  for (const binary of Object.values(binaries)) await mkdir(dirname(binary), { recursive: true });
  const first = await withBaselineLibrary(
    root,
    workspace,
    baseline,
    "rust/tessera-order",
    async (saved) => {
      await nameLibraryPackage(crate, tree);
      // Cargo validates inactive forwarding and locks optional dependency edges.
      // Only serial baselines may receive the inactive optional dependency shim.
      await writeFile(
        manifest,
        serialBaselineManifest(
          await readFile(manifest, "utf8"),
          await readFile(join(saved, "Cargo.toml"), "utf8"),
          features.includes("rayon"),
        ),
      );
      source.baseline = await sourceHash(crate);
      const built = await build("baseline", layout?.baselineSeed);
      if (layout) {
        if (built.provenance.target !== "x86_64-unknown-linux-gnu")
          throw new Error("Layout experiments require the x86_64-unknown-linux-gnu target");
        await cp(map, join(layout.out, `layout-${layout.baselineSeed}-baseline.map`));
      }
      await cp(built.executable, binaries.baseline);
      return built;
    },
  );
  // A tooling-only change has identical library inputs; rebuilding cannot add evidence.
  // Layout experiments still retain their per-role link artifacts.
  const second =
    source.current === source.baseline && !layout
      ? first
      : await build("current", layout?.currentSeed);
  if (layout) await cp(map, join(layout.out, `layout-${layout.currentSeed}-current.map`));
  await cp(second.executable, binaries.current);
  for (const field of [
    "rustc",
    "cargo_encoded_rustflags",
    "target",
    "profile",
    "opt_level",
    "debug",
  ] as const)
    if (first.provenance[field] !== second.provenance[field])
      throw new Error(`Build settings differ between revisions: ${field}`);
  return {
    source,
    binaries,
    builds: { baseline: first.provenance, current: second.provenance },
    hashes: {
      baseline: await fileHash(binaries.baseline),
      current: await fileHash(binaries.current),
    },
  };
}

/** Both language workers use one frozen coordinator and its canonical inputs. */
async function revisionHarnessHash(root: string, go: boolean) {
  const rust = await sourceHash(join(root, "bench/rust"));
  return go
    ? createHash("sha256")
        .update(rust)
        .update(await sourceHash(join(root, "bench/go")))
        .digest("hex")
    : rust;
}

async function buildGoRevisions(workspace: Workspace, root: string, baseline: string) {
  const { tree, directory } = workspace;
  const path = "go/tessera";
  const library = join(tree, path);
  const build = (role: string) =>
    buildGoWorker(tree, { ...workspace, directory: join(directory, role) });
  const old = await withBaselineLibrary(
    root,
    workspace,
    baseline,
    path,
    async () => ({
      hash: await sourceHash(library),
      binary: await build("baseline"),
    }),
    path,
  );
  const workers = { baseline: old.binary, current: await build("current") };
  const builds = {
    baseline: await goBuildInfo(workers.baseline),
    current: await goBuildInfo(workers.current),
  };
  assertGoBuilds(builds);
  const coordinator = await buildBenchmark(
    tree,
    workspace.target,
    "smoke",
    ["parallel-operations"],
    {
      profile: "dev",
      noDefaultFeatures: true,
      // Go measures only its own worker; omit Rust DWARF symbols from the coordinator artifact.
      env: { CARGO_PROFILE_DEV_DEBUG: "0" },
    },
  );
  const binaries = {
    baseline: join(directory, "baseline", "worker"),
    current: join(directory, "current", "worker"),
  };
  for (const binary of Object.values(binaries)) await cp(coordinator.executable, binary);
  return {
    binaries,
    builds: { baseline: coordinator.provenance, current: coordinator.provenance },
    workers,
    goBuilds: builds,
    source: {
      baseline: old.hash,
      current: await sourceHash(library),
      harness: await revisionHarnessHash(tree, true),
      catalog: await fileHash(join(tree, "bench/catalog.toml")),
    },
  };
}

/** Select the same timed IDs in both executables before starting measurements. */
export async function selectedCases(
  binaries: { baseline: string; current: string },
  planPath: string,
  pattern: string | undefined,
  cwd: string,
  executions: Execution[] = [],
  workers?: { baseline: string; current: string },
) {
  const list = async (role: "baseline" | "current") =>
    (
      await command(binaries[role], ["--bench"], {
        cwd,
        capture: true,
        env: {
          TESSERA_BENCH_LIST: "1",
          TESSERA_BENCH_PLAN: planPath,
          TESSERA_GO_WORKER: workers?.[role],
        },
      })
    )
      .split("\n")
      .filter(Boolean)
      .sort();
  const current = await list("current");
  for (const execution of executions)
    if (!current.some((id) => parseCriterionId(id).execution === execution))
      throw new Error(`Plan did not list any ${execution} cases`);
  const cases = selectCaseIds(current, pattern);
  if (
    !cases.length ||
    new Set(cases).size !== cases.length ||
    cases.join("\n") !== selectCaseIds(await list("baseline"), pattern).join("\n")
  )
    throw new Error("Selected case IDs must be nonempty and identical in both builds");
  return cases;
}

/** Select exactly `threads` allowed CPUs for multi-worker pools and retain their actual mask. */
export async function comparisonCpus(threads: number, requested?: string) {
  if (threads === 1) return requested;
  if (platform() !== "linux") throw new Error("Multi-thread comparisons require Linux");
  const allowed =
    (await readFile("/proc/self/status", "utf8")).match(/^Cpus_allowed_list:\s*(.+)$/m)?.[1] ?? "";
  const selected = new Set<number>();
  for (const range of (requested ?? allowed).split(",")) {
    const [first, last = first] = range.split("-").map(Number);
    for (let cpu = first; cpu <= last && selected.size < threads; cpu++) selected.add(cpu);
  }
  const permits = (cpu: number) =>
    allowed.split(",").some((range) => {
      const [first, last = first] = range.split("-").map(Number);
      return cpu >= first && cpu <= last;
    });
  if (selected.size !== threads || [...selected].some((cpu) => !permits(cpu)))
    throw new Error(`${threads}-thread comparisons require ${threads} available CPUs`);
  return [...selected].join(",");
}

/** Record the host that actually executes samples, separately from build provenance. */
function measurementHost(cpu?: string): LocalRun["host"] {
  return {
    platform: platform(),
    release: release(),
    arch: arch(),
    cpu: cpus()[0]?.model ?? "unknown",
    affinity: cpu ?? "inherited",
    aslr: platform() === "linux" ? "disabled" : "uncontrolled",
  };
}

/** Start a distinct measurement without changing the complete build inventory. */
function measurementRun(
  pair: RevisionPair,
  cpu?: string,
  shard?: { index: number; count: number },
): LocalRun {
  return {
    ...pair,
    host: measurementHost(cpu),
    samples: {},
    sampleCounts: {},
    cases: shard ? shardCases(pair.cases, shard.index, shard.count) : pair.cases,
    ...(shard ? { shard: { ...shard, allCases: pair.cases } } : {}),
  };
}

/** Execute a retained revision pair without snapshots or compilation.
 *
 * Preparation is immutable; each shard gets its own result directory and host
 * observations. Hashes, source compatibility and basenames are checked before
 * execution; both listings must match before timing. Sampling and reports use
 * the ordinary runner.
 */
export async function comparePrepared(options: {
  root: string;
  prepared: string;
  out: string;
  cpu?: string;
  shard?: { index: number; count: number };
}) {
  const { root, prepared, out } = options;
  const { kind: _kind, plan: frozenPlan, ...pair } = await readPrepared(prepared);
  const plan = parsePlan(frozenPlan);
  assertWorkerEnvironment();
  if (platform() === "linux") await command("setarch", ["-R", "true"]);
  const catalogHash = createHash("sha256")
    .update(await readFile(join(root, "bench/catalog.toml")))
    .digest("hex");
  if (
    pair.source.harness !== (await revisionHarnessHash(root, Boolean(pair.go))) ||
    pair.source.catalog !== catalogHash
  )
    throw new Error("Prepared pair requires its original harness and catalog");
  const cpu = await comparisonCpus(revisionThreads(plan, pair.go ? "go" : "rust"), options.cpu);
  const binaries = { baseline: "", current: "" };
  const workers = pair.go ? { baseline: "", current: "" } : undefined;
  await mkdir(out, { recursive: false });
  await writeFile(join(out, "plan.json"), `${JSON.stringify(plan, null, 2)}\n`);
  if (
    pair.go &&
    (["baseline", "current"] as const).some(
      (role) =>
        dirname(pair.go!.binaryPaths[role]) !== dirname(pair.binaryPaths[role]) ||
        pair.go!.binaryPaths[role] === pair.binaryPaths[role],
    )
  )
    throw new Error("Go sidecars must stay beside their coordinator");
  if (pair.go && basename(pair.go.binaryPaths.baseline) !== basename(pair.go.binaryPaths.current))
    throw new Error("Go sidecars must have identical basenames");
  for (const role of ["baseline", "current"] as const) {
    binaries[role] = await admitExecutable(
      prepared,
      out,
      pair.binaryPaths[role],
      pair.binaries[role],
    );
    if (pair.go && workers)
      workers[role] = await admitExecutable(
        prepared,
        out,
        pair.go.binaryPaths[role],
        pair.go.binaries[role],
      );
  }
  if (basename(binaries.baseline) !== basename(binaries.current))
    throw new Error("Prepared executables must have identical basenames");
  const allCases = await selectedCases(
    binaries,
    join(out, "plan.json"),
    undefined,
    root,
    planExecutions(plan),
    workers,
  );
  if (JSON.stringify(allCases) !== JSON.stringify(pair.cases))
    throw new Error("Prepared executable inventory differs from its recorded cases");
  const run = measurementRun(pair, cpu, options.shard);
  const save = () => writeFile(join(out, "local.json"), `${JSON.stringify(run, null, 2)}\n`);
  await save();
  await measureSamples(run, binaries, join(out, "plan.json"), cpu, save);
  summarizeLocal(run);
  return renderLocalReport(out, run);
}

/** Compare an immutable working-tree snapshot with a commit, retaining only results. */
export async function compareLocal(
  options: LocalOptions,
  withOutput = <T>(operation: () => Promise<T>) => operation(),
) {
  const { root, language = "rust" } = options;
  const go = language === "go";
  if (
    options.prepareOnly &&
    (options.shard || options.layoutSeeds || options.layoutControl || options.filter)
  )
    throw new Error("Preparation requires a complete non-layout revision pair");
  const baseline = await resolveCommit(root, options.baseline);
  const head = await resolveCommit(root, "HEAD");
  if (
    go &&
    !(await command("git", ["ls-tree", baseline, "--", "go/tessera/go.mod"], {
      cwd: root,
      capture: true,
    }))
  )
    return withOutput(async () => ({ kind: "no-baseline", baseline, head }));
  const dirty = await workingTreeDirty(root);
  if (go && dirty) throw new Error("Go preparation requires a clean committed checkout");
  return withOutput(() => compareRevisions(options, baseline, head, dirty));
}

async function compareRevisions(
  options: LocalOptions,
  baseline: string,
  head: string,
  dirty: boolean,
) {
  const { root, out, language = "rust" } = options;
  const go = language === "go";
  const threads = revisionThreads(options.plan, language);
  // Probe before compiling; do not silently publish an uncontrolled ASLR run.
  if (!go && platform() === "linux") await command("setarch", ["-R", "true"]);
  const cpu = go ? undefined : await comparisonCpus(threads, options.cpu);
  if (options.layoutControl && !options.layoutSeeds)
    throw new Error("Layout controls require --layout-seeds");
  assertWorkerEnvironment();
  let linker: LayoutRun["linker"] | undefined;
  if (options.layoutSeeds) {
    parseLayoutSeeds(options.layoutSeeds.join(","));
    if (platform() !== "linux" || arch() !== "x64")
      throw new Error("Layout experiments require Linux x86-64, cc and LLD");
    linker = {
      driver: await command("cc", ["--version"], { capture: true }),
      version: await command(
        await command("cc", ["-print-prog-name=ld.lld"], { capture: true }),
        ["--version"],
        { capture: true },
      ),
    };
  }
  await mkdir(out, { recursive: false });
  const planPath = join(out, "plan.json");
  await writeFile(planPath, `${JSON.stringify(options.plan, null, 2)}\n`);
  return withWorkspace(root, async (workspace) => {
    const layouts: LayoutRun["layouts"] = [];
    const executables: { baseline: string; current: string }[] = [];
    for (const seed of options.layoutSeeds ?? [undefined]) {
      diagnostic(`Building revision pair${seed === undefined ? "" : ` for layout seed ${seed}`}`);
      const built: {
        binaries: { baseline: string; current: string };
        source: RevisionPair["source"];
        builds?: RevisionPair["builds"];
        hashes?: RevisionPair["binaries"];
        workers?: { baseline: string; current: string };
        goBuilds?: NonNullable<RevisionPair["go"]>["builds"];
      } = go
        ? await buildGoRevisions(workspace, root, baseline)
        : await buildRevisions(
            root,
            workspace,
            baseline,
            planFeatures(options.plan),
            seed === undefined ? undefined : { baselineSeed: seed, currentSeed: seed, out },
            options.layoutControl,
          );
      const { binaries, source } = built;
      // Measure the retained copies, so downloads contain the exact executed files.
      const binaryPaths = { baseline: "", current: "" };
      const goInfo = built.goBuilds
        ? {
            builds: built.goBuilds,
            binaryPaths: { baseline: "", current: "" },
            binaries: { baseline: "", current: "" },
          }
        : undefined;
      for (const role of ["baseline", "current"] as const) {
        const retained = join(out, "binaries", relative(workspace.directory, binaries[role]));
        await retainExecutable(binaries[role], retained);
        binaries[role] = retained;
        binaryPaths[role] = relative(out, retained);
        if (built.workers && goInfo) {
          const worker = join(dirname(retained), basename(built.workers[role]));
          goInfo.binaries[role] = await retainExecutable(built.workers[role], worker);
          goInfo.binaryPaths[role] = relative(out, worker);
          built.workers[role] = worker;
        }
      }
      const allCases = await selectedCases(
        binaries,
        planPath,
        options.filter,
        workspace.tree,
        planExecutions(options.plan),
        built.workers,
      );

      const pair: RevisionPair = {
        schema: 1,
        protocol: "paired-samples-v2",
        baseline,
        head,
        dirty,
        source,
        binaries: built.hashes ?? {
          baseline: await fileHash(binaries.baseline),
          current: await fileHash(binaries.current),
        },
        binaryPaths,
        builds: built.builds,
        ...(goInfo ? { go: goInfo } : {}),
        rustc: built.builds?.current.rustc,
        flags: built.builds?.current.cargo_encoded_rustflags,
        configuration: "portable-simd",
        cases: allCases,
      };
      if (options.prepareOnly) {
        const prepared: PreparedPair = { ...pair, kind: "prepared-revisions", plan: options.plan };
        await writeFile(join(out, "prepared.json"), `${JSON.stringify(prepared, null, 2)}\n`);
        await rm(planPath);
        return { kind: "prepared-revisions", cases: allCases.length, baseline, head };
      }
      const run = measurementRun(pair, cpu, options.shard);
      if (layouts.length && run.cases.join("\n") !== layouts[0].run.cases.join("\n"))
        throw new Error("Layout runs must select identical cases");
      layouts.push({ seed: seed ?? 0, run });
      executables.push(binaries);
    }
    const result: LocalRun | LayoutRun = linker
      ? { schema: 2, linker, control: options.layoutControl, layouts }
      : layouts[0].run;
    if (result.schema === 2) validateLayoutBuilds(result);
    const save = () => writeFile(join(out, "local.json"), `${JSON.stringify(result, null, 2)}\n`);
    await save();
    for (const [index, { seed, run }] of layouts.entries()) {
      if (linker) diagnostic(`Layout seed ${seed}`);
      await measureSamples(run, executables[index], planPath, cpu, save);
      summarizeLocal(run);
    }
    return renderLocalReport(out, result);
  });
}
