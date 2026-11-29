// SPDX-License-Identifier: BSD-2-Clause

import { mkdir, rm } from "node:fs/promises";
import { join } from "node:path";
import { command } from "../tools/process.ts";
import { catalog, executionThreads, parseCriterionId, revisionSampling } from "./catalog.ts";
import { type GoBuild, readGoBuild } from "./tracking/result.ts";
import { buildBenchmark, copySnapshot, type Workspace } from "./workspace.ts";

export interface GoRequest {
  id: string;
  case: Omit<ReturnType<typeof parseCriterionId>, "execution">;
  record_bytes: number;
  batch: number;
  implementation: string;
  threads: number;
  parallel: boolean;
  samples: number;
  warm_ns: number;
  window_ns: number;
}
export type GoRequests = Record<string, GoRequest>;

export async function buildGoWorker(root: string, workspace: Workspace) {
  const { tree, directory } = workspace;
  await mkdir(directory, { recursive: true });
  if (root !== tree)
    for (const path of ["bench/go", "go/tessera"]) {
      await rm(join(tree, path), { recursive: true, force: true });
      await copySnapshot(join(root, path), join(tree, path), root);
    }
  const binary = join(directory, process.platform === "win32" ? "go-worker.exe" : "go-worker");
  await command(
    "go",
    ["build", "-mod=readonly", "-trimpath", "-buildvcs=false", "-o", binary, "."],
    {
      cwd: join(tree, "bench/go"),
      env: { GOTOOLCHAIN: "go1.27.4", GOWORK: "off", GOEXPERIMENT: "simd", CGO_ENABLED: "0" },
    },
  );
  return binary;
}

/** One exchange boundary checks worker errors and case identity for every caller. */
async function queryGo(binary: string, requests: object[]) {
  const replies: Record<string, unknown>[] = [];
  await command(binary, [], {
    interact: async (exchange) => {
      for (const request of requests) {
        const reply = JSON.parse(await exchange(JSON.stringify(request)));
        if (reply.error) throw new Error(String(reply.error));
        if ("id" in request && reply.id !== request.id)
          throw new Error("Go worker returned the wrong case identity");
        replies.push(reply);
      }
    },
  });
  return replies;
}

export async function goBuildInfo(binary: string): Promise<GoBuild> {
  return readGoBuild((await queryGo(binary, [{ action: "info" }]))[0]);
}

/** Reconstruct each wire request from its catalog identity; persisted fields are no authority. */
export function goCaseRequest(id: string, implementation = "go-tessera"): GoRequest {
  if (!id.startsWith("go/")) throw new Error("Expected a Go timed case identity");
  const { execution, ...input } = parseCriterionId(id);
  const budget = revisionSampling(input.len);
  const threads = executionThreads(execution);
  return {
    id,
    case: input,
    record_bytes: catalog.types.find((record) => record.id === input.ty)!.bytes,
    batch: Math.max(1, Math.floor(catalog.criterionBatchRecords / input.len)),
    implementation,
    parallel: threads !== undefined,
    threads: threads ?? 1,
    samples: budget.samples,
    warm_ns: Math.floor((budget.warm_ms * 1000) / budget.samples) * 1000,
    window_ns: Math.floor((budget.window_ms * 1000) / budget.samples) * 1000,
  };
}

/** The existing plan resolver owns numeric boundaries and batch limits. */
export async function goRequests(workspace: Workspace, path: string, implementation: string) {
  const { executable } = await buildBenchmark(workspace.tree, workspace.target, "compare", [], {
    profile: "dev",
    env: Object.fromEntries(
      ["CARGO_BUILD_TARGET", "CARGO_PROFILE_BENCH_DEBUG", "RUSTFLAGS", "CC", "CXX"]
        .filter((name) => process.env[name] === "")
        .map((name) => [name, undefined]),
    ),
  });
  const result = await command(executable, ["describe", path], { capture: true });
  const requests: GoRequests = {};
  for (const line of result.split("\n").filter(Boolean)) {
    const descriptor = JSON.parse(line);
    requests[descriptor.id] = goCaseRequest(descriptor.id, implementation);
  }
  return requests;
}

export async function listGo(binary: string, requests: GoRequests) {
  const replies = await queryGo(
    binary,
    Object.values(requests).map((request) => ({ ...request, action: "list" })),
  );
  return replies
    .flatMap((reply) => {
      if (Boolean(reply.route) === Boolean(reply.decline))
        throw new Error("Invalid Go worker inventory");
      return reply.route ? [String(reply.id)] : [];
    })
    .sort();
}

export async function goDigests(binary: string, requests: GoRequests, ids: string[]) {
  const replies = await queryGo(
    binary,
    ids.map((id) => ({ ...requests[id], action: "digest" })),
  );
  return replies.map((reply) => {
    if (typeof reply.digest !== "string" || !/^[a-f0-9]{16}$/.test(reply.digest))
      throw new Error("Missing Go input digest");
    return reply.digest;
  });
}
