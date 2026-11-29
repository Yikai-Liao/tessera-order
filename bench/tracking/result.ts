// SPDX-License-Identifier: BSD-2-Clause

import { z } from "zod";
import { parseExecution, timedExecution } from "../execution.ts";
import type { CurveChart } from "../plot/curves.ts";
import type { RowChart } from "../plot/rows.ts";

/** The Bencher hardware every tracking job runs on; the site reads this module, so it stays browser-safe. */
export const TRACKING_SPEC = { slug: "intel-v1", cpus: 4 } as const;

const positive = z.number().finite().positive();
/** The Criterion ID's final segment identifies the execution that can measure it. */
export const caseUsesExecution = (id: string, execution: string) =>
  timedExecution(id) === execution;

const metric = z
  .object({ value: positive, lower_value: positive, upper_value: positive })
  .refine((m) => m.lower_value <= m.value && m.value <= m.upper_value);
const reportSchema = z.object({
  uuid: z.uuid(),
  start_time: z.iso.datetime(),
  adapter: z.enum(["rust_criterion", "json"]),
  project: z.object({ slug: z.string() }),
  branch: z.object({
    name: z.string(),
    head: z.object({ version: z.object({ hash: z.string() }) }),
  }),
  testbed: z.object({
    name: z.literal("main"),
    spec: z.object({ uuid: z.uuid(), slug: z.literal(TRACKING_SPEC.slug) }),
  }),
  results: z.tuple([
    z
      .array(
        z.object({
          benchmark: z.object({ name: z.string() }),
          measures: z.tuple([
            z.object({
              measure: z.object({
                slug: z.literal("latency"),
                units: z.literal("nanoseconds (ns)"),
              }),
              metric,
            }),
          ]),
        }),
      )
      .min(1),
  ]),
});

const commitHash = z.string().regex(/^[a-f0-9]{40}$/);
const journalMonth = z.string().regex(/^\d{4}-(0[1-9]|1[0-2])$/);
const executionName = z.string().refine((text) => {
  try {
    return parseExecution(text) === text;
  } catch {
    return false;
  }
}, "expected serial or tN with N >= 1");

const goBuildSchema = z.object({
  GoVersion: z.string(),
  Settings: z.array(z.object({ Key: z.string(), Value: z.string() })),
  Deps: z.array(z.json()),
});
export type GoBuild<Dependency = z.infer<typeof goBuildSchema>["Deps"][number]> = Omit<
  z.infer<typeof goBuildSchema>,
  "Deps"
> & { Deps: Dependency[] };

/** Benchmark workers use one compiler configuration in local, paired and tracking runs. */
export function readGoBuild(value: unknown): GoBuild {
  const info = goBuildSchema.parse(value);
  if (
    !info.GoVersion ||
    !info.Settings.some(({ Key, Value }) => Key === "GOEXPERIMENT" && Value === "simd")
  )
    throw new Error("Expected a Go SIMD benchmark build");
  return info;
}

export const runSchema = z
  .object({
    id: z.uuid(),
    time: z.iso.datetime(),
    // Git committer time, normalized to UTC.
    commit_time: z.iso.datetime(),
    hash: commitHash,
    spec: z.uuid(),
    image: z.string().regex(/^registry\.bencher\.dev\/[a-z0-9._/-]+@sha256:[a-f0-9]{64}$/),
    workflow: z
      .url()
      .regex(/^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/actions\/runs\/\d+(?:\/attempts\/\d+)?$/),
    rustc: z.string().optional(),
    rustflags: z.string().optional(),
    go: goBuildSchema.optional(),
    // The run measures one column: its implementation is the data directory, and every value's
    // Criterion ID ends in this execution.
    execution: executionName,
    // C++ adapters only: the compilers and flags that built the measured code.
    native: z.object({ cc: z.string(), cxx: z.string(), build: z.json() }).optional(),
    values: z.record(
      z.string().min(1),
      z.tuple([positive, positive, positive]).refine(([v, lo, hi]) => lo <= v && v <= hi),
    ),
    // Peak extra heap bytes of one sort per case, beyond the input; runs before memory
    // tracking have none. When present it covers exactly the timed cases.
    memory: z.record(z.string().min(1), z.number().int().nonnegative()).optional(),
  })
  .refine(
    (run) =>
      run.go
        ? !run.memory && Object.keys(run.values).every((id) => id.startsWith("go/"))
        : run.rustc !== undefined &&
          run.rustflags !== undefined &&
          Object.keys(run.values).every((id) => id.startsWith("rust/")),
    "Tracking provenance must match the worker language",
  )
  .refine(
    (run) =>
      !run.memory ||
      (Object.keys(run.memory).length === Object.keys(run.values).length &&
        Object.keys(run.memory).every((id) => id in run.values)),
    "Memory must cover exactly the timed cases",
  )
  .refine(
    (run) => Object.keys(run.values).every((id) => caseUsesExecution(id, run.execution)),
    "Every value must measure the run's execution",
  );
export type TrackingRun = z.infer<typeof runSchema>;

/** A case's catalog presentation; the browser cannot read the catalog, so publication supplies it. */
export const caseSchema = z.object({
  id: z.string().min(1),
  label: z.string().min(1),
  group: z.string().min(1),
  input: z.string().min(1),
  sub: z.string(),
  tag: z.string(),
  type: z.string().min(1),
  length: z.string().min(1),
});
export type TrackingCase = z.infer<typeof caseSchema>;
/** Months with journals, cases in display order (grouped by section: operation, then
 * execution, serial first) and, for each case field a reader filters by, its values in
 * catalog order. `input` is the distribution and `group` the section title. */
export const indexSchema = z.object({
  months: z.array(journalMonth),
  cases: z.array(caseSchema),
  facets: z.object({
    type: z.array(z.string()),
    input: z.array(z.string()),
    length: z.array(z.string()),
    group: z.array(z.string()),
  }),
});
export type Facet = keyof z.infer<typeof indexSchema>["facets"];

/** Accept a complete absolute-time report for this source and inventory, or fail publication. */
export function summarizeReport(
  input: unknown,
  hash: string,
  project: string,
  ids: string[],
  branch: string,
  adapter: "json" | "rust_criterion" = "rust_criterion",
) {
  const report = reportSchema.parse(input);
  if (
    report.adapter !== adapter ||
    report.branch.name !== branch ||
    report.branch.head.version.hash !== hash ||
    report.project.slug !== project
  )
    throw new Error("Tracking report source/project mismatch");
  const expected = new Set(ids);
  if (!ids.length || expected.size !== ids.length)
    throw new Error("Invalid expected tracking inventory");
  const values: TrackingRun["values"] = {};
  for (const entry of report.results[0]) {
    const id = entry.benchmark.name;
    if (!expected.delete(id)) throw new Error("Unexpected or duplicate case: " + id);
    const m = entry.measures[0].metric;
    values[id] = [m.value, m.lower_value, m.upper_value];
  }
  if (expected.size) throw new Error("Incomplete tracking report");
  return { id: report.uuid, time: report.start_time, hash, spec: report.testbed.spec.uuid, values };
}

/** Merge one run's remote jobs; the first job supplies the run's identity and start time. */
export function combineReports(jobs: ReturnType<typeof summarizeReport>[]) {
  const [first, ...rest] = jobs;
  if (!first || rest.some((job) => job.hash !== first.hash || job.spec !== first.spec))
    throw new Error("Tracking jobs disagree on source or hardware");
  // Each job was checked against its own disjoint inventory, so the values cannot collide.
  return { ...first, values: Object.assign({}, ...jobs.map((job) => job.values)) };
}

/** JSONL is the only stored measurement representation, shared by writers and the browser. */
export function parseRuns(text: string): TrackingRun[] {
  if (text && !text.endsWith("\n")) throw new Error("Truncated performance journal");
  return text.trim()
    ? text
        .trimEnd()
        .split("\n")
        .map((line) => runSchema.parse(JSON.parse(line)))
    : [];
}

// Each implementation's Speed/Rank cells by row; the catalog owns its label and colour.
const figureSelectionSchema = z.record(
  z.string(),
  z.object({ rows: z.array(z.tuple([z.string(), z.string()])) }),
);
export type FigureSelection = z.infer<typeof figureSelectionSchema>;

const figureSchema = z.object({
  name: z.string().min(1),
  // Optional while comparisons published before section headings remain the latest.
  subject: z.string().min(1).optional(),
  summary: z.string().min(1).optional(),
  title: z.string().min(1),
  // Built and validated by the shared template at publication; the page only renders it.
  chart: z.custom<RowChart | CurveChart>((value) => typeof value === "object" && value !== null),
  /** The template that draws `chart`; absent means rows. */
  kind: z.literal("curves").optional(),
  /** Display labels and Speed/Rank cells in SVG row order, keyed by catalog ID. */
  selection: figureSelectionSchema.optional(),
  /** Markdown table of every plotted value, naming each sort, including values beyond the axis. */
  table: z.string(),
});
const comparisonHeadlineSchema = z.object({
  /** The operation's name without parameters, such as `Stable selection`. */
  operation: z.string().min(1),
  /** Tessera's speed relative to the standard library's stable call, in the ranking's case. */
  speed: positive,
  /** Tessera's rank among the ranking's stable implementations, and how many there are. */
  rank: z.number().int().positive(),
  of: z.number().int().positive(),
  memoryBytes: z.number().int().nonnegative().nullable(),
  /** The standard library stable call's extra memory. */
  referenceMemoryBytes: z.number().int().nonnegative().nullable(),
  /** The ranking's plural noun, such as `selections`. */
  noun: z.string().min(1),
});
export type ComparisonHeadline = z.infer<typeof comparisonHeadlineSchema>;
/**
 * Cross-implementation figures from each implementation's latest run, published as
 * `comparison.json`: one section per operation with figures, in catalog order.
 */
export const comparisonSchema = z.object({
  // Null before Tessera has a run.
  spec: z.uuid().nullable(),
  /** The home page's sort ranking, also the first figure of the sort section. */
  overview: figureSchema.nullable(),
  operations: z.array(
    z.object({
      /** The operation kind, such as `sort`. */
      id: z.string().min(1),
      /** The section title, such as "Stable sort". */
      label: z.string().min(1),
      /** The display label of the implementation every speed in the section divides by. */
      reference: z.string().min(1),
      headline: comparisonHeadlineSchema.optional(),
      /** The serial run behind each implementation's row. */
      runs: z.array(
        z.object({
          implementation: z.string().min(1),
          label: z.string().min(1),
          hash: z.string().regex(/^[a-f0-9]{40}$/),
          time: z.iso.datetime(),
          workflow: z.url(),
          memory: z.boolean(),
        }),
      ),
      figures: z.array(figureSchema).min(1),
    }),
  ),
});
export type ComparisonData = z.infer<typeof comparisonSchema>;
