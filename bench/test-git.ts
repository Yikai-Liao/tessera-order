// SPDX-License-Identifier: BSD-2-Clause

import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import type { TestContext } from "node:test";
import { command } from "./process.ts";

const GIT_IDENTITY = [
  "-c",
  "user.name=Test",
  "-c",
  "user.email=test@example.org",
  "-c",
  "commit.gpgsign=false",
  "-c",
  "core.hooksPath=/dev/null",
];

/** Create a temporary directory registered for cleanup after the enclosing test. */
export async function createTempDir(t: Pick<TestContext, "after">, prefix = "tessera-test-") {
  const directory = await mkdtemp(join(tmpdir(), prefix));
  t.after(() => rm(directory, { recursive: true, force: true }));
  return directory;
}

/** Initialize an isolated temporary Git repository with deterministic test identity. */
export async function createTempGitRepo(
  t: Pick<TestContext, "after">,
  files: Record<string, string> = {},
) {
  const root = await createTempDir(t, "tessera-git-");
  const git = (...args: string[]) =>
    command("git", [...GIT_IDENTITY, ...args], { cwd: root, capture: true });
  await git("init", "-q");
  const write = async (entries: Record<string, string>) => {
    for (const [path, content] of Object.entries(entries)) {
      const full = join(root, path);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content);
    }
  };
  const commit = async (message = "fixture") => {
    await git("add", "-A");
    await git("commit", "-qm", message);
    return git("rev-parse", "HEAD");
  };
  if (Object.keys(files).length) {
    await write(files);
    await commit();
  }
  return { root, git, write, commit };
}
