// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  readTagNotes,
  tagNotes,
  verifyPythonRelease,
  verifyRelease,
  verifyRustRelease,
} from "./release.ts";

const header = "object 0123\ntype commit\ntag rust/v0.2.0\ntagger A <a@b> 0 +0000\n\n";
const notes = "## Additions\n\n- `argsort` ([#225](https://example.test/225))\n";

test("Rust releases require a matching tag and a publishable crate", async (t) => {
  const root = mkdtempSync(join(tmpdir(), "tessera-rust-release-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  mkdirSync(join(root, "rust/tessera-order"), { recursive: true });
  const manifest = join(root, "rust/tessera-order/Cargo.toml");
  writeFileSync(manifest, '[package]\nversion = "0.2.0"\n');
  const expected = { tag: "rust/v0.2.0", state: "verified" };
  assert.deepEqual(await verifyRustRelease(expected.tag, root), expected);
  assert.deepEqual(await verifyRelease(expected.tag, root), expected);
  for (const tag of ["rust/v0.3.0", "python/v0.2.0", "v0.2.0"])
    await assert.rejects(verifyRustRelease(tag, root), /Rust tag\/package version mismatch/);
  writeFileSync(manifest, '[package]\nversion = "0.2.0"\npublish = false\n');
  await assert.rejects(verifyRustRelease(expected.tag, root), /unpublished/);
  for (const tag of ["cpp/v0.2.0", "v0.2.0", "python/0.2.0", ""])
    await assert.rejects(
      verifyRelease(tag, root),
      /Unsupported release tag.*rust\/v.*go\/tessera\/v.*python\/v/,
    );
});

test("Rust releases with --commit verify the tagged commit snapshot", async (t) => {
  const root = mkdtempSync(join(tmpdir(), "tessera-rust-release-commit-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const git = (...args: string[]) =>
    execFileSync(
      "git",
      [
        "-c",
        "user.name=A",
        "-c",
        "user.email=a@b",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "tag.gpgSign=false",
        ...args,
      ],
      { cwd: root, encoding: "utf8" },
    ).trim();
  git("init", "-q");
  mkdirSync(join(root, "rust/tessera-order"), { recursive: true });
  const manifest = join(root, "rust/tessera-order/Cargo.toml");
  writeFileSync(manifest, '[package]\nversion = "0.2.0"\n');
  git("add", ".");
  git("commit", "-q", "-m", "v0.2.0");
  const releaseSha = git("rev-parse", "HEAD");

  // (3) Missing tag when --commit is provided.
  await assert.rejects(
    verifyRustRelease("rust/v0.2.0", root, releaseSha),
    /Rust release tag rust\/v0\.2\.0 not found/,
  );
  await assert.rejects(
    verifyRelease("rust/v0.2.0", root, { commit: releaseSha }),
    /Rust release tag rust\/v0\.2\.0 not found/,
  );

  // (1) Matching tag + --commit succeeds.
  git("tag", "-a", "rust/v0.2.0", "--cleanup=whitespace", "-m", "## Release\n");
  const expected = { tag: "rust/v0.2.0", state: "verified" };
  assert.deepEqual(await verifyRustRelease("rust/v0.2.0", root, releaseSha), expected);
  assert.deepEqual(await verifyRelease("rust/v0.2.0", root, { commit: releaseSha }), expected);

  // (2) Mismatched or unknown --commit fails.
  writeFileSync(manifest, '[package]\nversion = "0.2.1"\n');
  git("add", ".");
  git("commit", "-q", "-m", "v0.2.1");
  const laterSha = git("rev-parse", "HEAD");
  await assert.rejects(
    verifyRustRelease("rust/v0.2.0", root, laterSha),
    /does not point at the commit being published/,
  );
  await assert.rejects(
    verifyRelease("rust/v0.2.0", root, { commit: laterSha }),
    /does not point at the commit being published/,
  );
  await assert.rejects(
    verifyRelease("rust/v0.2.0", root, { commit: "deadbeef" }),
    /does not point at the commit being published/,
  );

  // (4) Tag snapshot wins over mutated working tree and later commits.
  writeFileSync(manifest, '[package]\nversion = "9.9.9"\npublish = false\n');
  assert.deepEqual(await verifyRustRelease("rust/v0.2.0", root, releaseSha), expected);
  assert.deepEqual(await verifyRelease("rust/v0.2.0", root, { commit: releaseSha }), expected);

  // Conversely, an unpublished or mismatched manifest in the tagged snapshot is rejected
  // even if the working tree has a valid manifest.
  writeFileSync(manifest, '[package]\nversion = "0.3.0"\npublish = false\n');
  git("add", ".");
  git("commit", "-q", "-m", "unpublished");
  const unpublishedSha = git("rev-parse", "HEAD");
  git("tag", "-a", "rust/v0.3.0", "--cleanup=whitespace", "-m", "## Release\n");
  writeFileSync(manifest, '[package]\nversion = "0.3.0"\n');
  await assert.rejects(
    verifyRelease("rust/v0.3.0", root, { commit: unpublishedSha }),
    /unpublished/,
  );
});

test("Python releases align package, adapter and embedded Rust core with the published Rust tag", async (t) => {
  const root = mkdtempSync(join(tmpdir(), "tessera-python-release-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const git = (...args: string[]) =>
    execFileSync(
      "git",
      [
        "-c",
        "user.name=A",
        "-c",
        "user.email=a@b",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "tag.gpgSign=false",
        ...args,
      ],
      { cwd: root, encoding: "utf8" },
    ).trim();
  const commitAndTag = (tag: string, message = tag) => {
    git("add", "-A");
    git("commit", "-q", "--allow-empty", "-m", message);
    git("tag", "-f", "-a", tag, "--cleanup=whitespace", "-m", "## Release\n");
    return git("rev-parse", "HEAD");
  };
  git("init", "-q");
  mkdirSync(join(root, "rust/tessera-order/src"), { recursive: true });
  mkdirSync(join(root, "python"));
  const coreManifest = join(root, "rust/tessera-order/Cargo.toml");
  const coreSource = join(root, "rust/tessera-order/src/lib.rs");
  const pyproject = join(root, "python/pyproject.toml");
  const adapter = join(root, "python/Cargo.toml");
  const validCore = '[package]\nversion = "0.2.0"\n';
  const validCoreSource = "pub fn core() {}\n";
  const validAdapter =
    '[package]\nversion = "0.2.0"\npublish = false\n[dependencies]\ntessera-order = { path = "../rust/tessera-order" }\n';
  writeFileSync(coreManifest, validCore);
  writeFileSync(coreSource, validCoreSource);
  writeFileSync(adapter, validAdapter);
  writeFileSync(pyproject, '[project]\nversion = "0.2.0"\n');
  git("add", ".");
  git("commit", "-q", "-m", "initial");
  await assert.rejects(
    verifyPythonRelease("python/v0.2.0", root),
    /Python release tag .* not found/,
  );
  git("tag", "-a", "python/v0.2.0", "--cleanup=whitespace", "-m", "## Release\n");
  await assert.rejects(verifyPythonRelease("python/v0.2.0", root), /Published Rust release tag/);
  git("tag", "rust/v0.2.0");
  // Adapter-only changes stay valid for synchronized and .postN releases.
  writeFileSync(join(root, "python/note.txt"), "adapter fix\n");
  for (const version of ["0.2.0", "0.2.0.post1", "0.2.0.post12"]) {
    writeFileSync(pyproject, `[project]\nversion = "${version}"\n`);
    const tag = `python/v${version}`;
    const sha = commitAndTag(tag);
    const expected = {
      tag,
      version,
      coreVersion: "0.2.0",
      coreTag: "rust/v0.2.0",
      state: "verified",
    };
    assert.deepEqual(await verifyPythonRelease(tag, root, { commit: sha }), expected);
    assert.deepEqual(await verifyRelease(tag, root, { commit: sha }), expected);
  }
  const post1Sha = git("rev-parse", "refs/tags/python/v0.2.0.post1^{commit}");
  const post12Sha = git("rev-parse", "refs/tags/python/v0.2.0.post12^{commit}");
  await assert.rejects(
    verifyPythonRelease("python/v0.2.0.post1", root, { commit: post12Sha }),
    /does not point at/,
  );

  // Verification reads the tagged snapshot, ignoring mutated/dirty working-tree files and later commits.
  writeFileSync(pyproject, '[project]\nversion = "9.9.9"\n');
  writeFileSync(adapter, '[package]\nversion = "9.9.9"\npublish = true\n');
  writeFileSync(coreManifest, '[package]\nversion = "9.9.9"\n');
  writeFileSync(coreSource, "pub fn mutated_working_tree() {}\n");
  writeFileSync(join(root, "rust/tessera-order/src/extra.rs"), "// untracked\n");
  const expectedPost1 = {
    tag: "python/v0.2.0.post1",
    version: "0.2.0.post1",
    coreVersion: "0.2.0",
    coreTag: "rust/v0.2.0",
    state: "verified",
  };
  assert.deepEqual(
    await verifyPythonRelease("python/v0.2.0.post1", root, { commit: post1Sha }),
    expectedPost1,
  );
  // Restore clean files before tagging invalid snapshots.
  rmSync(join(root, "rust/tessera-order/src/extra.rs"));
  writeFileSync(coreManifest, validCore);
  writeFileSync(coreSource, validCoreSource);
  writeFileSync(adapter, validAdapter);
  writeFileSync(pyproject, '[project]\nversion = "0.2.0.post1"\n');

  const published = async (entry: string) =>
    verifyRelease("python/v0.2.0.post1", root, {
      checkPublished: true,
      fetchIndex: async () => entry,
    });
  assert.deepEqual(
    await published('{"vers":"0.1.0","yanked":false}\n{"vers":"0.2.0","yanked":false}\n'),
    expectedPost1,
  );
  for (const entry of ['{"vers":"0.1.0"}\n', '{"vers":"0.2.0","yanked":true}\n'])
    await assert.rejects(published(entry), /not published/);
  await assert.rejects(
    verifyRelease("python/v0.2.0.post1", root, {
      checkPublished: true,
      fetchIndex: async () => {
        throw new Error("network unavailable");
      },
    }),
    /network unavailable/,
  );
  for (const version of [
    "0.3.0",
    "0.3.0.post1",
    "0.2.01",
    "0.2.0.post0",
    "0.2.0.post01",
    "0.2.0.post-1",
    "0.2.0.post1.dev1",
    "0.2.0.post1+local",
  ]) {
    writeFileSync(pyproject, `[project]\nversion = "${version}"\n`);
    const tag = `python/v${version}`;
    commitAndTag(tag);
    await assert.rejects(verifyPythonRelease(tag, root), /Python project version must be/);
  }
  writeFileSync(pyproject, '[project]\nversion = "0.2.0"\n');
  commitAndTag("python/v0.3.0", "mismatched tag");
  commitAndTag("python/v0.2.0.post2", "mismatched post tag");
  for (const tag of ["python/v0.3.0", "python/v0.2.0.post2", "rust/v0.2.0", "v0.2.0"])
    await assert.rejects(verifyPythonRelease(tag, root), /Python tag\/project version mismatch/);
  for (const metadata of [
    'version = "0.3.0"\npublish = false',
    'version = "0.2.0.post1"\npublish = false',
    'version = "0.2.0"\npublish = true',
    'version = "0.2.0"',
  ]) {
    writeFileSync(
      adapter,
      `[package]\n${metadata}\n[dependencies]\ntessera-order = { path = "../rust/tessera-order" }\n`,
    );
    commitAndTag("python/v0.2.0", `bad adapter ${metadata}`);
    await assert.rejects(
      verifyPythonRelease("python/v0.2.0", root),
      /Python Cargo package.version/,
    );
  }
  writeFileSync(
    adapter,
    '[package]\nversion = "0.2.0"\npublish = false\n[dependencies]\ntessera-order = "0.2.0"\n',
  );
  commitAndTag("python/v0.2.0", "registry dep");
  await assert.rejects(
    verifyPythonRelease("python/v0.2.0", root),
    /must point to \.\.\/rust\/tessera-order/,
  );
  writeFileSync(adapter, validAdapter);
  writeFileSync(pyproject, '[project]\nversion = "0.2.0.post3"\n');
  // Unreleased Rust edits inside the tagged snapshot must block a .postN release,
  // even after the working tree is reverted to match rust/v0.2.0.
  writeFileSync(coreSource, "pub fn core() { let _ = 1; }\n");
  commitAndTag("python/v0.2.0.post3", "unreleased core edit");
  writeFileSync(coreSource, validCoreSource);
  await assert.rejects(
    verifyPythonRelease("python/v0.2.0.post3", root),
    /differs from published tag rust\/v0\.2\.0/,
  );
  // The earlier valid tag still verifies even though HEAD has the unreleased core edit.
  assert.deepEqual(
    await verifyPythonRelease("python/v0.2.0.post1", root, { commit: post1Sha }),
    expectedPost1,
  );
});

test("tag notes drop the header and every git signature format", () => {
  assert.equal(tagNotes(`${header}${notes}`), notes);
  for (const kind of ["PGP SIGNATURE", "PGP MESSAGE", "SSH SIGNATURE", "SIGNED MESSAGE"])
    assert.equal(
      tagNotes(`${header}${notes}-----BEGIN ${kind}-----\nabc\n-----END ${kind}-----\n`),
      notes,
      kind,
    );
});

test("tag notes keep quoted markers and leading indentation", () => {
  const quoted = `${notes}\n\`\`\`\n-----BEGIN SSH SIGNATURE-----\n\`\`\`\n\n## Fixes\n\n- two\n`;
  const signature = "-----BEGIN SSH SIGNATURE-----\nabc\n-----END SSH SIGNATURE-----\n";
  assert.equal(tagNotes(`${header}${quoted}`), quoted);
  assert.equal(tagNotes(`${header}${quoted}${signature}`), quoted);
  const indented = "    cargo add tessera-order\n\n## Additions\n";
  assert.equal(tagNotes(`${header}${indented}`), indented);
});

test("tag notes reject empty messages and messages that lost every # line", () => {
  assert.throws(() => tagNotes(`${header}\n  \n`), /empty/);
  assert.throws(() => tagNotes("object 0123\ntype commit\n"), /empty/);
  assert.throws(() => tagNotes(`${header}- one\n`), /no line starting with #/);
  const crlf = "~~~sh\r\necho ready\r\n~~~\r\n\r\n## Fixes\r\n";
  assert.equal(tagNotes(`${header}${crlf}`), `${crlf.trimEnd()}\n`);
  const span = "```cargo add tessera-order```\n\n## Fixes\n";
  assert.equal(tagNotes(`${header}${span}`), span);
});

test("release notes come only from an annotated tag at the published commit", () => {
  const root = mkdtempSync(join(tmpdir(), "tessera-release-"));
  try {
    const git = (...args: string[]) =>
      execFileSync(
        "git",
        [
          "-c",
          "user.name=A",
          "-c",
          "user.email=a@b",
          "-c",
          "commit.gpgSign=false",
          "-c",
          "tag.gpgSign=false",
          ...args,
        ],
        { cwd: root, encoding: "utf8" },
      ).trim();
    git("init", "-q");
    git("commit", "-q", "--allow-empty", "-m", "first");
    const first = git("rev-parse", "HEAD");
    writeFileSync(join(root, "notes.md"), "## Additions\n\n- one\n");
    git("tag", "-a", "rust/v9.0.0", "--cleanup=whitespace", "-F", "notes.md");
    git("tag", "-a", "rust/v9.0.2", "-F", "notes.md");
    git("tag", "rust/v9.0.1");
    git("commit", "-q", "--allow-empty", "-m", "second");
    assert.equal(readTagNotes("rust/v9.0.0", root, first), "## Additions\n\n- one\n");
    assert.throws(() => readTagNotes("rust/v9.0.0", root, "HEAD"), /does not point at/);
    assert.throws(() => readTagNotes("rust/v9.0.1", root), /not an annotated tag/);
    // Git's default cleanup strips headings as comments.
    assert.throws(() => readTagNotes("rust/v9.0.2", root), /no line starting with #/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("Go release workflow retries the exact proxy version and reuses matching notes", () => {
  const directory = mkdtempSync(join(tmpdir(), "tessera-go-release-"));
  try {
    const workflow = readFileSync(new URL("../workflows/go-release.yml", import.meta.url), "utf8");
    const step = (name: string) => {
      const section = workflow.split(`      - name: ${name}\n`)[1].split("\n      - ")[0];
      return section
        .split("        run: |\n")[1]
        .split("\n")
        .filter((line) => line.startsWith("          "))
        .map((line) => line.slice(10))
        .join("\n");
    };
    const log = join(directory, "calls");
    const executable = (name: string, source: string) =>
      writeFileSync(join(directory, name), "#!/bin/sh\n" + source, { mode: 0o755 });
    executable(
      "gh",
      `printf '%s\\n' "$*" >> "$CALLS"
case "$2" in
view)
  [ "$EXISTING" = yes ] || exit 1
  printf '{"tagName":"go/tessera/v0.1.0","body":"%s","isDraft":false,"isPrerelease":%s}\\n' "$NOTES" "\${IS_PRERELEASE:-false}";;
create) exit 0;;
*) exit 1;;
esac`,
    );
    executable(
      "go",
      `printf '%s\\n' "$*" >> "$CALLS"
case "$1" in
test)
  if [ ! -e tried ]; then touch tried; exit 1; fi
  grep -q "^require $MODULE $PROXY_VERSION$" go.mod || exit 1
  test -f consumer_test.go;;
esac`,
    );
    executable("sleep", "exit 0");
    const module = "github.com/Yikai-Liao/tessera-order/go/tessera";
    writeFileSync(
      join(directory, "go-release.json"),
      JSON.stringify({ module, version: "v0.1.0" }),
    );
    writeFileSync(join(directory, "release-notes.md"), "## Release\n");
    const bash = (name: string, extra: Record<string, string>) =>
      execFileSync("bash", ["-ec", step(name)], {
        env: {
          ...process.env,
          PATH: `${directory}:${process.env.PATH}`,
          RUNNER_TEMP: directory,
          RELEASE_TAG: "go/tessera/v0.1.0",
          MODULE: module,
          PROXY_VERSION: "v0.1.0",
          CALLS: log,
          NOTES: "## Release",
          ...extra,
        },
        stdio: ["ignore", "pipe", "pipe"],
      });
    const publish = "Publish or verify the GitHub release";
    bash(publish, { EXISTING: "no" });
    bash(publish, { EXISTING: "yes" });
    assert.throws(() => bash(publish, { EXISTING: "yes", NOTES: "## Wrong" }));
    assert.throws(() => bash(publish, { EXISTING: "yes", IS_PRERELEASE: "true" }));
    bash("Request indexing and verify the public module", {});
    const calls = readFileSync(log, "utf8");
    assert.equal(calls.match(/release create/g)?.length, 1);
    assert.equal(calls.match(/test -mod=mod/g)?.length, 2);
    assert.ok(
      readFileSync(join(directory, "go-release-consumer/go.mod"), "utf8").includes(
        `require ${module} v0.1.0`,
      ),
    );
    rmSync(join(directory, "go-release-consumer"), { recursive: true });
    assert.throws(() =>
      bash("Request indexing and verify the public module", { PROXY_VERSION: "v1.0.0" }),
    );
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
