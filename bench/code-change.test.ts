// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { codeChange, codeTable } from "./code-change.ts";
import { createTempGitRepo } from "./test-git.ts";

test("shared code statistics exclude comments and tests and support commits and the working tree", async (t) => {
  const { root, git, write, commit } = await createTempGitRepo(t);
  const refine =
    '/* outer /* nested */ comment */\nfn run() {\n let text = r#"// literal"#;\n use_key();\n}\n#[cfg(all(feature="rayon", test))] fn helper() {}\n#[cfg(test)] pub(crate) mod checks;\n';
  await write({
    "rust/tessera-order/src/lib.rs": "mod engine;\npub fn sort() {}\n",
    "rust/tessera-order/src/parallel.rs": "pub fn par_sort() {}\n",
    "rust/tessera-order/src/engine/mod.rs": "mod refine;\nmod key;\nmod block;\nmod unwind;\n",
    "rust/tessera-order/src/engine/refine.rs": refine,
    "rust/tessera-order/src/engine/refine/checks.rs": "fn test_helper() {}\n",
    "rust/tessera-order/src/engine/key.rs": "fn key() {}\n",
    "rust/tessera-order/src/engine/block.rs": "fn block() {}\n",
    "rust/tessera-order/src/engine/unwind.rs": "fn unwind() {}\n",
    "rust/tessera-order/src/engine/trace.rs": "fn trace() {}\n",
  });
  const base = await commit("baseline");
  await write({
    "rust/tessera-order/src/engine/refine.rs": refine.replace(
      " use_key();",
      " use_key();\n extra();",
    ),
    "rust/tessera-order/src/engine/order.rs": "fn order() {}\n",
    "rust/tessera-order/src/engine/tile/plan.rs": "fn plan() {}\n",
  });
  await rm(join(root, "rust/tessera-order/src/engine/block.rs"));
  await commit("current");

  const change = await codeChange(base, "HEAD", root);
  assert.deepEqual([change.baseline, change.current, change.added, change.removed], [7, 9, 3, 1]);
  assert.ok(!change.files.some((file) => /checks|lib\.rs|parallel\.rs|trace\.rs/.test(file.path)));
  const table = codeTable(change, { baseline: "main", current: "PR" });
  assert.match(table, /`engine\/refine\.rs`/);
  assert.ok(change.files.some((file) => file.path === "engine/order.rs" && file.current === 1));
  assert.ok(change.files.some((file) => file.path === "engine/tile/plan.rs" && file.current === 1));
  assert.doesNotMatch(table, /`engine\/key\.rs`/);
  // Replacements remain visible even when the file's total does not change.
  const replaced = {
    ...change,
    files: [{ path: "engine/key.rs", baseline: 1, current: 1, added: 1, removed: 1 }],
  };
  assert.match(codeTable(replaced, { baseline: "main", current: "PR" }), /`engine\/key\.rs`/);

  await write({ "rust/tessera-order/src/engine/order.rs": "fn order() {}\nfn dirty() {}\n" });
  const cli = fileURLToPath(new URL("../tools/index.ts", import.meta.url));
  const result = spawnSync(process.execPath, [cli, "code", "--details"], {
    cwd: root,
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stderr);
  const working = JSON.parse(result.stdout);
  assert.deepEqual(
    [working.baseline, working.current, working.net, working.hash],
    [9, 10, 1, null],
  );
  assert.equal((await codeChange("HEAD", "HEAD", root)).current, 9);

  await write({ ".gitattributes": "rust/tessera-order/src/engine/refine.rs export-ignore\n" });
  await commit("archive excludes source");
  await assert.rejects(codeChange("HEAD", "HEAD", root), /ENOENT/);
  await git("reset", "--hard", "HEAD^");

  // Follow a test-only declaration in engine/mod.rs without excluding older revisions.
  await write({
    "rust/tessera-order/src/engine/mod.rs": "mod refine;\n#[cfg(test)] mod unwind;\n",
  });
  await commit("make unwind test-only");
  const testOnly = await codeChange("HEAD^", "HEAD", root);
  assert.deepEqual(
    testOnly.files.find((file) => file.path === "engine/unwind.rs"),
    { path: "engine/unwind.rs", baseline: 1, current: 0, added: 0, removed: 1 },
  );
  await rm(join(root, "rust/tessera-order"), { recursive: true });
  assert.equal((await codeChange("HEAD", undefined, root)).current, 0);

  await write({ "rust/tessera-sort/src/refine.rs": "fn legacy() {}\n" });
  const preRename = await commit("pre-rename layout");
  await assert.rejects(codeChange(preRename, "HEAD^", root), /Unsupported pre-rename revision/);

  await rm(join(root, "rust/tessera-sort"), { recursive: true });
  await write({
    "rust/tessera-order/src/lib.rs": "mod engine;\npub fn sort() {}\n",
    "rust/tessera-order/src/engine.rs": "fn legacy_engine() {}\n",
  });
  const preEngineRootOnly = await commit("post-rename pre-engine layout without engine dir");
  await assert.rejects(
    codeChange(preEngineRootOnly, base, root),
    /Unsupported pre-engine-layout revision/,
  );

  await write({ "rust/tessera-order/src/engine/plan.rs": "fn legacy_plan() {}\n" });
  const preEnginePartial = await commit("post-rename pre-engine layout without engine/mod.rs");
  await assert.rejects(
    codeChange(preEnginePartial, base, root),
    /Unsupported pre-engine-layout revision/,
  );
});

test("figure trace instrumentation is not production code", async () => {
  const { production } = await import("./code-source.ts");
  const source =
    "use crate::trace::{self, Event};\nuse crate::key;\nfn run() {\n trace::emit(|| Event::Begin {\n len: 1,\n });\n work();\n trace::emit(|| Event::Final { physical })\n}\n";
  const expected = ["use crate :: key ;", "fn run ( ) {", "work ( ) ;", "}"];
  assert.deepEqual(production(source).lines, expected);
  assert.deepEqual(
    production(source.replace("crate::trace", "crate::engine::trace")).lines,
    expected,
  );
});
