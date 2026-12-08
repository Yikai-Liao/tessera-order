// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  CLAUSECKER_NOTICE,
  checkGoSource,
  checkLicenseHeader,
  checkRepository,
  checkRustSource,
  checkSymlinks,
  checkTypeScriptGraph,
} from "./check-architecture.ts";

const src = "rust/tessera-order/src";
const engine = `${src}/engine`;
const facade = `${engine}/mod.rs`;
const workspace = `${engine}/workspace.rs`;

function rejects(path: string, rule: string, sources: string[]) {
  for (const source of sources)
    assert.ok(
      checkRustSource(path, source).some(
        (m) => m.startsWith(`${path}:`) && m.includes(`[${rule}]`),
      ),
      source,
    );
}

const accepts = (path: string, source: string) =>
  assert.deepEqual(checkRustSource(path, source), []);

test("the repository satisfies the architecture policies", async () => {
  assert.deepEqual(await checkRepository(), []);
});

async function seedCanonicalLinks(root: string) {
  await mkdir(join(root, "go"), { recursive: true });
  await mkdir(join(root, "rust/tessera-order"), { recursive: true });
  for (const target of ["AGENTS.md", "go/AGENTS.md", "README.md", "LICENSE"])
    await writeFile(join(root, target), "placeholder\n");
  await symlink("AGENTS.md", join(root, "CLAUDE.md"));
  await symlink("AGENTS.md", join(root, "go/CLAUDE.md"));
  await symlink("../../README.md", join(root, "rust/tessera-order/README.md"));
  await symlink("../../LICENSE", join(root, "rust/tessera-order/LICENSE"));
}

test("the CLI checks untracked Rust source and skips deleted and ignored files", async () => {
  const root = await mkdtemp(join(tmpdir(), "tessera-architecture-"));
  const script = fileURLToPath(new URL("./check-architecture.ts", import.meta.url));
  const run = () => spawnSync(process.execPath, [script], { cwd: root, encoding: "utf8" });
  try {
    execFileSync("git", ["init", "-q"], { cwd: root });
    await seedCanonicalLinks(root);
    await mkdir(join(root, engine), { recursive: true });
    await writeFile(join(root, engine, "deleted.rs"), "#![allow(warnings)]");
    execFileSync("git", ["add", `${engine}/deleted.rs`], { cwd: root });
    await rm(join(root, engine, "deleted.rs"));
    await writeFile(join(root, ".gitignore"), "ignored.rs\n");
    await writeFile(join(root, engine, "ignored.rs"), "#![allow(warnings)]");
    const untracked = `${engine}/untracked.rs`;
    await writeFile(join(root, untracked), "#![allow(warnings)]");
    const invalid = run();
    assert.equal(invalid.status, 1, invalid.stderr);
    assert.match(invalid.stderr, /engine\/untracked\.rs:1:1 \[safety-lint-scope\]/);
    await rm(join(root, untracked));
    const valid = run();
    assert.equal(valid.status, 0, valid.stderr);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("the facade keeps modules private and names each export", () => {
  rejects(`${src}/lib.rs`, "engine-boundary", ["pub mod engine;", "pub(crate) mod r#engine;"]);
  rejects(`${src}/engine.rs`, "engine-boundary", [
    "pub(crate) mod block;",
    "use super::algorithms;",
  ]);
  rejects(facade, "engine-boundary", [
    "pub(crate) mod block;",
    "pub(crate) use self::tile::*;",
    "pub(crate) fn storage() {}",
  ]);
  accepts(
    facade,
    `pub(in crate::engine) mod block;
    pub(self) mod tile;
    pub mod thresholds;
    pub use key::RadixKey;
    pub(crate) use self::refine::{argsort, order_by_cached_indices, select_nth, sort};
    #[cfg(feature = "rayon")]
    pub(crate) use refine::parallel::sort as par_sort;
    #[cfg(feature = "trace")]
    pub use trace::{Event, partition as trace_partition};`,
  );
});

test("engine code cannot refer to adapters or import the crate root", () => {
  rejects(facade, "engine-boundary", ["use super::algorithms;"]);
  assert.equal(
    checkRustSource(`${engine}/tile.rs`, "fn f() { crate::algorithms::Adapter::<()>::run(); }")
      .length,
    1,
  );
  rejects(`${engine}/tile.rs`, "engine-boundary", [
    "use crate::algorithms::select_nth as select;",
    "use crate /* path */ :: { /* group */ r#algorithms as operations };",
    "fn f() { crate::algorithms::select_nth(); }",
    "fn f(_: crate::algorithms::Thing) {}",
    "type T = <crate::algorithms::Thing as Trait>::Assoc;",
    "fn f() { crate::engine::foo::<crate::algorithms::Thing>::bar(); }",
    "use super::super::algorithms;",
    "mod nested { use super::super::super::algorithms; }",
    "use crate as root;",
    "use crate::{self as root};",
    "use super::super::{self as root};",
    "use crate::*;",
  ]);
  accepts(
    `${engine}/tile/plan.rs`,
    `use ::std::ops;
    use super::super::key::Direct;
    use crate::engine::{Direct as Extractor, key};
    mod nested { use super::super::*; }
    // use crate::algorithms::sort;
    const NOTE: &str = "crate::algorithms::sort()";`,
  );
});

test("only the engine's top-level Workspace declaration is checked", () => {
  rejects(workspace, "engine-boundary", [
    "pub(crate) struct Workspace<T> { block: T }",
    "pub struct r#Workspace<T>(T);",
  ]);
  rejects(`${engine}/refine.rs`, "engine-boundary", [
    "pub(crate) struct Workspace<T> { block: T }",
  ]);
  const local =
    "mod nested { pub(crate) struct Workspace; impl Workspace { pub(crate) fn f() {} } }";
  accepts(`${engine}/refine.rs`, local);
  accepts(workspace, `pub(in crate::engine) struct Workspace<T> { pub(super) block: T }\n${local}`);
});

test("safety-lint exceptions can attach to a block's direct tail expression", () => {
  const path = `${engine}/block.rs`;
  for (const reason of ["reason", "r#reason"])
    accepts(
      path,
      `unsafe fn read_tail(p: *const u32) -> u32 {
        #[allow(unsafe_op_in_unsafe_fn, ${reason} = "caller guarantees readability")]
        p.read()
        // The comment does not change the tail expression.
      }`,
    );
  rejects(path, "safety-lint-scope", [
    "unsafe fn f(p: *const u32) -> u32 { #[allow(unsafe_op_in_unsafe_fn)] p.read() }",
    'fn f() { #[allow(unsafe_op_in_unsafe_fn, reason = "local")] const VALUE: u32 = 1; }',
    'fn f() { #[allow(unsafe_op_in_unsafe_fn, reason = "local")] mod nested {} }',
  ]);
});

test("safety-lint exceptions need a reason and a function or statement scope", () => {
  const path = `${engine}/block.rs`;
  rejects(path, "safety-lint-scope", [
    "#![allow(r#warnings)]",
    "#![allow(rust_2024_compatibility)]",
    "#![allow(clippy::style)]",
    "#![allow(clippy::restriction)]",
    '#[allow(/* note */ clippy::r#all, reason = "fixture")] fn f() {}',
    '#![expect(clippy::undocumented_unsafe_blocks, reason = "fixture")]',
    "#[cfg_attr(unix, cfg_attr(test, allow /* note */ (clippy::missing_safety_doc)))] unsafe fn f() {}",
    '#[allow(unsafe_op_in_unsafe_fn, reason = "fixture")] mod movement {}',
    '#[allow(clippy::undocumented_unsafe_blocks, reason = r#" "#)] fn f() {}',
    "#[expect(clippy::missing_safety_doc)] unsafe fn f() {}",
  ]);
  accepts(
    path,
    `#![cfg_attr(not(feature = "trace"), allow(dead_code, unreachable_pub))]
    #[allow(missing_docs, reason = "the variants are documented")]
    enum Event { Done }
    #[cfg_attr(unix, expect(clippy::missing_safety_doc, reason = r#"private fixture"#))]
    #[cfg(test)]
    unsafe fn fixture() {
      #[allow(clippy::undocumented_unsafe_blocks, reason = "isolated fixture")]
      let _value = unsafe { load() };
    }
    #[allow(dead_code, reason = "contains warnings and allow(clippy::all)")]
    fn f() {}
    // #![allow(warnings)]
    const NOTE: &str = "#[allow(clippy::all)]";`,
  );
});

test("Go policies enforce stdlib/engine imports, portable SIMD and unsafe.Sizeof", () => {
  const goPkg = "github.com/Yikai-Liao/tessera-order/go/tessera";
  const goEng = `${goPkg}/internal/engine`;
  const goBad = (p: string, r: string, c: string) =>
    assert.ok(checkGoSource(p, `package p\n${c}`).some((d) => d.includes(`[${r}]`)));
  const goOk = (p: string, c: string) => assert.deepEqual(checkGoSource(p, c), []);
  goBad("go/tessera/tessera.go", "go-boundary", 'import "github.com/x/y"');
  goBad("go/tessera/tessera.go", "go-boundary", 'import "./local"');
  goBad("go/tessera/internal/engine/order.go", "go-boundary", `import "${goPkg}"`);
  goBad("go/tessera/internal/engine/order_test.go", "go-boundary", `import "${goPkg}"`);
  goBad("go/tessera/internal/engine/simd.go", "go-simd", 'import "simd/archsimd"');
  goBad("go/tessera/simd_test.go", "go-simd", 'import "simd/archsimd"');
  goBad("go/tessera/keys.go", "go-unsafe", 'import "unsafe"\nvar _ = unsafe.Pointer(nil)');
  goBad("go/tessera/keys_test.go", "go-unsafe", 'import u "unsafe"\nvar _ = u.Sizeof(0)');
  goBad("go/tessera/keys.go", "go-unsafe", "//go:linkname f runtime.f\nfunc f()");
  goOk(
    "go/tessera/keys.go",
    `package tessera\nimport ("slices"; "${goEng}"; "unsafe")\n// unsafe.Pointer //go:linkname\nconst s = "unsafe.Slice"\nvar n = unsafe.Sizeof(0)\n`,
  );
  goOk("go/tessera/keys_test.go", `package t\nimport "${goPkg}"`);
  goOk("bench/go/adapters.go", `package m\nimport ("${goPkg}"; "github.com/x/y")`);
});

test("TypeScript policies enforce cycle-free runtime imports, plot isolation and bootstrap bounds", () => {
  const tsMap = (f: Record<string, string>) => checkTypeScriptGraph(new Map(Object.entries(f)));
  const tsBad = (r: string, f: Record<string, string>) =>
    assert.ok(tsMap(f).some((d) => d.includes(`[${r}]`)));
  const tsOk = (f: Record<string, string>) => assert.deepEqual(tsMap(f), []);
  tsBad("ts-cycle", { "bench/a.ts": 'import "./b.ts";', "bench/b.ts": 'export * from "./a.ts";' });
  tsBad("ts-cycle", { "bench/a.ts": 'import "./b.js";', "bench/b.ts": 'import "./a.js";' });
  tsBad("ts-cycle", {
    "bench/a.ts": 'import { b } from "./b\\u002ejs"; export const a = b;',
    "bench/b.ts": "import { a } from './a\\x2ejs'; export const b = a;",
  });
  tsBad("ts-cycle", {
    "bench/a.ts": "const b = await import(`./b\\u{2e}js`); export const a = b;",
    "bench/b.ts": 'import "./\\a\\u002ets";',
  });
  tsBad("ts-cycle", {
    "bench/a.ts": 'import "./b.js";',
    "bench/b.ts": 'import "./\\a.js";',
  });
  tsBad("ts-cycle", { "bench/a.mts": 'import "./b.mjs";', "bench/b.mts": 'import "./a.mjs";' });
  tsBad("ts-cycle", { "bench/a.cts": 'import "./b.cjs";', "bench/b.cts": 'import "./a.cjs";' });
  tsOk({
    "bench/a.ts": 'import type { B } from "./b.ts"; export const a = 1;',
    "bench/b.ts": 'import { a } from "./a.ts"; export type B = typeof a;',
  });
  tsOk({
    "bench/a.ts": 'import { b } from "./b\\u002ejs"; export const a = b;',
    "bench/b.ts":
      'import type { a } from "./a\\u002ejs"; export const b = 1; export type A = typeof a;',
  });
  tsBad("plot-boundary", { "bench/plot/curves.ts": 'import "node\\u003afs";' });
  for (const bad of [
    "node:fs",
    "fs/promises",
    "@actions/github",
    "linkedom",
    "../catalog.ts",
    "../../tools/x.ts",
    ".github/x",
  ])
    tsBad("plot-boundary", { "bench/plot/curves.ts": `import "${bad}";` });
  tsOk({
    "bench/plot/curves.ts":
      'import * as Plot from "@observablehq/plot"; import { parseHTML } from "linkedom/worker"; import measure from "string-pixel-width"; import "./theme.ts";',
    "bench/plot/theme.ts": "export const t = 1;",
    "bench/plot/curves.test.ts": 'import "node:test"; import "../catalog.ts";',
  });
  for (const script of ["ci_changes", "check-dco", "verify_dependabot", "check_pr_title"])
    for (const bad of ["@actions/github", "fs", "../../tools/index.ts", "../other.ts"])
      tsBad("bootstrap-boundary", { [`.github/scripts/${script}.ts`]: `import "${bad}";` });
  tsOk({ ".github/scripts/check-dco.ts": 'import "node:path"; import "./verify_dependabot.ts";' });
});

test("license headers, Clausecker notices and canonical symlinks are enforced", async (t) => {
  const spdx = "// SPDX-License-Identifier: BSD-2-Clause\n";
  assert.equal(checkLicenseHeader("tools/x.ts", "export const x = 1;\n").length, 1);
  assert.equal(checkLicenseHeader("tools/x.ts", `export const x = 1;\n${spdx}`).length, 1);
  assert.deepEqual(checkLicenseHeader("tools/x.ts", `#!/usr/bin/env bun\n${spdx}`), []);
  assert.equal(checkLicenseHeader("bench/x.sh", "#!/bin/sh\nset -eu\n").length, 1);
  assert.deepEqual(
    checkLicenseHeader(
      "bench/x.sh",
      "#!/bin/sh\n# SPDX-License-Identifier: BSD-2-Clause\nset -eu\n",
    ),
    [],
  );
  assert.equal(checkLicenseHeader("bench/tracking/Dockerfile", "FROM scratch\n").length, 1);
  assert.deepEqual(
    checkLicenseHeader(
      "bench/tracking/Dockerfile",
      "# SPDX-License-Identifier: BSD-2-Clause\nFROM scratch\n",
    ),
    [],
  );
  assert.equal(checkLicenseHeader("docs/.vitepress/theme/X.vue", spdx).length, 1);
  assert.deepEqual(
    checkLicenseHeader(
      "docs/.vitepress/theme/X.vue",
      "<!-- SPDX-License-Identifier: BSD-2-Clause -->\n<template />\n",
    ),
    [],
  );
  assert.equal(checkLicenseHeader("docs/.vitepress/theme/x.css", spdx).length, 1);
  assert.deepEqual(
    checkLicenseHeader(
      "docs/.vitepress/theme/x.css",
      "/* SPDX-License-Identifier: BSD-2-Clause */\nbody {}\n",
    ),
    [],
  );
  for (const block of [`${engine}/block.rs`, "go/tessera/internal/engine/block.go"]) {
    assert.equal(
      checkLicenseHeader(block, `${spdx}const s = ${JSON.stringify(CLAUSECKER_NOTICE)};`).length,
      1,
    );
    assert.equal(
      checkLicenseHeader(
        block,
        `${spdx}// Copyright (c) 2025, 2026 Robert Clausecker <clausecker@zib.de>\n`,
      ).length,
      1,
    );
    assert.deepEqual(checkLicenseHeader(block, `${spdx}// ${CLAUSECKER_NOTICE}\n`), []);
  }
  const root = await mkdtemp(join(tmpdir(), "tessera-symlinks-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  assert.equal((await checkSymlinks(root)).length, 4);
  await seedCanonicalLinks(root);
  assert.deepEqual(await checkSymlinks(root), []);
  await rm(join(root, "go/AGENTS.md"));
  assert.equal((await checkSymlinks(root)).length, 1);
  await rm(join(root, "go/CLAUDE.md"));
  assert.equal((await checkSymlinks(root)).length, 1);
  await writeFile(join(root, "go/AGENTS.md"), "placeholder\n");
  await symlink("AGENTS.md", join(root, "go/CLAUDE.md"));
  assert.deepEqual(await checkSymlinks(root), []);
  await rm(join(root, "CLAUDE.md"));
  await writeFile(join(root, "CLAUDE.md"), "regular file");
  assert.equal((await checkSymlinks(root)).length, 1);
  await rm(join(root, "CLAUDE.md"));
  await symlink("README.md", join(root, "CLAUDE.md"));
  assert.equal((await checkSymlinks(root)).length, 1);
});
