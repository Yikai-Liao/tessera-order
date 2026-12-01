// SPDX-License-Identifier: BSD-2-Clause

import { z } from "zod";
import {
  catalog,
  type Execution,
  operationComparison,
  operationSchema,
  parseCaseId,
  parseExecution,
} from "../catalog.ts";
import { goBuildSchema } from "../go-build.ts";

export { caseId } from "../catalog.ts";

import { median, type PairedVerdict, summarizePaired } from "../statistics.ts";

export const { summaryDistributions: distributions, types } = operationComparison("sort")!;
export const { lengths } = catalog.inputs;
/** The serial Tessera control of every implementation comparison. */
export const TESSERA = "tessera/serial";
/** The repeated serial Tessera control, measured in the same blocks. */
export const TESSERA_AA = "tessera-aa";

const nonempty = z.string().min(1),
  count = z.number().int().nonnegative(),
  positive = z.number().int().positive();
const executionSchema = z.custom<Execution>(
  (value) => typeof value === "string" && Boolean(parseExecution(value)),
);
const goBuildInfoSchema = goBuildSchema
  .extend({
    Settings: z.array(z.looseObject({ Key: z.string(), Value: z.string() })),
    Deps: z.array(z.looseObject({ Path: z.string(), Version: z.string() })),
  })
  .loose();
export const manifestSchema = z.looseObject({
  schema: z.literal(
    2,
    "unsupported measurement schema; regenerate with the tooling revision that wrote it",
  ),
  plan_name: z.enum(["smoke", "release", "custom"]),
  plan: z.any(),
  index_bytes: positive.optional(),
  build: z.literal("default"),
  blocks: positive,
  cases: z.array(
    z.looseObject({
      ty: nonempty,
      distribution: nonempty,
      len: positive,
      operation: operationSchema,
      columns: z.array(nonempty),
      memory_columns: z.array(nonempty).optional(),
      omitted: z.array(z.looseObject({ column: nonempty, reason: nonempty })),
      routes: z.record(z.string(), nonempty),
    }),
  ),
  columns: z.array(
    z.looseObject({
      id: nonempty,
      implementation: nonempty,
      execution: executionSchema,
      stable: z.boolean(),
      adapter: nonempty,
    }),
  ),
  commit: nonempty,
  dirty: z.boolean(),
  rustc: nonempty,
  source_sha256: nonempty,
  binary_sha256: nonempty,
  cargo_lock: nonempty,
  go_build: z.looseObject({ binary_sha256: nonempty, build_info: goBuildInfoSchema }).optional(),
  features: z.array(z.string()),
  target: nonempty,
  profile: nonempty,
  opt_level: nonempty,
  debug: nonempty,
  cc: nonempty.optional(),
  cxx: nonempty.optional(),
  dispatch: z.record(z.string(), z.string()).optional(),
});

export const sampleSchema = z.object({
  kind: z.literal("sample"),
  case_id: nonempty,
  column: nonempty,
  build: nonempty,
  group: nonempty,
  block: count,
  slot: count,
  batch: positive,
  elapsed_ns: positive,
  verified: z.boolean(),
});

export const observationSchema = z.object({
  kind: z.literal("observation"),
  group: nonempty,
  build: nonempty,
  phase: z.enum(["start", "end"]),
  unix_seconds: count,
  load: z.string().nullable(),
  frequency_khz: z.string().nullable(),
  temperatures_millidegrees: z.array(z.number()),
  memory_pressure: z.string().nullable(),
});

export const memorySchema = z.object({
  case_id: nonempty,
  column: nonempty,
  build: nonempty,
  peak_extra_bytes: count,
  output_bytes: count.optional(),
  verified: z.boolean(),
});

export type Case = z.infer<typeof manifestSchema>["cases"][number];
export type ManifestColumn = z.infer<typeof manifestSchema>["columns"][number];
export type Manifest = z.infer<typeof manifestSchema>;
export type Sample = z.infer<typeof sampleSchema>;
export type Observation = z.infer<typeof observationSchema>;
export type Memory = z.infer<typeof memorySchema>;

export interface Dataset {
  host: Record<string, unknown>;
  manifest: Manifest;
  samples: Sample[];
  observations: Observation[];
  memory: Memory[];
  partial: boolean;
}
export function measurementId(build: string, id: string, column: string) {
  return `${build}:${id}:${column}`;
}
export interface Summary {
  caseId: string;
  column: string;
  build: string;
  stable: boolean;
  ratios: number[];
  ratio: number;
  low: number;
  high: number;
  aaLow: number;
  aaHigh: number;
  ns: number;
  verdict: PairedVerdict;
}
export function summarize(dataset: Dataset): Map<string, Summary> {
  const groups = Map.groupBy(dataset.samples, (s) => measurementId(s.build, s.case_id, s.column));
  const result = new Map<string, Summary>();
  for (const unsorted of groups.values()) {
    const samples = [...unsorted].sort((a, b) => a.block - b.block);
    const { build, case_id: id, column } = samples[0];
    const len = parseCaseId(id).len;
    const time = (s: Sample) => s.elapsed_ns / s.batch;
    const times = (col: string) =>
      new Map(groups.get(measurementId(build, id, col))!.map((s) => [s.block, time(s)]));
    const first = times(TESSERA),
      second = times(TESSERA_AA);
    const paired = summarizePaired(
      samples.map((sample) => ({
        first: first.get(sample.block)!,
        second: second.get(sample.block)!,
        value: time(sample),
      })),
      dataset.manifest.blocks,
    );
    if (column === TESSERA_AA) {
      paired.ratios = samples.map((sample) => time(sample) / first.get(sample.block)!);
      paired.ratio = median(paired.ratios);
      paired.low = Math.min(...paired.ratios);
      paired.high = Math.max(...paired.ratios);
    }
    if (column === TESSERA || column === TESSERA_AA) paired.verdict = "within noise";
    const measuredColumn = column === TESSERA_AA ? TESSERA : column;
    result.set(measurementId(build, id, column), {
      caseId: id,
      build,
      column,
      stable: dataset.manifest.columns.find((c) => c.id === measuredColumn)!.stable,
      ...paired,
      ns: median(samples.map((s) => time(s) / len)),
    });
  }
  return result;
}
