// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { lstat, mkdir, readdir, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { command } from "./process.ts";
import { createTempDir, createTempGitRepo } from "./test-git.ts";
import {
  ALIGNMENT_RUSTFLAGS,
  benchmarkEnvironment,
  buildArtifact,
  buildBenchmark,
  copyLibraryRevision,
  copySnapshot,
  nameLibraryPackage,
  sourceHash,
  withWorkspace,
} from "./workspace.ts";

test("snapshots preserve dirty sources and clean up failures", async (t) => {
  const { root, git } = await createTempGitRepo(
    t,
    Object.fromEntries(
      [
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "bench/catalog.toml",
        "bench/plans/continuous.toml",
        "rust/tessera-order/src/lib.rs",
        "bench/rust/src/lib.rs",
      ].map((path) => [path, "original\n"]),
    ),
  );
  await writeFile(join(root, "rust/tessera-order/src/lib.rs"), "modified\n");
  await writeFile(join(root, "rust/tessera-order/src/new.rs"), "untracked\n");
  await writeFile(join(root, "bench/plans/continuous.toml"), "dirty plan\n");
  const crate = join(root, "rust/tessera-order");
  await symlink("new.rs", join(crate, "src/relative.rs"));
  await symlink(join(crate, "src/new.rs"), join(crate, "src/absolute.rs"));
  await symlink("src", join(crate, "linked-directory"), "dir");
  const before = await git("status", "--porcelain");
  let directory = "";
  await assert.rejects(
    withWorkspace(root, async (workspace) => {
      directory = workspace.directory;
      assert.equal(
        workspace.target,
        process.env.TESSERA_BENCH_TARGET_DIR
          ? resolve(root, process.env.TESSERA_BENCH_TARGET_DIR)
          : join(root, "target/tessera-bench"),
      );
      for (const [path, expected] of [
        ["rust/tessera-order/src/lib.rs", "modified\n"],
        ["rust/tessera-order/src/new.rs", "untracked\n"],
        ["bench/plans/continuous.toml", "dirty plan\n"],
      ])
        assert.equal(await readFile(join(workspace.tree, path), "utf8"), expected);
      const snapshot = join(workspace.tree, "rust/tessera-order");
      const hash = await sourceHash(snapshot);
      await writeFile(join(crate, "src/new.rs"), "changed after snapshot\n");
      for (const name of ["src/relative.rs", "src/absolute.rs", "linked-directory/new.rs"]) {
        assert.equal(await readFile(join(snapshot, name), "utf8"), "untracked\n");
        assert.equal((await lstat(join(snapshot, name))).isSymbolicLink(), false);
      }
      assert.equal(await sourceHash(snapshot), hash);
      throw new Error("operation failed");
    }),
    /operation failed/,
  );
  await assert.rejects(readFile(join(directory, "tree/.git")), { code: "ENOENT" });
  assert.equal(await git("status", "--porcelain"), before);
  const cached = join(root, "../", `target-${process.pid}`);
  const previous = process.env.TESSERA_BENCH_TARGET_DIR;
  try {
    process.env.TESSERA_BENCH_TARGET_DIR = cached;
    await withWorkspace(root, async (workspace) => {
      assert.equal(workspace.target, cached);
      await mkdir(cached, { recursive: true });
      await writeFile(join(cached, "dependency"), "cached");
    });
    assert.equal(await readFile(join(cached, "dependency"), "utf8"), "cached");
  } finally {
    if (previous === undefined) delete process.env.TESSERA_BENCH_TARGET_DIR;
    else process.env.TESSERA_BENCH_TARGET_DIR = previous;
    await rm(cached, { recursive: true, force: true });
  }
  const escaping = join(crate, "src/escaping.rs");
  await symlink(process.execPath, escaping);
  await assert.rejects(
    withWorkspace(root, async () => assert.fail("Escaping input reached the build")),
    /Snapshot link escapes repository/,
  );
  await rm(escaping);
  assert.equal((await git("worktree", "list", "--porcelain")).split("worktree ").length, 2);
});

test("baseline links resolve in their own revision without replacing the harness", async (t) => {
  const { root, write, commit } = await createTempGitRepo(t);
  await mkdir(join(root, "rust/tessera-order/src"), { recursive: true });
  await write({
    "shared.rs": "old implementation",
    "Cargo.lock": "old lockfile",
    "bench/rust/harness.rs": "old harness",
  });
  await symlink("../../../shared.rs", join(root, "rust/tessera-order/src/shared.rs"));
  await commit("baseline");
  await write({
    "shared.rs": "new implementation",
    "Cargo.lock": "current lockfile",
    "bench/rust/harness.rs": "current harness",
  });
  await commit("current");
  const directory = await createTempDir(t, "tessera-revision-");
  const tree = join(directory, "current-tree");
  await copySnapshot(root, tree, root);
  const crate = join(tree, "rust/tessera-order");
  assert.equal(await readFile(join(crate, "src/shared.rs"), "utf8"), "new implementation");
  await rm(crate, { recursive: true });
  await copyLibraryRevision(root, "HEAD~1", crate);
  assert.equal(await readFile(join(crate, "src/shared.rs"), "utf8"), "old implementation");
  assert.equal((await lstat(join(crate, "src/shared.rs"))).isSymbolicLink(), false);
  assert.equal(await readFile(join(tree, "Cargo.lock"), "utf8"), "current lockfile");
  assert.equal(await readFile(join(tree, "bench/rust/harness.rs"), "utf8"), "current harness");
  assert.deepEqual(await readdir(join(tree, "rust")), ["tessera-order"]);
  await assert.rejects(copyLibraryRevision(root, "missing-revision", join(tree, "rust/missing")));
  assert.deepEqual(await readdir(join(tree, "rust")), ["tessera-order"]);
});

test("snapshot boundaries reject escapes and cycles", async (t) => {
  const directory = await createTempDir(t, "tessera-links-");
  const root = join(directory, "source");
  await mkdir(root);
  await writeFile(join(directory, "outside"), "outside");
  const link = join(root, "link");
  for (const target of ["../outside", join(directory, "outside"), "."]) {
    await symlink(target, link);
    await assert.rejects(
      copySnapshot(root, join(directory, "copy"), root),
      target === "." ? /directory cycle/ : /escapes repository/,
    );
    await rm(link);
  }
});

test("Cargo artifacts retain paths and build provenance", async (t) => {
  const directory = await createTempDir(t, "tessera-artifact-");
  const provenance = {
    rustc: "configured compiler",
    cargo_encoded_rustflags: "--cfg\u001fconfigured",
    target: "configured-target",
    profile: "release",
    opt_level: "3",
    debug: "false",
    features: [],
  };
  await writeFile(join(directory, "provenance.json"), JSON.stringify(provenance));
  for (const [name, executable] of [
    ["compare", "/target/configured-target/release/compare"],
    ["smoke", "C:\\target\\configured-target\\release\\deps\\smoke.exe"],
  ]) {
    for (const library_features of [[], ["rayon"]]) {
      const messages = [
        { reason: "compiler-artifact", target: { name: "dependency" }, executable: "/unrelated" },
        { reason: "build-script-executed", package_id: "measured", out_dir: directory },
        { reason: "compiler-artifact", package_id: "measured", target: { name }, executable },
        {
          reason: "compiler-artifact",
          package_id: "library",
          target: { name: "tessera_order", kind: ["lib"] },
          features: library_features,
        },
      ];
      const output = messages.map((message) => JSON.stringify(message)).join("\n");
      assert.deepEqual(await buildArtifact(output, name), {
        executable,
        provenance: { ...provenance, library_features },
      });
      const revision = {
        revisions: {
          libraries: { "tessera-order": library_features, "revision-baseline": ["rayon"] },
        },
      };
      await writeFile(
        join(directory, "provenance.json"),
        JSON.stringify({ ...provenance, ...revision }),
      );
      await assert.rejects(buildArtifact(output, name), /features differ/);
      const clone = {
        reason: "compiler-artifact",
        target: { name: "revision_baseline", kind: ["lib"] },
        features: ["rayon"],
      };
      const linked = `${output}\n${JSON.stringify(clone)}`;
      assert.deepEqual(
        (await buildArtifact(linked, name)).provenance.revisions,
        revision.revisions,
      );
      clone.features = [];
      await assert.rejects(
        buildArtifact(`${output}\n${JSON.stringify(clone)}`, name),
        /features differ/,
      );
      await writeFile(join(directory, "provenance.json"), JSON.stringify(provenance));
      await assert.rejects(buildArtifact("", name), /Expected one/);
      await assert.rejects(
        buildArtifact(JSON.stringify(messages[2]), name),
        /Missing .* provenance/,
      );
      for (const artifact of [messages[2], messages[3]])
        await assert.rejects(
          buildArtifact(`${output}\n${JSON.stringify(artifact)}`, name),
          /Expected one/,
        );
      await assert.rejects(
        buildArtifact(
          messages
            .slice(0, 3)
            .map((message) => JSON.stringify(message))
            .join("\n"),
          name,
        ),
        /Expected one Tessera library artifact/,
      );
    }
  }
});

// Real Cargo probe builds; a cold CI runner has needed more than the suite's 30 s default.
test("Cargo resolves configured flags before a single aligned benchmark build", {
  timeout: 120_000,
}, async (t) => {
  const directory = await createTempDir(t, "tessera-flags-test-");
  const tree = join(directory, "tree");
  await mkdir(join(tree, ".cargo"), { recursive: true });
  const config = join(tree, ".cargo/config.toml");
  const env = { RUSTFLAGS: undefined, CARGO_ENCODED_RUSTFLAGS: undefined };
  // Environment deletion is handled by command(); no ambient flags may alter this fixture.
  for (const configured of [
    '[build]\nrustflags = ["--cfg", "from_build"]\n',
    '[target.\'cfg(all())\']\nrustflags = ["--cfg", "from_target"]\n',
  ]) {
    await writeFile(config, configured);
    const resolved = await benchmarkEnvironment(tree, { env });
    assert.equal(
      resolved.CARGO_ENCODED_RUSTFLAGS,
      [
        ...ALIGNMENT_RUSTFLAGS,
        "--cfg",
        configured.includes("from_target") ? "from_target" : "from_build",
      ].join("\x1f"),
    );
  }
  const host = (await command("rustc", ["-vV"], { cwd: tree, capture: true })).match(
    /^host: (.+)$/m,
  )![1];
  await writeFile(
    config,
    `[build]\ntarget = "${host}"\n[target.${host}]\nrustflags = ["--cfg", "from_triple"]\n`,
  );
  for (const targetTriple of [undefined, host]) {
    const resolved = await benchmarkEnvironment(tree, { env, targetTriple });
    assert.equal(
      resolved.CARGO_ENCODED_RUSTFLAGS,
      [...ALIGNMENT_RUSTFLAGS, "--cfg", "from_triple"].join("\x1f"),
    );
  }
  for (const explicit of [
    { RUSTFLAGS: "--cfg from_env" },
    { CARGO_ENCODED_RUSTFLAGS: "--cfg\x1ffrom_encoded" },
    { CARGO_ENCODED_RUSTFLAGS: "" },
    { CARGO_ENCODED_RUSTFLAGS: '--cfg\x1flabel="two words"' },
  ]) {
    const resolved = await benchmarkEnvironment(tree, { env: { ...env, ...explicit } });
    const configured = explicit.CARGO_ENCODED_RUSTFLAGS ?? "--cfg\x1ffrom_env";
    assert.equal(
      resolved.CARGO_ENCODED_RUSTFLAGS,
      [...ALIGNMENT_RUSTFLAGS, ...(configured ? [configured] : [])].join("\x1f"),
    );
    assert.deepEqual(await benchmarkEnvironment(tree, { env: resolved }), resolved);
  }
  assert.deepEqual(await readdir(directory), ["tree"]);
});

test("shared-cache builds return private pairs across subsequent and concurrent builds", {
  skip: process.platform === "win32",
}, async (t) => {
  const directory = await createTempDir(t, "tessera-cache-build-");
  const bin = join(directory, "bin");
  const target = join(directory, "target");
  const trees = [join(directory, "a"), join(directory, "b")];
  for (const path of [bin, ...trees]) await mkdir(path);
  await writeFile(
    join(bin, "cargo"),
    `#!${process.execPath}
// SPDX-License-Identifier: BSD-2-Clause
const fs = require("node:fs");
const path = require("node:path");
const args = process.argv.slice(2);
const target = args[args.indexOf("--target-dir") + 1];
const directory = path.join(target, "release");
fs.mkdirSync(directory, { recursive: true });
for (const name of ["compare", "memory"])
  fs.writeFileSync(path.join(directory, name), process.cwd());
fs.writeFileSync(path.join(directory, "provenance.json"), JSON.stringify({ rustc: process.cwd() }));
for (const message of [
  { reason: "compiler-artifact", package_id: "benchmark", target: { name: "compare" }, executable: path.join(directory, "compare") },
  { reason: "build-script-executed", package_id: "benchmark", out_dir: directory },
  { reason: "compiler-artifact", target: { name: "tessera_order", kind: ["lib"] }, features: [] },
]) console.log(JSON.stringify(message));
`,
    { mode: 0o755 },
  );
  const build = (tree: string) =>
    buildBenchmark(tree, target, "compare", [], {
      env: { PATH: [bin, process.env.PATH].join(":"), CARGO_ENCODED_RUSTFLAGS: "" },
    });
  // B runs after A's Cargo command but before A's caller retains its workers.
  const first = await build(trees[0]);
  await build(trees[1]);
  assert.equal(await readFile(first.executable, "utf8"), trees[0]);
  assert.equal(await readFile(join(first.executable, "..", "memory"), "utf8"), trees[0]);
  const builds = await Promise.all(trees.map(build));
  for (const [index, result] of builds.entries()) {
    assert.equal(await readFile(result.executable, "utf8"), trees[index]);
    assert.equal(await readFile(join(result.executable, "..", "memory"), "utf8"), trees[index]);
    assert.equal(result.provenance.rustc, trees[index]);
  }
});

test("library copies take the locked package version", async (t) => {
  const tree = await createTempDir(t, "tessera-lock-");
  const library = join(tree, "library");
  await mkdir(library);
  await writeFile(
    join(tree, "Cargo.lock"),
    'version = 4\n\n[[package]]\nname = "tessera-order"\nversion = "0.2.0"\n',
  );
  await writeFile(
    join(library, "Cargo.toml"),
    '[package]\nname = "tessera-order"\nversion = "0.1.0"\nedition = "2024"\n',
  );
  await nameLibraryPackage(library, tree);
  const text = await readFile(join(library, "Cargo.toml"), "utf8");
  assert.match(text, /name = "tessera-order"/);
  assert.match(text, /version = "0\.2\.0"/);
  assert.match(text, /edition = "2024"/);
  // A matching manifest is left byte-identical, keeping its source hash.
  const current = '[package]\nname = "tessera-order"\nversion = "0.2.0" # kept\n';
  await writeFile(join(library, "Cargo.toml"), current);
  await nameLibraryPackage(library, tree);
  assert.equal(await readFile(join(library, "Cargo.toml"), "utf8"), current);
});
