// SPDX-License-Identifier: BSD-2-Clause

import {
  caseName,
  caseParts,
  caseSection,
  type Execution,
  executionSection,
  SORT,
} from "../catalog.ts";
import { formatChange } from "../plot/annotations.ts";
import { describeTrendGroups, renderTrends, type TrendChart } from "../plot/trends.ts";
import { geomean } from "../statistics.ts";
import { MIN_SWING, seriesSwing, type TrendSummary } from "./history.ts";
import { BUILD, MAJOR, short } from "./report.ts";

const cell = (changes: number[] | undefined) =>
  changes
    ? {
        changes,
        value: formatChange(changes.at(-1)!),
        major: Math.abs(changes.at(-1)!) >= MAJOR,
      }
    : null;

/** Group continuous history's focus cases and aggregates without leaking its protocol. */
export function trendSvg(trend: TrendSummary, base = "main") {
  const series = new Map(trend.series.map((entry) => [entry.name, entry]));
  const selected = trend.focus
    .map((entry) => entry.name)
    .sort(
      (a, b) =>
        seriesSwing(series.get(b)!.changes) - seriesSwing(series.get(a)!.changes) ||
        a.localeCompare(b),
    );
  const aggregate = (execution: Execution) => {
    // Operations have their own sections, so an execution's aggregate covers full sorting only.
    const inExecution = trend.series.filter((entry) => {
      const parts = caseParts(entry.name);
      return parts.execution === execution && !parts.operation;
    });
    if (!inExecution.length) return undefined;
    return trend.runs.map((_, i) => geomean(inExecution.map((entry) => 1 + entry.changes[i])) - 1);
  };
  const row = (name: string) => {
    const changes = series.get(name)!.changes;
    return {
      name: { ...caseName(name), strong: Math.abs(changes.at(-1)!) >= MAJOR },
      aggregate: false,
      cells: [cell(changes)],
    };
  };
  const sorting = (name: string) => !caseParts(name).operation;
  const groups = [
    ...trend.executions.map((execution) => ({
      title: executionSection(SORT, execution).title,
      rows: [
        {
          name: { input: "Overall", tag: "", sub: "geometric mean", strong: true },
          aggregate: true,
          cells: [cell(aggregate(execution))],
        },
        ...selected
          .filter((name) => sorting(name) && caseParts(name).execution === execution)
          .map(row),
      ],
    })),
    // Each operation keeps its focused cases under its own heading, after the sorting sections.
    ...[
      ...Map.groupBy(
        selected
          .filter((name) => !sorting(name))
          .sort((a, b) => caseSection(a).order - caseSection(b).order),
        (name) => caseSection(name).title,
      ),
    ].map(([title, names]) => ({ title, rows: names.map(row) })),
  ] satisfies TrendChart["groups"];
  const progress = (1 + trend.overall.at(-1)!) / (1 + trend.overall[0]) - 1;
  return renderTrends({
    title: { input: "Run time during this PR", sub: "first to latest run", tag: "", strong: true },
    headline: `PR benchmark history: ${BUILD} ${formatChange(progress)} run time over ${trend.runs.length} runs`,
    description: describeTrendGroups(
      groups,
      (row) => `${BUILD} ${row.cells[0]?.changes.map(formatChange).join(", ") ?? "—"}`,
    ),
    columns: [
      {
        name: BUILD,
        value: formatChange(progress),
        detail: `${trend.runs.length} runs`,
        tone: progress < 0 ? "primary" : progress > 0 ? "radix" : "text",
      },
    ],
    groups,
    minimumSpan: MIN_SWING,
    reference: `${base} ${short(trend.base)} · runs ${short(trend.runs[0].hash)} → ${short(trend.runs.at(-1)!.hash)}`,
    guide: `value: latest run against its ${base} baseline · one scale per row · —: no comparable history`,
  });
}
