// SPDX-License-Identifier: BSD-2-Clause

import { readdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import {
  caseGroup,
  catalog,
  columnId,
  parseColumnId,
  referenceColumn,
  validateOperation,
} from "../catalog.ts";
import { readGoBuild } from "../go-build.ts";
import { parsePlan, planOperations } from "../plan.ts";
import { pairedBudget } from "../statistics.ts";
import {
  type Case,
  caseId,
  type Dataset,
  type Manifest,
  type Memory,
  manifestSchema,
  measurementId,
  memorySchema,
  type Observation,
  observationSchema,
  type Sample,
  sampleSchema,
  TESSERA,
  TESSERA_AA,
} from "./model.ts";

async function readJson(path: string): Promise<unknown> {
  return JSON.parse(await readFile(path, "utf8"));
}
async function readJsonLines(path: string): Promise<unknown[]> {
  const text = await readFile(path, "utf8");
  if (text && !text.endsWith("\n")) throw new Error(`${path}: incomplete final line`);
  return text.trim()
    ? text
        .trimEnd()
        .split("\n")
        .map((line, i) => {
          try {
            return JSON.parse(line);
          } catch {
            throw new Error(`${path}:${i + 1}: invalid JSON`);
          }
        })
    : [];
}
function assertObject(value: unknown): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("expected a JSON object");
}
const OPPONENT_MEMORY_INPUT_BYTES = 128 * 1024 * 1024;

function caseMemoryColumns(c: Case, columns: ReadonlyMap<string, string>): string[] {
  if (c.memory_columns !== undefined) return c.memory_columns;
  const bytes = catalog.types.find((entry) => entry.id === c.ty)?.bytes;
  if (bytes === undefined) throw new Error(`unknown record type ${c.ty}`);
  const full = c.operation.kind !== "sort" || c.len * bytes <= OPPONENT_MEMORY_INPUT_BYTES;
  return c.columns.filter(
    (id) => columns.get(id) !== "go" && (full || parseColumnId(id).implementation === "tessera"),
  );
}
function parseManifest(raw: unknown): Manifest {
  const value = manifestSchema.parse(raw);
  pairedBudget(value.blocks);
  if (value.native_build !== undefined && (!value.cc || !value.cxx))
    throw new Error("missing native compiler provenance");
  const plan = parsePlan(value.plan);
  const operations = planOperations(plan);
  if (operations.length !== 1) throw new Error("a measurement session has exactly one operation");
  const [operation] = operations;
  if (operation.kind !== "sort" && value.index_bytes === undefined)
    throw new Error("missing index_bytes");
  const reference = columnId(referenceColumn(operation, "serial")!);
  const columns = new Map<string, string>();
  for (const column of value.columns) {
    const parsed = parseColumnId(column.id);
    if (
      column.implementation !== parsed.implementation ||
      column.execution !== parsed.execution ||
      columns.has(column.id)
    )
      throw new Error("invalid column plan");
    const go =
      catalog.implementations.find((entry) => entry.id === parsed.implementation)?.adapter === "go";
    if ((column.adapter === "go") !== go || (go && value.go_build === undefined))
      throw new Error("missing or incompatible Go column provenance");
    columns.set(column.id, column.adapter);
  }
  if (value.go_build !== undefined) readGoBuild(value.go_build.build_info);
  const explicitMemory = value.cases[0]?.memory_columns !== undefined;
  if (value.cases.some((c) => (c.memory_columns !== undefined) !== explicitMemory))
    throw new Error("inconsistent case memory inventory");
  const ids = new Set<string>();
  for (const c of value.cases) {
    validateOperation(c.operation, c.len);
    if (c.operation.kind !== operation.kind)
      throw new Error("case operation differs from its plan");
    const memoryColumns = caseMemoryColumns(c, columns);
    if (
      !c.columns.includes(TESSERA) ||
      !c.columns.includes(reference) ||
      new Set(c.columns).size !== c.columns.length ||
      c.columns.some((id) => !columns.has(id)) ||
      !memoryColumns.includes(TESSERA) ||
      new Set(memoryColumns).size !== memoryColumns.length ||
      memoryColumns.some((id) => !c.columns.includes(id) || columns.get(id) === "go")
    )
      throw new Error("invalid case columns");
    // Each planned execution of a case pairs every available planned implementation; presets
    // drop implementations this build lacks.
    const planned = [...c.columns, ...c.omitted.map((entry) => entry.column)];
    const names = [...new Set(planned.map((id) => parseColumnId(id).implementation))];
    const executions = [...new Set(planned.map((id) => parseColumnId(id).execution))];
    const expected = executions.flatMap((execution) =>
      names.map((implementation) => columnId({ implementation, execution })),
    );
    if (
      names.some((name) => !plan.implementations.includes(name)) ||
      !isDeepStrictEqual(planned.toSorted(), expected.toSorted())
    )
      throw new Error("incomplete unsupported-column evidence");
    if (!isDeepStrictEqual(Object.keys(c.routes).sort(), [...c.columns].sort()))
      throw new Error("missing implementation route");
    const id = caseId(c);
    if (ids.has(id)) throw new Error(`duplicate case ${id}`);
    ids.add(id);
  }
  return value;
}
export function validateRun(dataset: Dataset): void {
  const m = parseManifest(dataset.manifest);
  const build = "default";
  const samples = new Map<string, Sample[]>(),
    identities = new Set<string>(),
    slots = new Set<string>();
  for (const raw of dataset.samples) {
    const s = sampleSchema.parse(raw);
    const c = m.cases.find((c) => caseId(c) === s.case_id);
    if (
      s.build !== build ||
      !c ||
      s.block >= m.blocks ||
      s.slot >= c.columns.length + 1 ||
      !s.verified ||
      ![...c.columns, TESSERA_AA].includes(s.column) ||
      s.group !== caseGroup(c)
    )
      throw new Error(`invalid or unverified sample ${s.case_id}/${s.column}`);
    const id = `${measurementId(s.build, s.case_id, s.column)}:${s.block}`,
      slot = `${s.build}:${s.case_id}:${s.block}:${s.slot}`;
    if (identities.has(id) || slots.has(slot)) throw new Error(`duplicate sample or slot ${id}`);
    identities.add(id);
    slots.add(slot);
    const k = measurementId(s.build, s.case_id, s.column);
    if (!samples.has(k)) samples.set(k, []);
    samples.get(k)!.push(s);
  }
  const observations = new Map<string, Observation>();
  for (const raw of dataset.observations) {
    const o = observationSchema.parse(raw);
    if (o.build !== build) throw new Error("invalid host observation");
    const id = `${o.build}:${o.group}:${o.phase}`;
    if (observations.has(id)) throw new Error(`duplicate observation ${id}`);
    observations.set(id, o);
  }
  for (const c of m.cases) {
    const has = [...c.columns, TESSERA_AA].map((column) =>
      samples.get(measurementId(build, caseId(c), column)),
    );
    const group = `${build}:${caseGroup(c)}`;
    if (
      dataset.partial &&
      has.every((s) => !s) &&
      !observations.has(`${group}:start`) &&
      !observations.has(`${group}:end`)
    )
      continue;
    if (has.some((s) => s?.length !== m.blocks))
      throw new Error(`missing blocks: ${build}/${caseId(c)}`);
    const start = observations.get(`${group}:start`),
      end = observations.get(`${group}:end`);
    if (!start || !end || end.unix_seconds < start.unix_seconds)
      throw new Error(`incomplete group ${group}`);
  }
  if (!dataset.samples.length) throw new Error("no measurements");
  const adapters = new Map(m.columns.map((column) => [column.id, column.adapter]));
  const expectedMemory = new Map(m.cases.map((c) => [caseId(c), caseMemoryColumns(c, adapters)]));
  const memories = new Set<string>();
  for (const raw of dataset.memory) {
    const r = memorySchema.parse(raw);
    const id = measurementId(r.build, r.case_id, r.column);
    const c = m.cases.find((c) => caseId(c) === r.case_id);
    if (
      r.build !== build ||
      !r.verified ||
      !c ||
      !expectedMemory.get(r.case_id)?.includes(r.column) ||
      memories.has(id)
    )
      throw new Error(`invalid or duplicate memory sample ${id}`);
    if (c.operation.kind !== "sort") {
      if (r.output_bytes === undefined) throw new Error("missing mandatory output allocation");
      const expected =
        c.operation.kind === "argsort"
          ? c.len * m.index_bytes!
          : c.operation.kind === "partition-buckets"
            ? (c.operation.bucket_count + 1) * m.index_bytes!
            : 0;
      if (r.output_bytes !== expected || r.peak_extra_bytes < r.output_bytes)
        throw new Error(
          "mandatory output allocation differs from the operation or exceeds its peak",
        );
    }
    memories.add(id);
  }
  for (const c of m.cases) {
    if (dataset.partial && !samples.has(measurementId(build, caseId(c), TESSERA))) continue;
    for (const column of expectedMemory.get(caseId(c))!)
      if (!memories.has(measurementId(build, caseId(c), column)))
        throw new Error(`missing memory sample ${build}/${caseId(c)}/${column}`);
  }
}
/** Load current single-build runs, checking provenance before merging their journals. */
export async function loadRun(directories: string[], partial = false): Promise<Dataset> {
  let dataset: Dataset | undefined;
  for (const directory of directories) {
    if ((await readdir(directory)).some((name) => name.startsWith("manifest-")))
      throw new Error(
        "Multiple-build artifacts are unsupported; use their original revision to regenerate",
      );
    const host = await readJson(join(directory, "host.json"));
    assertObject(host);
    const manifest = parseManifest(await readJson(join(directory, "manifest.json")));
    if (dataset) {
      if (!isDeepStrictEqual(host, dataset.host))
        throw new Error("host fingerprints differ; cannot merge runs");
      if (!isDeepStrictEqual(manifest, dataset.manifest))
        throw new Error("build provenance differs");
    } else {
      dataset = { host, manifest, samples: [], observations: [], memory: [], partial };
    }
    const memory = await readJson(join(directory, "memory-manifest-default.json"));
    assertObject(memory);
    for (const field of "plan index_bytes schema blocks source_sha256 rustc target profile opt_level debug features cargo_encoded_rustflags cc cxx native_build native_sources go_build".split(
      " ",
    )) {
      if (!isDeepStrictEqual(memory[field], manifest[field]))
        throw new Error(`memory provenance differs: default/${field}`);
    }
    const caseMemory = (c: Partial<Case> | null) =>
      c && typeof c === "object" && [c.ty, c.distribution, c.len, c.operation, c.memory_columns];
    if (
      !Array.isArray(memory.cases) ||
      !isDeepStrictEqual(memory.cases.map(caseMemory), manifest.cases.map(caseMemory))
    )
      throw new Error("memory provenance differs: default/cases");
    for (const row of await readJsonLines(join(directory, "blocks.jsonl"))) {
      assertObject(row);
      if (row.kind === "sample") dataset.samples.push(row as unknown as Sample);
      else if (row.kind === "observation") dataset.observations.push(row as unknown as Observation);
      else throw new Error("unknown block record");
    }
    dataset.memory.push(...((await readJsonLines(join(directory, "memory.jsonl"))) as Memory[]));
  }
  if (!dataset) throw new Error("No result directories");
  validateRun(dataset);
  return dataset;
}
