// SPDX-License-Identifier: BSD-2-Clause

import { type caseParts, caseSection } from "../catalog.ts";
import { geomean as geomeanValues } from "../statistics.ts";

export interface BencherReport {
  uuid: string;
  start_time?: string;
  end_time?: string;
  project: { slug: string };
  testbed: { uuid: string; name: string; spec?: { uuid: string } | null };
  branch: {
    uuid: string;
    name: string;
    head: {
      uuid: string;
      version: { hash: string } | null;
      start_point: {
        branch: string;
        head: string;
        version: { hash: string } | null;
      } | null;
    };
  };
  results: {
    benchmark: { uuid: string; name: string };
    measures: {
      measure: { uuid: string; name: string };
      metric: { uuid: string; value: number };
    }[];
  }[][];
}

export interface Row {
  name: string;
  parts: ReturnType<typeof caseParts>;
  label: string;
  benchmark: string;
  measure: string;
  value: number;
  lower: number | null;
  upper: number | null;
  change: number;
  verdict: "regression" | "improvement" | "within";
}

export type Verdict = Row["verdict"];
export type ReportSummary = ReturnType<typeof summarizeRows>;

interface ReportIdentity {
  hash: string | null;
  baseHash: string | null;
  history: { branch: string; head: string }[];
  testbed: BencherReport["testbed"];
  project: string;
  uuid: string;
}

/** The one hosted build's name in figures and reports. */
export const BUILD = "Tessera";

export function short(hash: string | null) {
  return hash ? hash.slice(0, 7) : "unknown";
}

const VERDICTS: Record<Verdict, number> = {
  regression: 0,
  improvement: 1,
  within: 2,
};

// Display tier for alerted cases, chosen for readability rather than
// measured: the threshold model alone decides what is alerted, and this only
// decides which changes are set in bold.
export const MAJOR = 0.2;

export function isMajor(r: Row) {
  return Math.abs(r.change) >= MAJOR;
}

/** Decode Cloud history values; raw paired samples remain the verdict authority. */
export function cloudRows(report: BencherReport) {
  return (report.results?.[0] ?? []).flatMap((result) =>
    result.measures.map((entry) => {
      const value = entry.metric.value;
      if (!Number.isFinite(value) || value <= 0) throw new Error("Invalid Cloud ratio");
      return {
        name: result.benchmark.name,
        benchmark: result.benchmark.uuid,
        measure: entry.measure.uuid,
        value,
      };
    }),
  );
}

/** Order authoritative row verdicts and summarize each build independently. */
export function summarizeRows(rows: Row[], identity: ReportIdentity) {
  // Worst first: the largest slowdowns, then the largest speedups.
  rows.sort(
    (a, b) =>
      VERDICTS[a.verdict] - VERDICTS[b.verdict] ||
      (a.verdict === "improvement" ? a.change - b.change : b.change - a.change) ||
      a.name.localeCompare(b.name),
  );
  const count = (verdict: Verdict) => rows.filter((r) => r.verdict === verdict).length;
  // The geometric mean of current/baseline weighs a 2× win on a 700 ns case
  // and on a 10 ms case equally, which an arithmetic mean of times would not.
  return {
    rows,
    compared: rows.length,
    geomean: rows.length ? geomeanValues(rows.map((r) => r.value)) : null,
    best: rows.find((r) => r.verdict === "improvement") ?? null,
    regressions: count("regression"),
    improvements: count("improvement"),
    ...identity,
  };
}

/** The geometric mean of current/baseline over compared cases, optionally within one
 * figure section. */
export function geomean(summary: ReportSummary, section?: string) {
  const compared =
    section === undefined
      ? summary.rows
      : summary.rows.filter((r) => caseSection(r.name).title === section);
  if (!compared.length) return null;
  return {
    change: geomeanValues(compared.map((r) => r.value)) - 1,
    cases: compared.length,
  };
}

/** Figure sections present in a report, in reading order. */
export function sections(summary: ReportSummary) {
  return [
    ...new Set(
      summary.rows
        .map((r) => caseSection(r.name))
        .sort(
          (a, b) => a.order - b.order || a.title.localeCompare(b.title, "en", { numeric: true }),
        )
        .map((section) => section.title),
    ),
  ];
}
