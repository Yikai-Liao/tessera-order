// SPDX-License-Identifier: BSD-2-Clause

import { createHash } from "node:crypto";
import { mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { basename, dirname, isAbsolute, join, relative, sep } from "node:path";
import lockfile from "proper-lockfile";
import { z } from "zod";
import { cpuListSchema } from "./affinity.ts";
import { parsePlan } from "./plan.ts";
import { findPairedBudget } from "./statistics.ts";

const digest = z.string().regex(/^[a-f0-9]{64}$/);
const schema = z.strictObject({
  schema: z.literal(2),
  platform: z.string(),
  planSha256: digest,
  cpu: cpuListSchema.optional(),
  group: z.string().optional(),
  sampleMs: z.number().int().positive(),
  blocks: z
    .number()
    .refine((count) => findPairedBudget(count) !== undefined, "unsupported paired-block budget")
    .optional(),
  memoryMib: z.number().int().positive(),
  build: z.strictObject({
    compareSha256: digest,
    memorySha256: digest,
    goSha256: digest.optional(),
  }),
});

/** Immutable measurement settings and executable identities for one session. */
export type Session = z.infer<typeof schema>;
export type Build = Session["build"];

/** Allow one writer per session, reclaiming abandoned locks after the lease expires. */
export async function withSessionLock<T>(out: string, operation: () => Promise<T>): Promise<T> {
  const release = await lockfile.lock(out, { lockfilePath: join(out, ".session-lock") });
  try {
    return await operation();
  } finally {
    await release();
  }
}

/** Hash persisted bytes, including executable contents rather than file names. */
export async function fileHash(path: string) {
  return createHash("sha256")
    .update(await readFile(path))
    .digest("hex");
}

/** Resolve the retained executable pair without depending on a temporary worktree. */
export function executables(out: string) {
  const suffix = process.platform === "win32" ? ".exe" : "";
  const directory = join(out, "bin");
  return {
    compare: join(directory, `compare${suffix}`),
    memory: join(directory, `memory${suffix}`),
    go: join(directory, `go-worker${suffix}`),
  };
}

/** Freeze bytes and identity together, before a temporary build tree disappears. */
export async function retainExecutable(source: string, destination: string) {
  const bytes = await readFile(source);
  await mkdir(dirname(destination), { recursive: true });
  await writeFile(destination, bytes, { mode: 0o755 });
  return createHash("sha256").update(bytes).digest("hex");
}

/** Admit and copy an artifact-owned executable before any retained code runs. */
export async function admitExecutable(
  prepared: string,
  out: string,
  path: string,
  expected: string,
) {
  if (typeof path !== "string" || !path || isAbsolute(path) || path.split(/[\\/]/).includes(".."))
    throw new Error("Prepared executable path must stay inside its directory");
  const root = await realpath(prepared);
  const input = await realpath(join(root, path));
  const within = relative(root, input);
  if (within.split(sep)[0] === ".." || isAbsolute(within))
    throw new Error("Prepared executable path escapes its directory");
  const bytes = await readFile(input);
  if (createHash("sha256").update(bytes).digest("hex") !== expected)
    throw new Error("Prepared executable hash differs from build provenance");
  const destination = join(out, path);
  await mkdir(dirname(destination), { recursive: true });
  await writeFile(destination, bytes, { mode: 0o755 });
  return destination;
}

/** Retain both executable roles before removing the temporary build tree. */
export async function retainBuild(out: string, binary: string, goWorker?: string): Promise<Build> {
  const paths = executables(out);
  const [compareSha256, memorySha256, goSha256] = await Promise.all([
    retainExecutable(binary, paths.compare),
    retainExecutable(join(dirname(binary), basename(paths.memory)), paths.memory),
    goWorker ? retainExecutable(goWorker, paths.go) : undefined,
  ]);
  return { compareSha256, memorySha256, ...(goSha256 ? { goSha256 } : {}) };
}

/** Load a session for execution; reject plans from earlier schemas and changed inputs. */
export async function loadSession(out: string): Promise<Session> {
  let document: string;
  try {
    document = await readFile(join(out, "session.json"), "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT")
      throw new Error(
        `No prepared session in ${out}; preparation must finish before resume is available`,
      );
    throw error;
  }
  const session = schema.parse(JSON.parse(document));
  if (session.platform !== process.platform)
    throw new Error("Session platform differs from this host");
  const plan = await readFile(join(out, "plan.json"));
  if (createHash("sha256").update(plan).digest("hex") !== session.planSha256)
    throw new Error("Session plan changed; start a new experiment instead");
  parsePlan(JSON.parse(plan.toString("utf8")));
  const paths = executables(out);
  if (
    (await fileHash(paths.compare)) !== session.build.compareSha256 ||
    (await fileHash(paths.memory)) !== session.build.memorySha256 ||
    (session.build.goSha256 !== undefined && (await fileHash(paths.go)) !== session.build.goSha256)
  )
    throw new Error("Session executables changed; start a new experiment instead");
  return session;
}
