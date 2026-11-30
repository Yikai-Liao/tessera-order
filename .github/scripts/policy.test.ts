// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { checkDco } from "./check-dco.ts";
import {
  changedPaths,
  changesTrustedFiles,
  findMarker,
  marker,
  routeChanges,
  select,
} from "./ci_changes.ts";
import {
  BOT_EMAIL,
  isDependabotUpdate,
  isVerifiedDependabot,
  verifyCommit,
} from "./verify_dependabot.ts";

const sha = "a".repeat(40);
const bot = { id: 49699333, login: "dependabot[bot]", type: "Bot" };
const verified = {
  sha,
  author: bot,
  committer: { id: 19864447, login: "web-flow" },
  commit: {
    author: { email: BOT_EMAIL },
    committer: { email: "noreply@github.com" },
    verification: { verified: true, reason: "valid" },
  },
};
const event = {
  action: "synchronize",
  after: sha,
  sender: bot,
  repository: { id: 42, full_name: "owner/repo" },
  pull_request: { user: bot, head: { sha, repo: { id: 42 } }, base: { repo: { id: 42 } } },
};

/** Replace one nested field without mutating the shared authenticated fixtures. */
function replace(value: object, path: string[], replacement: unknown) {
  const copy = structuredClone(value) as Record<string, unknown>;
  let field = copy;
  for (const key of path.slice(0, -1)) field = field[key] as Record<string, unknown>;
  field[path.at(-1)!] = replacement;
  return copy;
}

test("routing keeps library, comparison and revision checks with their owners", async () => {
  const none = {
    rust: false,
    cpp: false,
    go: false,
    comparison: false,
    benchmark: false,
    benchmark_go: false,
    docs: false,
  };
  const owners: [string[], Partial<typeof none>][] = [
    [["rust/tessera-order/src/lib.rs"], { rust: true, benchmark: true, docs: true }],
    [
      ["rust/tessera-order/Cargo.toml"],
      { rust: true, benchmark: true, benchmark_go: true, docs: true },
    ],
    [["rust/tessera-trace/src/lib.rs", "rust/tessera-trace/Cargo.lock"], { docs: true }],
    [
      [
        "rust/tessera-order/tests/memory.rs",
        ".github/actions/rust-test/action.yml",
        ".github/miri-nextest.toml",
      ],
      { rust: true },
    ],
    [
      ["Cargo.lock", "Cargo.toml", ".cargo/config.toml", "rust-toolchain.toml"],
      { rust: true, comparison: true, benchmark: true, benchmark_go: true },
    ],
    [["cpp/include/sort.hpp", ".github/workflows/cpp-ci.yml"], { cpp: true }],
    [["go/AGENTS.md", ".github/workflows/go-ci.yml"], { go: true }],
    [
      ["go/tessera/go.mod", "go/tessera/internal/engine/order.go"],
      { go: true, comparison: true, benchmark_go: true },
    ],
    [
      [
        "bench/rust/src/plan.rs",
        "bench/rust/src/plan/operation.rs",
        "bench/rust/src/comparison/mod.rs",
        "bench/rust/benches/smoke.rs",
        "bench/rust/src/case.rs",
        "bench/rust/src/comparison/go.rs",
        "bench/rust/src/comparison/record.rs",
        "bench/rust/src/comparison/variant.rs",
        "bench/rust/src/comparison/run.rs",
        "bench/rust/src/sampling.rs",
        "bench/rust/src/future-coordinator.rs",
      ],
      { comparison: true, benchmark: true, benchmark_go: true },
    ],
    [[".github/workflows/pr-benchmarks.yml"], { benchmark: true, benchmark_go: true }],
    [
      ["rust/tessera-order/src/engine/thresholds.rs"],
      { rust: true, benchmark: true, benchmark_go: true, docs: true },
    ],
    [["conformance/vectors/ordering.json"], { rust: true, go: true }],
    [
      [
        "bench/go/check.go",
        "bench/go/worker_test.go",
        "bench/rust/src/bin/compare.rs",
        "bench/session.ts",
      ],
      { comparison: true, benchmark_go: true },
    ],
    [["conformance/vectors/benchmark-inputs.json"], { comparison: true }],
    [
      [
        "bench/rust/native/ips.cpp",
        "bench/rust/src/allocation.rs",
        "bench/rust/src/bin/memory.rs",
        "bench/rust/tests/comparison.rs",
      ],
      { comparison: true },
    ],
    [["bench/plans/local.toml", "bench/plans/smoke.toml"], { comparison: true, benchmark: true }],
    [
      [
        "bench/rust/build.rs",
        "bench/workspace.ts",
        "tools/process.ts",
        "bench/release.ts",
        "bench/go.ts",
        "bench/plans/continuous.toml",
      ],
      { comparison: true, benchmark: true, benchmark_go: true },
    ],
    [
      [
        "bench/continuous/paired.ts",
        "bench/local/runner.ts",
        "bench/local/samples.ts",
        "tools/continuous.ts",
      ],
      { benchmark: true, benchmark_go: true },
    ],
    [
      [
        "bench/tracking/run.ts",
        "bench/tracking/build.ts",
        "bench/tracking/jobs.ts",
        "bench/tracking/publish.ts",
        "bench/tracking/run.sh",
        "bench/tracking/Dockerfile",
      ],
      { benchmark: true, benchmark_go: true },
    ],
    [
      ["bench/go-build.ts", "bench/tracking/result.ts", "bench/tracking/history.ts"],
      { benchmark: true, benchmark_go: true, docs: true },
    ],
    [["bench/report/implementation-tone.ts"], { docs: true }],
    [["docs/explain/keys.md", "conformance/semantics.md"], { docs: true }],
    [
      ["package.json", "bun.lock"],
      { comparison: true, benchmark: true, benchmark_go: true, docs: true },
    ],
    [["bench/plot/changes.ts", "bench/plot/curves.ts"], { docs: true }],
    [
      [
        "tools/status.ts",
        "tools/code.ts",
        "bench/code-change.ts",
        "bench/code-source.ts",
        "tools/repository.ts",
        "biome.json",
        "tsconfig.json",
        "bench/continuous/markdown.ts",
        "bench/local/report.ts",
        ".github/scripts/publish-report.ts",
        "bench/continuous/index.test.ts",
        "bench/rust/native/build.test.ts",
        "bench/plans/diagnostics.toml",
        "fuzz/fuzz_targets/sort.rs",
        ".github/dependabot.yml",
        ".github/pull_request_template.md",
        ".github/workflows/dco.yml",
        ".github/workflows/pr-title.yml",
        ".github/workflows/release.yml",
        ".github/workflows/rust-release.yml",
        ".github/workflows/cpp-release.yml",
        ".github/workflows/go-release.yml",
        ".github/workflows/bench-diagnostics.yml",
        ".github/workflows/main-benchmarks.yml",
      ],
      {},
    ],
  ];
  for (const [paths, expected] of owners)
    for (const path of paths) assert.deepEqual(select([path]), { ...none, ...expected }, path);
  // A path no row names, and an unavailable base, select every lane.
  for (const path of ["unknown-input", ".github/workflows/ci.yml", ".gitignore"])
    assert.ok(Object.values(select([path])).every(Boolean), path);
  assert.deepEqual(select(["rust/tessera-order/src/lib.rs", "bench/rust/native/ips.cpp"]), {
    ...none,
    rust: true,
    comparison: true,
    benchmark: true,
    docs: true,
  });
  assert.equal(changedPaths(undefined, "HEAD"), null);
  assert.equal((await routeChanges(undefined, "HEAD")).benchmark_go, true);
  assert.equal(changedPaths("missing-base-ref", "HEAD"), null);
});

test("reuse markers follow lane inputs and trusted files block reuse", async () => {
  const root = await mkdtemp(join(tmpdir(), "tessera-reuse-"));
  const previous = process.cwd();
  const git = (...args: string[]) =>
    execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], {
      cwd: root,
      encoding: "utf8",
    }).trim();
  const commit = async (path: string, text: string) => {
    await mkdir(join(root, path, ".."), { recursive: true });
    await writeFile(join(root, path), text);
    git("add", "-A");
    git("commit", "-qm", path);
    return git("rev-parse", "HEAD");
  };
  try {
    git("init", "-q");
    await commit("rust/tessera-order/src/lib.rs", "a");
    const base = await commit("docs/guide.md", "a");
    const docs = await commit("docs/guide.md", "b");
    const workflow = await commit(".github/workflows/ci.yml", "b");
    const go = await commit("go/tessera/go.mod", "a");
    const plan = await commit("bench/rust/src/plan.rs", "plan");
    const rustThresholds = await commit(
      "rust/tessera-order/src/engine/thresholds.rs",
      "thresholds",
    );
    const goThresholds = await commit("go/tessera/internal/engine/thresholds.go", "thresholds");
    const vectors = await commit("conformance/vectors/ordering.json", "a");
    const goInputs = [vectors];
    for (const path of [
      "bench/plans/continuous.toml",
      "bench/local/samples.ts",
      "bench/go/check.go",
      "bench/continuous/markdown.ts",
      "Cargo.lock",
    ])
      goInputs.push(await commit(path, "input"));
    const trackingInputs: [string, string, string][] = [];
    for (const path of [
      "bench/release.ts",
      "bench/workspace.ts",
      "bench/tracking/build.ts",
      "bench/rust/src/sampling.rs",
    ]) {
      const baseline = git("rev-parse", "HEAD");
      trackingInputs.push([path, baseline, await commit(path, "input")]);
    }
    process.chdir(root);
    const at = (tested: string) => ({ tested, head: tested, baseline: base });
    assert.equal(marker("rust", at(base)), marker("rust", at(docs)));
    assert.notEqual(marker("docs", at(base)), marker("docs", at(docs)));
    assert.equal(marker("go", at(base)), marker("go", at(docs)));
    assert.equal(marker("comparison", at(base)), marker("comparison", at(docs)));
    assert.notEqual(marker("go", at(workflow)), marker("go", at(go)));
    for (const lane of ["rust", "go"] as const)
      assert.notEqual(marker(lane, at(goThresholds)), marker(lane, at(vectors)));
    const outputs = join(root, "outputs");
    assert.equal((await routeChanges(workflow, go, outputs)).go, true);
    assert.match(await readFile(outputs, "utf8"), /^go=true$/m);
    assert.equal((await routeChanges(workflow, go)).benchmark_go, true);
    assert.equal((await routeChanges(workflow, go)).tracking_go, true);
    assert.equal((await routeChanges(go, plan)).benchmark_go, true);
    assert.equal((await routeChanges(go, plan)).tracking_go, true);
    assert.equal((await routeChanges(plan, rustThresholds)).benchmark_go, true);
    assert.equal((await routeChanges(plan, rustThresholds)).tracking_go, true);
    assert.equal((await routeChanges(rustThresholds, goThresholds)).benchmark_go, true);
    assert.equal((await routeChanges(rustThresholds, goThresholds)).tracking_go, true);
    assert.equal((await routeChanges(rustThresholds, goThresholds)).comparison, true);
    assert.notEqual(
      marker("comparison", at(rustThresholds)),
      marker("comparison", at(goThresholds)),
    );
    assert.equal((await routeChanges(base, docs)).tracking_go, false);
    assert.equal((await routeChanges(goThresholds, vectors)).benchmark_go, false);
    for (const [path, baseline, head] of trackingInputs) {
      const routed = await routeChanges(baseline, head);
      assert.equal(routed.tracking_go, true, path);
      assert.equal(routed.benchmark_go, true, path);
      assert.equal(routed.benchmark, true, path);
    }
    for (const [i, head] of goInputs.slice(1).entries()) {
      const baseline = goInputs[i];
      assert.notEqual(marker("benchmark_go", at(baseline)), marker("benchmark_go", at(head)));
      assert.notEqual(
        marker("benchmark_go", { ...at(head), baseline }),
        marker("benchmark_go", { ...at(head), baseline: head }),
      );
    }
    assert.notEqual(
      marker("benchmark_go", at(go)),
      marker("benchmark_go", { ...at(go), baseline: go }),
    );
    assert.notEqual(marker("benchmark_go", at(go)), marker("benchmark_go", at(plan)));
    assert.notEqual(marker("benchmark_go", at(plan)), marker("benchmark_go", at(rustThresholds)));
    assert.notEqual(
      marker("benchmark_go", at(rustThresholds)),
      marker("benchmark_go", at(goThresholds)),
    );
    // Measurement also depends on the baseline it compares against.
    assert.notEqual(
      marker("benchmark", at(base)),
      marker("benchmark", { ...at(base), baseline: workflow }),
    );
    // A marker counts only from a run on the PR's own commits; any failure finds none.
    const github = { repository: "owner/repo", token: "" };
    const respond = (artifacts: unknown) => async () => Response.json({ artifacts });
    const run = (head_sha: string) => ({ expired: false, workflow_run: { id: 7, head_sha } });
    const original = globalThis.fetch;
    try {
      const found = async (reply: () => Promise<Response>) => {
        globalThis.fetch = reply as typeof fetch;
        return findMarker("m", { head: workflow, baseline: base }, github);
      };
      assert.deepEqual(await found(respond([run(docs)])), { id: 7, head_sha: docs });
      assert.equal(await found(respond([])), undefined);
      assert.equal(await found(respond([run(base)])), undefined);
      assert.equal(await found(respond([{ ...run(docs), expired: true }])), undefined);
      assert.equal(await found(async () => new Response("", { status: 403 })), undefined);
      assert.equal(await found(() => Promise.reject(new Error("offline"))), undefined);
    } finally {
      globalThis.fetch = original;
    }
    assert.equal(changesTrustedFiles(base, docs), false);
    assert.equal(changesTrustedFiles(base, workflow), true);
  } finally {
    process.chdir(previous);
    await rm(root, { recursive: true, force: true });
  }
});

test("Dependabot provenance requires every event and identity field", () => {
  for (const action of ["opened", "synchronize"])
    assert.ok(isDependabotUpdate({ ...event, action }, sha, "owner/repo"));
  for (const [path, replacement] of [
    [["action"], "reopened"],
    [["after"], "b".repeat(40)],
    [["after"], null],
    [["sender"], null],
    [["sender", "id"], 123],
    [["sender", "login"], "someone"],
    [["sender", "type"], "User"],
    [["repository"], null],
    [["repository", "id"], 43],
    [["repository", "id"], true],
    [["repository", "full_name"], "attacker/repo"],
    [["pull_request", "user"], null],
    [["pull_request", "user", "id"], 123],
    [["pull_request", "user", "login"], "someone"],
    [["pull_request", "user", "type"], "User"],
    [["pull_request", "head", "repo"], null],
    [["pull_request", "head", "repo", "id"], 43],
    [["pull_request", "base", "repo", "id"], 43],
    [["pull_request", "head", "sha"], "b".repeat(40)],
  ] as [string[], unknown][])
    assert.equal(
      isDependabotUpdate(replace(event, path, replacement), sha, "owner/repo"),
      false,
      path.join("."),
    );
  assert.equal(isDependabotUpdate(event, "b".repeat(40), "owner/repo"), false);
  assert.ok(isVerifiedDependabot(verified, sha));
  for (const [path, replacement] of [
    [["sha"], "b".repeat(40)],
    [["author"], null],
    [["author", "id"], 123],
    [["author", "login"], "renovate[bot]"],
    [["author", "type"], "User"],
    [["committer"], null],
    [["committer", "id"], 123],
    [["committer", "login"], "someone"],
    [["commit", "author", "email"], "someone@example.com"],
    [["commit", "committer", "email"], "someone@example.com"],
    [["commit", "verification"], null],
    [["commit", "verification", "verified"], false],
    [["commit", "verification", "verified"], "true"],
    [["commit", "verification", "reason"], "unsigned"],
    [["commit", "verification", "reason"], "bad_email"],
  ] as [string[], unknown][])
    assert.equal(
      isVerifiedDependabot(replace(verified, path, replacement), sha),
      false,
      path.join("."),
    );
  for (const value of [null, [], {}, "bot", { commit: [] }]) {
    assert.equal(isVerifiedDependabot(value, sha), false);
    assert.equal(isDependabotUpdate(value, sha, "owner/repo"), false);
  }
});

test("verification requests fail closed and never query untrusted destinations", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "tessera-dco-event-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const path = join(directory, "event.json");
  await writeFile(path, JSON.stringify(event));
  const env = {
    GITHUB_REPOSITORY: "owner/repo",
    GH_TOKEN: "test-token",
    GITHUB_EVENT_PATH: path,
    GITHUB_EVENT_NAME: "pull_request",
    GITHUB_ACTOR_ID: "49699333",
  };
  let calls = 0;
  const fetcher: typeof fetch = async (url, init) => {
    calls++;
    assert.equal(url, `https://api.github.com/repos/owner/repo/commits/${sha}`);
    assert.equal((init!.headers as Record<string, string>).Authorization, "Bearer test-token");
    assert.ok(init!.signal);
    return Response.json(verified);
  };
  assert.equal(await verifyCommit(sha, env, fetcher), true);
  assert.equal(
    await verifyCommit(sha, { ...env, GITHUB_TRIGGERING_ACTOR: "maintainer" }, fetcher),
    true,
  );
  for (const override of [
    { GH_TOKEN: "" },
    { GITHUB_ACTOR_ID: "" },
    { GITHUB_ACTOR_ID: "123" },
    { GITHUB_EVENT_NAME: "workflow_dispatch" },
    ...["", "owner/repo/../../other", "https://example.com", "owner/repo?token"].map(
      (GITHUB_REPOSITORY) => ({ GITHUB_REPOSITORY }),
    ),
  ])
    assert.equal(await verifyCommit(sha, { ...env, ...override }, fetcher), false);
  for (const invalid of ["main", "../main", `${sha}?`, ""])
    assert.equal(await verifyCommit(invalid, env, fetcher), false);
  assert.equal(calls, 2);
  for (const invalid of ["not json", "null", "[]", "{}", '{"sender":"bot"}']) {
    await writeFile(path, invalid);
    assert.equal(await verifyCommit(sha, env, fetcher), false);
  }
  assert.equal(calls, 2);
  await writeFile(path, JSON.stringify(event));
  for (const text of ["not json", "null", "[]", "{}", '{"commit":[]}'])
    assert.equal(await verifyCommit(sha, env, async () => new Response(text)), false);
  for (const status of [403, 500])
    assert.equal(await verifyCommit(sha, env, async () => new Response("", { status })), false);
  assert.equal(
    await verifyCommit(sha, env, async () => {
      throw new Error("timeout");
    }),
    false,
  );
  await rm(path);
  assert.equal(await verifyCommit(sha, env, fetcher), false);
});

test("DCO enforces each commit independently of a later sign-off or bot exception", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "tessera-dco-repo-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const before = process.cwd();
  const git = (...args: string[]) =>
    execFileSync(
      "git",
      [
        "-c",
        "user.name=Contributor",
        "-c",
        "user.email=contributor@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        ...args,
      ],
      { cwd: root, encoding: "utf8" },
    ).trim();
  git("init", "-q");
  git("commit", "--allow-empty", "-qm", "base");
  const base = git("rev-parse", "HEAD");
  try {
    process.chdir(root);
    git(
      "commit",
      "--allow-empty",
      "-qm",
      "signed\n\nSigned-off-by: Contributor <contributor@example.com>",
    );
    assert.deepEqual(await checkDco(base, "HEAD"), []);
    git(
      "commit",
      "--allow-empty",
      "-qm",
      "dependency",
      "--author",
      `dependabot[bot] <${BOT_EMAIL}>`,
    );
    assert.equal((await checkDco(base, "HEAD", async () => false)).length, 1);
    assert.deepEqual(await checkDco(base, "HEAD", async () => true), []);
    git("commit", "--allow-empty", "-qm", "unsigned human");
    assert.equal((await checkDco(base, "HEAD", async () => true)).length, 1);
    for (const args of [
      [resolve(before, ".github/scripts/check-dco.ts"), base, "HEAD"],
      [resolve(before, "tools/index.ts"), "ci", "dco", base, "HEAD"],
    ]) {
      const result = spawnSync(process.execPath, args, {
        cwd: root,
        encoding: "utf8",
        env: { ...process.env, GITHUB_EVENT_NAME: "" },
      });
      assert.equal(result.status, 1);
      assert.equal(JSON.parse(result.stdout).missing.length, 2);
      assert.match(result.stderr, /::error::.*no Signed-off-by/);
      assert.match(result.stderr, /git commit -s.*CONTRIBUTING.md/);
    }
    git(
      "commit",
      "--allow-empty",
      "-qm",
      "later\n\nSigned-off-by: Contributor <contributor@example.com>",
    );
    assert.equal((await checkDco(base, "HEAD", async () => true)).length, 1);
    git(
      "commit",
      "--allow-empty",
      "-qm",
      "other bot",
      "--author",
      "renovate[bot] <renovate@example.com>",
    );
    assert.equal((await checkDco(base, "HEAD", async () => true)).length, 2);
  } finally {
    process.chdir(before);
  }
});
