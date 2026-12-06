// SPDX-License-Identifier: BSD-2-Clause

import { execFileSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { parse } from "smol-toml";

function gitIn(root: string | undefined, ...args: string[]): string {
  return execFileSync("git", args, {
    cwd: root,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
}

/** Resolve `refs/tags/<tag>^{commit}` and, when requested, verify it points at `commit`. */
function resolveReleaseTagCommit(
  tag: string,
  root: string | undefined,
  label: string,
  commit?: string,
): string {
  const tagRef = `refs/tags/${tag}`;
  let tagCommit: string;
  try {
    tagCommit = gitIn(root, "rev-parse", "--verify", "--quiet", `${tagRef}^{commit}`).trim();
  } catch {
    throw new Error(`${label} release tag ${tag} not found`);
  }
  if (commit !== undefined) {
    let expectedCommit: string;
    try {
      expectedCommit = gitIn(root, "rev-parse", "--verify", "--quiet", `${commit}^{commit}`).trim();
    } catch {
      throw new Error(`${tag} does not point at the commit being published`);
    }
    if (tagCommit !== expectedCommit)
      throw new Error(`${tag} does not point at the commit being published`);
  }
  return tagCommit;
}

/** Verify the Rust release tag without publishing or requiring registry credentials. */
export async function verifyRustRelease(tag: string, root: string, commit?: string) {
  if (!tag.startsWith("rust/v"))
    throw new Error("Rust tag/package version mismatch or package is unpublished");
  const raw =
    commit !== undefined
      ? gitIn(
          root,
          "show",
          `${resolveReleaseTagCommit(tag, root, "Rust", commit)}:rust/tessera-order/Cargo.toml`,
        )
      : await readFile(join(root, "rust/tessera-order/Cargo.toml"), "utf8");
  const manifest = parse(raw);
  const pkg = manifest.package as { version?: unknown; publish?: boolean } | undefined;
  if (typeof pkg?.version !== "string" || tag !== `rust/v${pkg.version}` || pkg.publish === false)
    throw new Error("Rust tag/package version mismatch or package is unpublished");
  return { tag, state: "verified" };
}

export const GO_MODULE = "github.com/Yikai-Liao/tessera-order/go/tessera";

export function goReleaseVersion(tag: string, manifest: string) {
  const match =
    /^go\/tessera\/v(0|1)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/.exec(
      tag,
    );
  if (!match || match[4]?.split(".").some((part) => /^0\d+$/.test(part)))
    throw new Error("Expected a canonical Go submodule tag for major version 0 or 1");
  if (!manifest.split(/\r?\n/).some((line) => line.trim() === `module ${GO_MODULE}`))
    throw new Error("Go tag/module path mismatch");
  return tag.slice("go/tessera/".length);
}

/** Verify the module at the commit the annotated tag actually names. */
export function verifyGoRelease(tag: string, root: string, commit?: string) {
  if (!tag.startsWith("go/tessera/v")) throw new Error("Invalid Go release tag");
  readTagNotes(tag, root, commit);
  const manifest = gitIn(root, "show", `refs/tags/${tag}:go/tessera/go.mod`);
  return { tag, version: goReleaseVersion(tag, manifest), module: GO_MODULE, state: "verified" };
}

export interface VerifyReleaseOptions {
  /** Commit the release tag must point at. */
  commit?: string;
  /** Confirm the embedded Rust crate version is published and not yanked on crates.io. */
  checkPublished?: boolean;
  /** Override sparse-index fetching in tests. */
  fetchIndex?: (url: string) => Promise<string>;
}

const CRATES_INDEX_URL = "https://index.crates.io/te/ss/tessera-order";

async function defaultFetchIndex(url: string): Promise<string> {
  const response = await fetch(url, {
    headers: { "user-agent": "tessera-order-release-verify" },
  });
  if (!response.ok)
    throw new Error(`Failed to fetch crates.io index (${response.status} ${response.statusText})`);
  return response.text();
}

/** Verify Python package and adapter versions against the embedded Rust core at the tagged snapshot. */
export async function verifyPythonRelease(
  tag: string,
  root: string,
  options: VerifyReleaseOptions = {},
) {
  if (!tag.startsWith("python/v"))
    throw new Error("Python tag/project version mismatch; expected python/v<project.version>");
  const tagCommit = resolveReleaseTagCommit(tag, root, "Python", options.commit);
  const readTagFile = (path: string) => gitIn(root, "show", `${tagCommit}:${path}`);
  const core = parse(readTagFile("rust/tessera-order/Cargo.toml"));
  const pyproject = parse(readTagFile("python/pyproject.toml"));
  const adapter = parse(readTagFile("python/Cargo.toml"));
  const coreVersion = (core.package as { version?: unknown } | undefined)?.version;
  const version = (pyproject.project as { version?: unknown } | undefined)?.version;
  if (typeof coreVersion !== "string" || typeof version !== "string")
    throw new Error("Python or Rust manifest is missing a string version");
  if (tag !== `python/v${version}`)
    throw new Error("Python tag/project version mismatch; expected python/v<project.version>");
  const suffix = version.slice(coreVersion.length);
  if (
    version !== coreVersion &&
    !(version.startsWith(coreVersion) && /^\.post[1-9][0-9]*$/.test(suffix))
  )
    throw new Error(
      `Python project version must be ${coreVersion} or ${coreVersion}.postN (N >= 1, no leading zeros)`,
    );
  const pkg = adapter.package as { version: string; publish?: boolean };
  if (pkg.version !== coreVersion || pkg.publish !== false)
    throw new Error(
      "Python Cargo package.version must match the Rust core and package.publish must be false",
    );
  const deps = adapter.dependencies as Record<string, { path?: string } | string> | undefined;
  const coreDep = deps?.["tessera-order"];
  if (typeof coreDep !== "object" || coreDep?.path !== "../rust/tessera-order")
    throw new Error("Python Cargo dependency tessera-order must point to ../rust/tessera-order");
  const coreTag = `rust/v${coreVersion}`;
  let coreCommit: string;
  try {
    coreCommit = gitIn(
      root,
      "rev-parse",
      "--verify",
      "--quiet",
      `refs/tags/${coreTag}^{commit}`,
    ).trim();
  } catch {
    throw new Error(
      `Published Rust release tag ${coreTag} not found; release Rust ${coreVersion} before Python ${version}`,
    );
  }
  const diff = gitIn(
    root,
    "diff",
    "--name-only",
    coreCommit,
    tagCommit,
    "--",
    "rust/tessera-order",
  ).trim();
  if (diff !== "")
    throw new Error(
      `Embedded rust/tessera-order source differs from published tag ${coreTag}; bump and release Rust before tagging Python`,
    );
  if (options.checkPublished) {
    const fetchIndex = options.fetchIndex ?? defaultFetchIndex;
    const raw = await fetchIndex(CRATES_INDEX_URL);
    const published = raw
      .split("\n")
      .filter((line) => line.trim() !== "")
      .some((line) => {
        const entry = JSON.parse(line) as { vers?: string; yanked?: boolean };
        return entry.vers === coreVersion && entry.yanked !== true;
      });
    if (!published)
      throw new Error(
        `Rust crate tessera-order ${coreVersion} is not published (or is yanked) on crates.io`,
      );
  }
  return { tag, version, coreVersion, coreTag, state: "verified" };
}

/** Dispatch release verification by the independently versioned package tag. */
export async function verifyRelease(tag: string, root: string, options: VerifyReleaseOptions = {}) {
  if (tag.startsWith("rust/v")) return verifyRustRelease(tag, root, options.commit);
  if (tag.startsWith("go/")) return verifyGoRelease(tag, root, options.commit);
  if (tag.startsWith("python/v")) return verifyPythonRelease(tag, root, options);
  throw new Error(
    `Unsupported release tag '${tag}'; expected rust/v<version>, go/tessera/v<version> or python/v<version>`,
  );
}

/**
 * Release notes are the message of the annotated release tag, so publication
 * needs no manual step. Reject a lightweight tag, a tag that does not point at
 * the commit being published, and an unusable message before anything is
 * published.
 */
export function readTagNotes(tag: string, cwd?: string, commit?: string): string {
  const ref = `refs/tags/${tag}`;
  if (gitIn(cwd, "cat-file", "-t", ref).trim() !== "tag")
    throw new Error(`${tag} is not an annotated tag; its message holds the release notes`);
  if (commit !== undefined) resolveReleaseTagCommit(tag, cwd, "Release", commit);
  return tagNotes(gitIn(cwd, "cat-file", "tag", ref).trim());
}

// Git's signature markers (`gpg-interface.c`). A signature is the last such
// block and runs to the end of the message; a quoted marker is note text.
const signatureStart =
  /^-----BEGIN (PGP SIGNATURE|PGP MESSAGE|SSH SIGNATURE|SIGNED MESSAGE)-----$/gm;

/** Extract the message of a raw tag object (`git cat-file tag`), without its signature. */
export function tagNotes(tagObject: string): string {
  const headerEnd = tagObject.indexOf("\n\n");
  const message = headerEnd < 0 ? "" : tagObject.slice(headerEnd + 2);
  const last = [...message.matchAll(signatureStart)].at(-1);
  const signed =
    last !== undefined && message.slice(last.index).trimEnd().endsWith(`-----END ${last[1]}-----`);
  // Keep leading indentation: an indented first line is a Markdown code block.
  const notes = (signed ? message.slice(0, last.index) : message).replace(/^\n+/, "").trimEnd();
  if (notes === "") throw new Error("release tag message is empty; it holds the release notes");
  // Git's default `--cleanup=strip` deletes every line that starts with `#`,
  // headings and code alike. Notes grouped under `##` headings always keep
  // one, so none left means the cleanup ran. This is not a Markdown check.
  if (!/^#/m.test(notes))
    throw new Error("release notes have no line starting with #; tag with --cleanup=whitespace");
  return `${notes}\n`;
}
