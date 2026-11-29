// SPDX-License-Identifier: BSD-2-Clause

import { mkdir, rm } from "node:fs/promises";
import { join } from "node:path";
import { command } from "../tools/process.ts";
import { type GoBuild, readGoBuild } from "./tracking/result.ts";
import { copySnapshot, type Workspace } from "./workspace.ts";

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

/** Read the language worker's build provenance through its protocol. */
export async function goBuildInfo(binary: string): Promise<GoBuild> {
  let info: unknown;
  await command(binary, [], {
    interact: async (exchange) => {
      const reply = JSON.parse(await exchange(JSON.stringify({ action: "info" })));
      if (reply.error) throw new Error(String(reply.error));
      info = reply;
    },
  });
  return readGoBuild(info);
}
