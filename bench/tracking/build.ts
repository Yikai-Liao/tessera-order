// SPDX-License-Identifier: BSD-2-Clause

import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import {
  type Column,
  columnId,
  continuous,
  criterionId,
  isComposition,
  parseCaseId,
  SORT,
} from "../catalog.ts";
import { buildGoWorker, goBuildInfo } from "../go.ts";
import type { GoBuild } from "../go-build.ts";
import { loadPlan, type Plan, plansByOperation } from "../plan.ts";
import { command, repositoryRoot, runTask } from "../process.ts";
import { withComparisonWorkspace } from "../release.ts";
import {
  assertNoParallelRuntime,
  benchmarkEnvironment,
  buildBenchmark,
  listWorkerCases,
  resolveCommit,
  workingTreeDirty,
} from "../workspace.ts";
import { reportFailure } from "./failure.ts";
import { columnSlug, trackingColumn, trackingImplementation } from "./implementations.ts";
import { remoteJobs } from "./jobs.ts";
import { runSchema, type TrackingRun } from "./result.ts";

/** Local image name shared by the build and measurement stages; the registry tag is the measurer's. */
export const localImage = (column: Column) => `tessera-tracking:${columnSlug(column)}`;
export const LINUX_GNU_TARGET = "x86_64-unknown-linux-gnu";

export const actionsWorkflowUrl = () =>
  `${process.env.GITHUB_SERVER_URL}/${process.env.GITHUB_REPOSITORY}/actions/runs/${process.env.GITHUB_RUN_ID}/attempts/${process.env.GITHUB_RUN_ATTEMPT}`;

export async function requireMainCheckout(root: string, label: string) {
  if (await workingTreeDirty(root)) throw new Error(`${label} requires a clean committed checkout`);
  const hash = await resolveCommit(root, "HEAD");
  if (process.env.GITHUB_SHA !== hash || process.env.GITHUB_REF !== "refs/heads/main")
    throw new Error("Expected the exact main Actions source");
  return hash;
}

export const clangTargetEnvironment = (tree: string) =>
  benchmarkEnvironment(tree, {
    targetTriple: LINUX_GNU_TARGET,
    env: { CC: "clang", CXX: "clang++" },
  });

/** What the build stage hands to measurement, next to the saved image. */
export type TrackingBuild = {
  /** The measured column ID. */
  column: string;
  hash: string;
  commit_time: string;
  rustc?: string;
  rustflags?: string;
  go?: GoBuild;
  native?: TrackingRun["native"];
  /** Peak extra allocation bytes per timed case ID. */
  memory?: Record<string, number>;
  /** Case IDs of each remote job, in run order; `job-N.ids` in the image holds job N. */
  jobs: string[][];
};

export interface MemoryRow {
  case_id: string;
  column: string;
  build: string;
  peak_extra_bytes: number;
  verified: boolean;
}

/** Decode verified default-build rows from a complete newline-terminated memory journal. */
export function parseMemoryJournal(journal: string): MemoryRow[] {
  if (journal && !journal.endsWith("\n")) throw new Error("Truncated memory journal");
  return journal
    .split("\n")
    .filter(Boolean)
    .flatMap((line) => {
      const row = JSON.parse(line) as MemoryRow;
      if (row.build !== "default") return [];
      if (!row.verified || !Number.isSafeInteger(row.peak_extra_bytes) || row.peak_extra_bytes < 0)
        throw new Error(`Invalid memory row: ${row.case_id} ${row.column}`);
      return [row];
    });
}

/**
 * The continuous plan's inputs for one column: a serial column takes the serial rules, including
 * every operation's, and a parallel column the parallel rules at its own pool size. An
 * implementation lists only the cases its adapter supports. A composition column also sorts the
 * parallel sort inputs serially, once for every pool size, as the parallel sort figure's baseline;
 * `tessera/serial` does the same for parallel argsort inputs so the parallel argsort figure has a
 * matching serial Tessera argsort baseline.
 */
export function columnPlan(plan: Plan, column: Column): Plan {
  const parallel = column.execution !== "serial";
  const composition = isComposition(column.implementation);
  const include = plan.include
    .filter((rule) => {
      const kind = (rule.operation ?? SORT).kind;
      const serialSortForParallel = composition && kind === SORT.kind;
      const serialArgsortForParallel =
        column.implementation === "tessera" && !parallel && kind === "argsort";
      return (
        serialArgsortForParallel ||
        (rule.executions ?? ["serial"]).some(
          (e) => (e !== "serial") === (parallel || serialSortForParallel),
        )
      );
    })
    .map((rule) => ({ ...rule, executions: [column.execution] }));
  if (!include.length) throw new Error(`The continuous plan has no rules for ${columnId(column)}`);
  return { ...plan, implementations: [column.implementation], include };
}

/**
 * Key the memory worker's rows by timed Criterion ID and require one row per timed case.
 *
 * The worker measures every column of the plan; rows for a column the run does not time,
 * such as Tessera's beside `glidesort-sqrt`, are dropped.
 */
export function trackingMemory(journal: string | string[], column: Column, ids: string[]) {
  const rows = (Array.isArray(journal) ? journal : [journal]).flatMap(parseMemoryJournal);
  const timed = new Set(ids);
  const peaks: Record<string, number> = {};
  for (const row of rows) {
    if (row.column !== columnId(column)) continue;
    const id = criterionId(parseCaseId(row.case_id), column.execution);
    if (!timed.has(id)) continue;
    if (id in peaks) throw new Error(`Duplicate memory row: ${id}`);
    peaks[id] = row.peak_extra_bytes;
  }
  const missing = ids.filter((id) => !(id in peaks));
  if (missing.length) throw new Error(`Missing memory rows: ${missing.join(", ")}`);
  return peaks;
}

// CI-only, without credentials: freeze one implementation into one tested image.
// Builds of different implementations run in parallel; measurement (`run.ts`) is serialized.
if (import.meta.main) {
  const root = await repositoryRoot();
  const column = trackingColumn(process.env.TRACKING_COLUMN ?? "tessera/serial");
  const implementation = trackingImplementation(column.implementation);
  const out = join(root, "bench/results/tracking-build");
  await reportFailure(`Build (${columnId(column)})`, `${out}.log`, () =>
    runTask(out, false, async () => {
      const source = await requireMainCheckout(root, "Tracking");
      const commitTime = new Date(
        await command("git", ["show", "-s", "--format=%cI", source], { cwd: root, capture: true }),
      ).toISOString();
      await mkdir(out);
      const native = implementation.adapter === "native";
      return withComparisonWorkspace(root, native, async ({ tree, target }) => {
        const workspace = { tree, target, directory: join(out, "build") };
        const context = join(out, "image");
        await mkdir(context);
        const plan = columnPlan(await loadPlan("continuous"), column);
        const planPath = join(context, "plan.json");
        await writeFile(planPath, JSON.stringify(plan));
        const go = implementation.adapter === "go";
        const worker = go ? await buildGoWorker(root, workspace) : undefined;
        if (worker) await copyFile(worker, join(context, "go-worker"));
        const env = await clangTargetEnvironment(tree);
        const features = [...continuous.features, ...(native ? ["compare-native"] : [])];
        const built = await buildBenchmark(tree, target, "smoke", features, {
          targetTriple: LINUX_GNU_TARGET,
          env,
        });
        const headers = await command("readelf", ["-l", "-d", built.executable], {
          capture: true,
        });
        if (!native && /INTERP|\(NEEDED\)/.test(headers))
          throw new Error("Benchmark is not statically linked");
        if (native) await assertNoParallelRuntime(built.executable);
        await copyFile(built.executable, join(context, "benchmark"));
        await command("strip", ["--strip-debug", join(context, "benchmark")]);
        // Peak extra allocation per case, measured by the same instrumented worker as local
        // comparisons. Counts do not depend on the host, so Actions measures them once per build.
        // The image carries the rows: `glidesort-sqrt` sizes its buffer from Tessera's peak.
        const journals: string[] = [];
        if (!go) {
          const memory = await buildBenchmark(tree, target, "memory", features, {
            profile: "bench",
            targetTriple: LINUX_GNU_TARGET,
            env,
          });
          const memoryImplementations =
            implementation.id === "glidesort-sqrt"
              ? ["tessera", implementation.id]
              : [implementation.id];
          // The worker measures one operation per session. The sort session's directory is the
          // image's scratch evidence; every session's rows give the peaks.
          for (const [index, part] of plansByOperation(plan).entries()) {
            const sort = (part.include[0].operation ?? SORT).kind === SORT.kind;
            const directory = sort ? join(context, "scratch") : join(out, `memory-${index}`);
            const partPlan = join(out, `memory-plan-${index}.json`);
            await writeFile(
              partPlan,
              JSON.stringify({ ...part, implementations: memoryImplementations }),
            );
            await command(memory.executable, ["--plan", partPlan, "--out", directory]);
            journals.push(await readFile(join(directory, "memory.jsonl"), "utf8"));
          }
        }
        const ids = await listWorkerCases(built.executable, planPath, { goWorker: worker });
        const provenance: Pick<TrackingBuild, "rustc" | "rustflags" | "native" | "memory" | "go"> =
          go
            ? { go: await goBuildInfo(worker!) }
            : {
                rustc: built.provenance.rustc,
                rustflags: built.provenance.cargo_encoded_rustflags,
                ...(native
                  ? {
                      native: runSchema.shape.native.parse({
                        cc: built.provenance.cc,
                        cxx: built.provenance.cxx,
                        build: built.provenance.native_build,
                      }),
                    }
                  : {}),
                memory: trackingMemory(journals, column, ids),
              };
        if (!ids.length) throw new Error("Tracking plan selects no supported cases");
        const jobs = remoteJobs(ids);
        for (const [name, cases] of [
          ["cases", ids] as const,
          ...jobs.map((job, index) => [`job-${index + 1}`, job] as const),
        ]) {
          await writeFile(join(context, `${name}.ids`), `${cases.join("\n")}\n`);
        }
        for (const name of ["Dockerfile", "run.sh"])
          await copyFile(join(root, "bench/tracking", name), join(context, name));
        const image = localImage(column);
        await command("docker", [
          "build",
          "--target",
          native ? "native-runtime" : "static-runtime",
          "-t",
          image,
          context,
        ]);
        // Exercise every selected case and the real entrypoint without collecting timing evidence.
        await command("docker", ["run", "--rm", "--network=none", image, "/app/run.sh", "--test"]);
        await command("docker", ["save", "-o", join(out, "image.tar"), image]);
        const build: TrackingBuild = {
          column: columnId(column),
          hash: source,
          commit_time: commitTime,
          ...provenance,
          jobs,
        };
        await writeFile(join(out, "build.json"), JSON.stringify(build));
        return {
          column: columnId(column),
          hash: source,
          cases: ids.length,
          jobs: jobs.length,
        };
      });
    }),
  );
}
