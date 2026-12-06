// SPDX-License-Identifier: BSD-2-Clause

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFile } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

const LANES = ["rust", "go", "python", "comparison", "benchmark", "benchmark_go", "docs"] as const;
type Lane = (typeof LANES)[number];

const PLAN_THRESHOLDS = /^rust\/tessera-order\/src\/engine\/thresholds\.rs$/;

/**
 * One row per owner of a path: the lanes whose result that path can change. The
 * first matching row decides, so specific rows precede their directory. A path
 * that no row names selects every lane, and so does an unavailable base, because
 * an unclassified file is not known to be harmless.
 */
const ROUTES: [RegExp, Lane[]][] = [
  // Repository metadata and agent skills that no automatic lane reads. `fuzz/` is outside the
  // Cargo workspace.
  [
    /^(\.editorconfig$|\.github\/(ISSUE_TEMPLATE\/|pull_request_template\.md$|dependabot\.yml$)|fuzz\/|\.agents\/|skills-lock\.json$)/,
    [],
  ],
  [/^(python\/|\.github\/workflows\/python-ci\.yml$|\.github\/actions\/python-test\/)/, ["python"]],
  // Installed-package pyperf fixtures are not inputs of the Rust or Go measurement jobs.
  [/^bench\/python\//, []],
  [PLAN_THRESHOLDS, ["rust", "python", "benchmark", "benchmark_go", "docs"]],
  // The comparison worker imports this module through its local replace directive.
  [/^go\/tessera\//, ["go", "comparison", "benchmark_go"]],
  [/^\.github\/workflows\/pr-benchmarks\.yml$/, ["benchmark", "benchmark_go"]],
  [/^(go\/|\.github\/workflows\/go-ci\.yml$)/, ["go"]],
  [/^bench\/go\//, ["comparison", "benchmark_go"]],
  [/^conformance\/vectors\/benchmark-inputs\.json$/, ["comparison"]],
  [/^conformance\/vectors\//, ["rust", "go"]],
  // Prose, including the shared contract; a lane needs a row here once an executable consumer exists.
  [/^(docs\/|assets\/)|\.md$/, ["docs"]],
  // These workflows run independently of the automatic build/test pipeline.
  [
    /^(\.github\/workflows\/(dco|pr-title|release|rust-release|go-release|python-release|bench-diagnostics|main-benchmarks)\.yml$|\.github\/actions\/push-benchmark-data\/)/,
    [],
  ],
  // Tests and package metadata exercise Rust checks without changing PR measurements.
  [
    /^rust\/[^/]+\/(tests\/|LICENSE$)|^(LICENSE$|rustfmt\.toml$|\.github\/(workflows\/rust-ci\.yml$|actions\/rust-test\/|miri-nextest\.toml$))/,
    ["rust"],
  ],
  // The figures replay the library through this WebAssembly crate.
  [/^rust\/tessera-trace\//, ["docs"]],
  [/^rust\/tessera-order\/Cargo\.toml$/, ["rust", "python", "benchmark", "benchmark_go", "docs"]],
  [/^rust\/tessera-order\/src\//, ["rust", "python", "benchmark", "docs"]],
  [/^rust\//, ["rust", "benchmark"]],
  [/^Cargo\.lock$/, ["rust", "comparison", "benchmark", "benchmark_go"]],
  [
    /^\.cargo\/|^(Cargo\.toml|rust-toolchain(\.toml)?)$/,
    ["rust", "python", "comparison", "benchmark", "benchmark_go"],
  ],
  [/^\.github\/scripts\/install_native_tools\.sh$/, ["comparison"]],
  [/^bench\/plot\//, ["docs"]],
  [/^bench\/(go-build|tracking\/(result|history))\.ts$/, ["benchmark", "benchmark_go", "docs"]],
  // The site serializes these colours into its implementation picker at build time.
  [/^bench\/report\/implementation-tone\.ts$/, ["docs"]],
  [
    /^bench\/continuous\/paired\.ts$|^bench\/local\/(runner|model|samples)\.ts$|^tools\/continuous\.ts$/,
    ["benchmark", "benchmark_go"],
  ],
  // Tooling that renders or reads results and never builds or times a sorting implementation.
  [
    /\.test\.ts$|^bench\/(code-(change|source)\.ts$|continuous\/|report\/|local\/(report|counters|layout)\.ts$)|^\.github\/scripts\/|^tools\/(code|status|repository|experiments)\.ts$|^(biome|tsconfig)\.json$/,
    [],
  ],
  [/^bench\/tracking\//, ["benchmark", "benchmark_go"]],
  [/^bench\/session\.ts$|^bench\/rust\/src\/bin\/compare\.rs$/, ["comparison", "benchmark_go"]],
  [/^bench\/revisions\.ts$/, ["comparison"]],
  [/^bench\/rust\/(native\/|tests\/|src\/(allocation\.rs$|bin\/memory\.rs$))/, ["comparison"]],
  // The remaining Rust harness owns shared scheduling, inputs and protocols for
  // every language. New coordinator files inherit both measurement lanes;
  // native-only tools and memory/test workers keep their narrower rules above.
  [/^bench\/rust\//, ["comparison", "benchmark", "benchmark_go"]],
  [/^bench\/plans\/diagnostics\.toml$/, []],
  [/^bench\/plans\/continuous\.toml$/, ["comparison", "benchmark", "benchmark_go"]],
  [/^bench\/plans\//, ["comparison", "benchmark"]],
  [/^bench\/catalog\.(toml|ts)$/, ["comparison", "benchmark", "benchmark_go", "docs"]],
  [/^bench\/catalog\./, ["comparison", "benchmark", "docs"]],
  [/^(bench|tools)\//, ["comparison", "benchmark", "benchmark_go"]],
  [/^(package\.json|bun\.lock)$/, ["comparison", "benchmark", "benchmark_go", "docs"]],
  [/^\.github\/workflows\/docs\.yml$/, ["docs"]],
];

/**
 * Files that the router, the marker upload or Bun read while deciding reuse. A
 * PR that changes one in any commit reuses nothing, because one of its runs may
 * have recorded markers its own altered code invented.
 */
const TRUSTED = /^(\.github\/|\.env|package\.json$|bunfig\.toml$|tsconfig\.json$)/;

const lanesOf = (path: string) => ROUTES.find(([pattern]) => pattern.test(path))?.[1] ?? LANES;

/** Select automatic checks once; paths no row names select every lane. */
export function select(paths: string[]) {
  const selected = {
    rust: false,
    go: false,
    python: false,
    comparison: false,
    benchmark: false,
    benchmark_go: false,
    docs: false,
  };
  for (const path of paths) for (const lane of lanesOf(path)) selected[lane] = true;
  return selected;
}

const git = (...args: string[]) =>
  execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });

/** Resolve the branch diff, conservatively selecting all languages if unavailable. */
export function changedPaths(base: string | undefined, head: string): string[] | null {
  if (!base || /^0+$/.test(base)) return null;
  try {
    const start = git("merge-base", base, head).trim();
    return git("diff", "--no-renames", "--name-only", "-z", start, head)
      .split("\0")
      .filter(Boolean);
  } catch {
    return null;
  }
}

/**
 * Tooling that can change a lane's result or verdict without scheduling the
 * lane, such as report classification. A row says when a change alone needs a
 * lane; reuse needs every input of the result.
 */
const TOOLING = /^(bench|tools)\//;

/** List the tracked entries, with mode and blob ID, that a lane's result depends on. */
function inputs(revision: string, lane: Lane) {
  return git("ls-tree", "-r", "-z", revision)
    .split("\0")
    .filter((entry) => {
      const path = entry.slice(entry.indexOf("\t") + 1);
      return entry && (TOOLING.test(path) || lanesOf(path).includes(lane));
    })
    .join("\0");
}

/**
 * Name the marker of a lane's verified inputs. Checks run on the tested tree;
 * the measurement compares the PR head with its merge base instead.
 */
export function marker(lane: Lane, revisions: { tested: string; head: string; baseline: string }) {
  const text = lane.startsWith("benchmark")
    ? `${inputs(revisions.head, lane)}\0\0${inputs(revisions.baseline, lane)}`
    : inputs(revisions.tested, lane);
  return `ci-pass-${lane}-${createHash("sha256").update(text).digest("hex").slice(0, 40)}`;
}

const isAncestor = (commit: string, descendant: string) => {
  try {
    git("merge-base", "--is-ancestor", commit, descendant);
    return true;
  } catch {
    return false;
  }
};

/** Whether any commit after the merge base touched a file the reuse decision trusts. */
export function changesTrustedFiles(baseline: string, head: string) {
  return git("log", "-m", "--name-only", "-z", "--format=", `${baseline}..${head}`)
    .split("\0")
    .some((path) => TRUSTED.test(path.trim()));
}

interface Artifact {
  expired: boolean;
  workflow_run: { id: number; head_sha: string };
}

/** Find a marker uploaded by a run on this PR's own commits; any failure finds none. */
export async function findMarker(
  name: string,
  revisions: { head: string; baseline: string },
  github: { repository: string; token: string },
) {
  try {
    const response = await fetch(
      `https://api.github.com/repos/${github.repository}/actions/artifacts?name=${name}`,
      {
        headers: { authorization: `Bearer ${github.token}`, accept: "application/vnd.github+json" },
      },
    );
    if (!response.ok) return undefined;
    const { artifacts } = (await response.json()) as { artifacts: Artifact[] };
    return artifacts.find(
      ({ expired, workflow_run: { head_sha } }) =>
        !expired &&
        isAncestor(head_sha, revisions.head) &&
        !isAncestor(head_sha, revisions.baseline),
    )?.workflow_run;
  } catch {
    return undefined;
  }
}

/**
 * Skip selected lanes that an earlier run of this PR passed with identical
 * inputs. A marker is an artifact, so it names the run that uploaded it; only
 * runs on this PR's own commits count, and only while none of them changed a
 * trusted file. Measurement is reused only where its check was published, so
 * a later head can carry it; elsewhere it runs again.
 */
async function reuse(
  selected: ReturnType<typeof select>,
  revisions: { base: string; head: string; tested: string },
  github: { repository: string; server: string; token: string; published: boolean },
) {
  const baseline = git("merge-base", revisions.base, revisions.head).trim();
  const lanes = LANES.filter(
    (lane) => selected[lane] && (!lane.startsWith("benchmark") || github.published),
  );
  const markers = lanes.map((lane) => ({
    lane,
    name: marker(lane, { ...revisions, baseline }),
  }));
  const reused: Partial<Record<Lane, Artifact["workflow_run"]>> = {};
  if (!changesTrustedFiles(baseline, revisions.head))
    for (const { lane, name } of markers) {
      const run = await findMarker(name, { head: revisions.head, baseline }, github);
      if (run) reused[lane] = run;
    }
  const summary = Object.entries(reused)
    .map(
      ([lane, run]) =>
        `- ${lane}: reused [run ${run.id}](${github.server}/${github.repository}/actions/runs/${run.id}) for identical inputs\n`,
    )
    .join("");
  const carriedCheck = (lane: "benchmark" | "benchmark_go") => {
    const run = reused[lane];
    return run ? `${run.head_sha}:${run.id}` : "";
  };
  return {
    lanes: Object.fromEntries(LANES.map((lane) => [lane, selected[lane] && !reused[lane]])),
    record: JSON.stringify(markers.map(({ name }) => name)),
    // The check to carry is the one the marker's run published or carried.
    benchmark_go_reused: carriedCheck("benchmark_go"),
    benchmark_reused: carriedCheck("benchmark"),
    summary,
  };
}

/**
 * Write Actions outputs while keeping language routing identical for local callers.
 * With `reuse`, a PR run also skips lanes verified earlier and names the markers
 * that `ci-ok` records.
 */
export async function routeChanges(
  base: string | undefined,
  head = "HEAD",
  out?: string,
  reuseFrom?: {
    tested: string;
    repository: string;
    server: string;
    token: string;
    published: boolean;
  },
) {
  const paths = changedPaths(base, head);
  const selected = paths === null ? select(["unknown"]) : select(paths);
  const reused =
    reuseFrom && base && paths !== null
      ? await reuse(selected, { base, head, tested: reuseFrom.tested }, reuseFrom)
      : null;
  const result = {
    ...selected,
    ...reused?.lanes,
    record: reused?.record ?? "[]",
    benchmark_reused: reused?.benchmark_reused ?? "",
    benchmark_go_reused: reused?.benchmark_go_reused ?? "",
    tracking_go: selected.benchmark_go,
  };
  if (out)
    await appendFile(
      out,
      Object.entries(result)
        .map(([key, value]) => `${key}=${value}\n`)
        .join(""),
    );
  if (reused?.summary && process.env.GITHUB_STEP_SUMMARY)
    await appendFile(process.env.GITHUB_STEP_SUMMARY, reused.summary);
  return result;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const { values } = parseArgs({
    options: {
      base: { type: "string" },
      head: { type: "string", default: "HEAD" },
      out: { type: "string" },
      // The tested tree of a PR run, normally its merge commit; enables reuse.
      reuse: { type: "string" },
    },
  });
  const github = {
    repository: process.env.GITHUB_REPOSITORY ?? "",
    server: process.env.GITHUB_SERVER_URL ?? "https://github.com",
    token: process.env.GITHUB_TOKEN ?? "",
    // Whether this run's report publishes its benchmark check (`PUBLISH` in ci.yml).
    published: process.env.PUBLISH === "true",
  };
  const reuseFrom = values.reuse ? { tested: values.reuse, ...github } : undefined;
  console.log(JSON.stringify(await routeChanges(values.base, values.head, values.out, reuseFrom)));
}
