// SPDX-License-Identifier: BSD-2-Clause

// Browser-safe: published-data schemas decode executions without reading the catalog.

import { z } from "zod";

/** `serial`, or `tN`: the parallel entry point in an N-worker pool; `t1` is not `serial`. */
export type Execution = "serial" | `t${number}`;

/** Decode the canonical spelling of an execution. */
export function parseExecution(text: string): Execution {
  if (
    text === "serial" ||
    (/^t[1-9]\d*$/.test(text) && Number.isSafeInteger(Number(text.slice(1))))
  )
    return text as Execution;
  throw new Error(`Invalid execution ${JSON.stringify(text)}; expected serial or tN with N >= 1`);
}

/** Strict execution schema shared by plans (including JSON Schema export) and tracking journals. */
export const executionSchema = z
  .union([z.literal("serial"), z.templateLiteral(["t", z.number().int().positive()])])
  .refine((text) => {
    try {
      return parseExecution(text) === text;
    } catch {
      return false;
    }
  }, "expected serial or tN with N >= 1");

export function timedExecution(id: string): Execution | undefined {
  const separator = id.lastIndexOf("/");
  if (separator < 0) return undefined;
  try {
    return parseExecution(id.slice(separator + 1));
  } catch {
    return undefined;
  }
}

/** Pool workers of a parallel execution, absent for the serial entry point. */
export function executionThreads(execution: Execution) {
  return execution === "serial" ? undefined : Number(execution.slice(1));
}

/** Serial first, then ascending worker counts. */
export function compareExecutions(a: Execution, b: Execution) {
  return (executionThreads(a) ?? 0) - (executionThreads(b) ?? 0);
}

/** Expand a stride-free Linux taskset CPU list (`2`, `0-3`, `0,2,4,6-8`) in list order. */
export function parseCpuList(text: string): number[] {
  if (!/^\d+(?:-\d+)?(?:,\d+(?:-\d+)?)*$/.test(text))
    throw new Error(`Invalid CPU list ${JSON.stringify(text)}`);
  const cpus: number[] = [];
  for (const part of text.split(",")) {
    const [first, last = first] = part.split("-").map(Number);
    if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first > last || last > 65535)
      throw new Error(`Invalid CPU range ${JSON.stringify(part)}`);
    for (let cpu = first; cpu <= last; cpu++) cpus.push(cpu);
  }
  return cpus;
}

/** Linux taskset CPU lists without strides; shared by the CLI and retained sessions. */
export const cpuListSchema = z.string().refine((value) => {
  try {
    return parseCpuList(value).length > 0;
  } catch {
    return false;
  }
}, "expected a Linux CPU list, such as 2 or 0,2,4,6");
