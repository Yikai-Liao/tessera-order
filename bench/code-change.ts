// SPDX-License-Identifier: BSD-2-Clause

import { lstat, mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { diffLines } from "diff";
import { command } from "./process.ts";
import { markdownTable } from "./summary.ts";
import { copyLibraryRevision, copySnapshot, resolveCommit } from "./workspace.ts";

export interface CodeChange {
  baseHash: string;
  hash: string | null;
  baseline: number;
  current: number;
  added: number;
  removed: number;
  files: { path: string; baseline: number; current: number; added: number; removed: number }[];
}

const LIBRARY = "rust/tessera-order";
const SOURCE_DIR = `${LIBRARY}/src/`;
const ENGINE_ROOT = `${SOURCE_DIR}engine/mod.rs`;
// Every module under engine/ counts except figure instrumentation (trace) and the module root.
const ENGINE = /^rust\/tessera-order\/src\/(engine\/(?!mod\.rs$|trace(?:\.rs$|\/)).*\.rs$)/;
// These module roots declare children in scope but do not contribute lines.
const MODULE_ROOT = /^rust\/tessera-order\/src\/(lib\.rs|engine\/mod\.rs)$/;

/** Compare core production lines from commits or the working tree; owns temporary snapshots. */
export async function codeChange(
  baseRef: string,
  currentRef?: string,
  root = process.cwd(),
): Promise<CodeChange> {
  // Keep native parsing out of unrelated CLI commands.
  const { production } = await import("./code-source.ts");
  const git = (args: string[]) => command("git", args, { cwd: root, capture: true });
  const baseHash = await resolveCommit(root, baseRef);
  const hash = currentRef === undefined ? null : await resolveCommit(root, currentRef);
  const temporary = await mkdtemp(join(tmpdir(), "tessera-code-"));
  async function snapshot(revision: string | null) {
    const sourcePaths = (
      await git(
        revision
          ? ["ls-tree", "-r", "--name-only", "-z", revision, "--", SOURCE_DIR]
          : ["ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", SOURCE_DIR],
      )
    )
      .split("\0")
      .filter(Boolean);
    const paths = sourcePaths.filter((path) => ENGINE.test(path) || MODULE_ROOT.test(path));
    const files = new Map<string, string>();
    if (revision) {
      if (!sourcePaths.length) {
        const legacy = await git([
          "ls-tree",
          "-r",
          "--name-only",
          "-z",
          revision,
          "--",
          "rust/tessera-sort/",
        ]);
        if (legacy.length)
          throw new Error(
            `Unsupported pre-rename revision ${revision.slice(0, 12)}: found rust/tessera-sort/ without ${SOURCE_DIR}`,
          );
        return files;
      }
      if (!sourcePaths.includes(ENGINE_ROOT) || !paths.some((path) => ENGINE.test(path)))
        throw new Error(
          `Unsupported pre-engine-layout revision ${revision.slice(0, 12)}: found ${SOURCE_DIR} without ${ENGINE_ROOT} engine modules`,
        );
    } else if (!paths.length) {
      return files;
    }
    const tree = join(temporary, revision ?? "working");
    if (revision) await copyLibraryRevision(root, revision, tree);
    else {
      // Listed files whose library directory was deleted count as removed.
      const library = join(root, LIBRARY);
      if (
        !(await lstat(library).then(
          () => true,
          () => false,
        ))
      )
        return files;
      await copySnapshot(library, tree, root);
    }
    const excluded: string[] = [];
    for (const path of new Set(paths)) {
      const engine = ENGINE.exec(path);
      const relative = (engine ?? MODULE_ROOT.exec(path))![1];
      const source = await readFile(join(tree, "src", relative), "utf8").catch(
        (error: NodeJS.ErrnoException) => {
          if (!revision && error.code === "ENOENT") return "";
          throw error;
        },
      );
      const { lines, testModules } = production(source);
      if (engine) files.set(relative, lines.length ? `${lines.join("\n")}\n` : "");
      const directory =
        relative === "lib.rs" || relative.endsWith("/mod.rs")
          ? dirname(relative)
          : relative.slice(0, -3);
      for (const name of testModules)
        excluded.push(directory === "." ? name : `${directory}/${name}`);
    }
    for (const path of files.keys())
      if (excluded.some((prefix) => path === `${prefix}.rs` || path.startsWith(`${prefix}/`)))
        files.delete(path);
    return files;
  }
  try {
    const before = await snapshot(baseHash);
    const after = await snapshot(hash);
    const files = [...new Set([...before.keys(), ...after.keys()])]
      .map((path) => {
        const changes = diffLines(before.get(path) ?? "", after.get(path) ?? "");
        const count = (side: "added" | "removed") =>
          changes.filter((part) => part[side]).reduce((sum, part) => sum + part.count, 0);
        return {
          path,
          baseline: (before.get(path)?.match(/\n/g) ?? []).length,
          current: (after.get(path)?.match(/\n/g) ?? []).length,
          added: count("added"),
          removed: count("removed"),
        };
      })
      .sort((a, b) => b.added + b.removed - a.added - a.removed || a.path.localeCompare(b.path));
    const total = (key: "baseline" | "current" | "added" | "removed") =>
      files.reduce((sum, file) => sum + file[key], 0);
    return {
      baseHash,
      hash,
      baseline: total("baseline"),
      current: total("current"),
      added: total("added"),
      removed: total("removed"),
      files,
    };
  } finally {
    await rm(temporary, { recursive: true, force: true });
  }
}

/** Show totals and changed files; detailed local output also includes unchanged files. */
export function codeTable(
  change: CodeChange,
  options: { baseline: string; current: string; details?: boolean },
) {
  const signed = (value: number) => `${value > 0 ? "+" : value < 0 ? "−" : ""}${Math.abs(value)}`;
  const row = (
    label: string,
    value: Pick<CodeChange, "baseline" | "current" | "added" | "removed">,
  ) => [
    label,
    value.baseline,
    value.current,
    value.added,
    value.removed,
    signed(value.current - value.baseline),
  ];
  return markdownTable(
    ["Production LOC", options.baseline, options.current, "Added", "Removed", "Net"],
    [
      row("Core engine", change),
      ...change.files
        .filter((file) => options.details || file.added || file.removed)
        .map((file) => row(`\`${file.path}\``, file)),
    ],
    [1, 2, 3, 4, 5],
  );
}
