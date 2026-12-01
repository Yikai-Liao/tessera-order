// SPDX-License-Identifier: BSD-2-Clause

import { continuous } from "../../catalog.ts";
import type { LocalRun } from "../../local/model.ts";
import { pairedBmf } from "../paired.ts";
import type { BencherReport } from "../report.ts";

export const hash = "a".repeat(40);
export const baseHash = "b".repeat(40);

/** Cloud identity; tests supply the actual paired ratios independently. */
export function fixture(): BencherReport {
  return {
    uuid: "r-1",
    start_time: "2026-11-07T02:00:00Z",
    end_time: "2026-11-07T02:01:00Z",
    project: { slug: "proj" },
    testbed: { uuid: "t-1", name: continuous.testbed, spec: { uuid: "spec-1" } },
    branch: {
      uuid: "br-pr",
      name: "pr-8",
      head: {
        uuid: "h-pr",
        version: { hash },
        start_point: { branch: "br-main", head: "h-main", version: { hash: baseHash } },
      },
    },
    results: [[]],
  };
}

/** Construct a Bencher Cloud report populated from `runs`'s paired ratios. */
export function cloudReportFor(
  runs: LocalRun[],
  overrides: { uuid?: string; startTime?: string; branch?: string; head?: string } = {},
): BencherReport {
  const report = fixture();
  if (overrides.uuid) report.uuid = overrides.uuid;
  if (overrides.startTime) report.start_time = overrides.startTime;
  if (overrides.branch) report.branch.name = overrides.branch;
  if (overrides.head) report.branch.head.uuid = overrides.head;
  report.branch.head.start_point = null;
  report.results = [
    Object.entries(pairedBmf(runs)).map(([name, metric]) => ({
      benchmark: { name, uuid: name },
      measures: [
        {
          measure: { name: "paired-time-ratio", uuid: "ratio" },
          metric: { uuid: name, value: metric["paired-time-ratio"].value },
        },
      ],
    })),
  ];
  return report;
}
