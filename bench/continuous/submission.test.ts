// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { createTempDir } from "../test-git.ts";
import { writePaired } from "./fixtures/paired.ts";
import { baseHash, cloudReportFor, hash } from "./fixtures/report.ts";

test("submission archives ratios on the PR branch without resetting its Head", async (t) => {
  const directory = await createTempDir(t, "tessera-submission-");
  const runs = await writePaired(directory);
  const report = cloudReportFor(runs, { branch: "pr-7" });
  await writeFile(join(directory, "cloud.json"), JSON.stringify(report));
  const bin = join(directory, "bin");
  await mkdir(bin);
  await writeFile(
    join(bin, "bencher"),
    `#!/usr/bin/env bun
// SPDX-License-Identifier: BSD-2-Clause
const fs = require("node:fs");
const path = require("node:path");
fs.writeFileSync(path.join(process.env.SUBMISSION_FIXTURE, "args.json"), JSON.stringify(process.argv.slice(2)));
process.stdout.write(fs.readFileSync(path.join(process.env.SUBMISSION_FIXTURE, "cloud.json")));
`,
    { mode: 0o755 },
  );
  const options = {
    artifacts: directory,
    prepared: join(directory, "prepared"),
    project: "project",
    out: join(directory, "submitted"),
    hash,
    baseHash,
    pr: "7",
  };
  const source = `import {submitContinuous} from ${JSON.stringify(new URL("./runner.ts", import.meta.url).href)}; await submitContinuous(${JSON.stringify(options)});`;
  const child = spawnSync(process.execPath, ["--input-type=module", "-e", source], {
    encoding: "utf8",
    env: {
      ...process.env,
      PATH: `${bin}:${process.env.PATH}`,
      SUBMISSION_FIXTURE: directory,
      BENCHER_API_KEY: "fixture-key",
    },
  });
  assert.equal(child.status, 0, child.stderr);
  const args = JSON.parse(await readFile(join(directory, "args.json"), "utf8")) as string[];
  assert.ok(args.includes("--branch=pr-7") || args[args.indexOf("--branch") + 1] === "pr-7");
  assert.ok(!args.some((arg) => arg.startsWith("--start-point")));
});
