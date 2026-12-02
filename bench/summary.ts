// SPDX-License-Identifier: BSD-2-Clause

import type { PairedVerdict } from "./statistics.ts";

/** Escape pipes and line breaks so arbitrary text stays inside one Markdown table cell. */
export function markdownCell(value: unknown) {
  return String(value ?? "unavailable")
    .replaceAll("|", "\\|")
    .replace(/[\r\n]+/g, " ");
}

/** Render a GitHub-flavored Markdown table with optional right-aligned column indices. */
export function markdownTable(
  headers: string[],
  rows: unknown[][],
  rightAligned: readonly number[] = [],
) {
  const rule = headers.map((_, index) => (rightAligned.includes(index) ? "---:" : "---"));
  return [
    `| ${headers.map(markdownCell).join(" | ")} |`,
    `| ${rule.join(" | ")} |`,
    ...rows.map((row) => `| ${row.map(markdownCell).join(" | ")} |`),
  ].join("\n");
}

/** A measured comparison; the enclosing report names its denominator and interval kind. */
export interface ResultRow {
  id: string;
  ratio: number;
  low: number;
  high: number;
  verdict: PairedVerdict;
  aaLow?: number;
  aaHigh?: number;
}

/** Return bounded, actionable evidence without loading a full report into model context. */
export function resultSummary(rows: ResultRow[], priority: "slower" | "faster" = "slower") {
  const changes = rows
    .filter((row) => row.verdict !== "within noise")
    .toSorted(
      (a, b) =>
        Number(b.verdict === priority) - Number(a.verdict === priority) ||
        Math.abs(Math.log(b.ratio)) - Math.abs(Math.log(a.ratio)) ||
        a.id.localeCompare(b.id),
    );
  const count = (verdict: PairedVerdict) => rows.filter((row) => row.verdict === verdict).length;
  return {
    measured: rows.length,
    slower: count("slower"),
    faster: count("faster"),
    withinNoise: count("within noise"),
    inconclusive: count("inconclusive"),
    focus: changes.slice(0, 5).map(({ id, ratio, low, high, verdict, aaLow, aaHigh }) => ({
      id,
      ratio,
      range: [low, high],
      verdict,
      ...(aaLow === undefined ? {} : { aaRange: [aaLow, aaHigh] }),
    })),
    omittedChanges: Math.max(0, changes.length - 5),
  };
}
