// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readdir } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { GO_MODULE, goReleaseVersion } from "../.github/scripts/release.ts";
import { createTempDir } from "../bench/test-git.ts";
import { hostedMatrix, parseShard } from "./continuous.ts";
import { createProgram } from "./index.ts";

const cli = fileURLToPath(new URL("./index.ts", import.meta.url));

test("CLI exposes experiments separately from continuous stages and CI checks", () => {
  const program = createProgram();
  const group = (name: string) => program.commands.find((command) => command.name() === name)!;
  const compare = group("compare");
  assert.deepEqual(compare.commands.map((command) => command.name()).sort(), [
    "commit",
    "counters",
    "implementations",
    "probe-counters",
    "python",
    "resume",
    "revisions",
  ]);
  assert.deepEqual(
    group("continuous")
      .commands.map((command) => command.name())
      .sort(),
    ["matrix", "measure", "prepare", "submit"],
  );
  assert.ok(group("ci").commands.some((command) => command.name() === "check"));
  assert.ok(!program.commands.some((command) => command.name() === "check"));
  for (const command of compare.commands) {
    const options = command.options.map((option) => option.long);
    assert.ok(!options.includes("--shard"));
    assert.ok(!options.includes("--prepare-only"));
    assert.equal(options.includes("--implementations"), command.name() === "implementations");
    const plan = command.options.find((option) => option.long === "--plan");
    if (plan)
      assert.ok(
        plan.description.includes(
          ["commit", "counters"].includes(command.name())
            ? "local/continuous"
            : "smoke/release/parallel",
        ),
      );
  }
  const prepare = group("continuous").commands.find((command) => command.name() === "prepare")!;
  assert.equal(
    prepare.options.find((option) => option.long === "--plan")!.defaultValue,
    "continuous",
  );
});

test("CLI rejects misplaced options before creating outputs", async (t) => {
  const directory = await createTempDir(t, "tessera-cli-");
  for (const args of [
    ["compare", "commit", "--implementations", "tessera"],
    ["compare", "counters", "--implementations", "tessera"],
    ["compare", "revisions", "--implementations", "tessera"],
    ["compare", "commit", "--prepare-only"],
    ["compare", "commit", "--shard", "1/4"],
    ["continuous", "measure", "missing", "--shard", "5/4"],
    ["continuous", "measure", "missing", "--shard", "1/65"],
  ]) {
    const result = spawnSync(process.execPath, [cli, ...args, "--out", join(directory, "result")], {
      encoding: "utf8",
    });
    assert.equal(result.status, 1, result.stderr);
    assert.equal(result.stdout, "");
    assert.deepEqual(await readdir(directory), []);
  }
  assert.deepEqual(parseShard("1/4"), { index: 1, count: 4 });
  for (const value of ["0/4", "1/0", "1/4junk", "1.5/4", "1/4/2"])
    assert.throws(() => parseShard(value));
});

test("the hosted matrix sizes either language using its inventory and cap", () => {
  assert.deepEqual(hostedMatrix(1, 4).include, [{ shard: "1/1", artifact: "paired-1" }]);
  assert.deepEqual(hostedMatrix(2, 8).include, [
    { shard: "1/2", artifact: "paired-1" },
    { shard: "2/2", artifact: "paired-2" },
  ]);
  assert.equal(hostedMatrix(100, 4).include.length, 4);
  assert.equal(hostedMatrix(100, 8).include.length, 8);
});

test("Go release validation requires the exact module and a canonical v0 or v1 tag", () => {
  const manifest = `module ${GO_MODULE}\ngo 1.27\n`;
  assert.equal(goReleaseVersion("go/tessera/v0.1.0", manifest), "v0.1.0");
  assert.equal(goReleaseVersion("go/tessera/v1.4.2-rc.1", manifest), "v1.4.2-rc.1");
  for (const tag of [
    "rust/v0.1.0",
    "go/tessera/v2.0.0",
    "go/tessera/v01.0.0",
    "go/tessera/v1.01.0",
    "go/tessera/v1.2",
    "go/tessera/v1.0.0-rc.01",
    "go/tessera/v1.0.0+meta",
  ])
    assert.throws(() => goReleaseVersion(tag, manifest), /canonical/);
  assert.throws(
    () => goReleaseVersion("go/tessera/v1.0.0", "module example.com/other"),
    /path mismatch/,
  );
});
