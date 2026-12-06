// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmod, mkdir, mkdtemp, readdir, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { CLAUSECKER_NOTICE, checkLicenseHeader } from "./check-architecture.ts";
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

/** Replace one dotted field path without mutating the shared authenticated fixtures. */
function replace(value: object, path: string, replacement: unknown) {
  const keys = path.split(".");
  const copy = structuredClone(value) as Record<string, unknown>;
  let field = copy;
  for (const key of keys.slice(0, -1)) field = field[key] as Record<string, unknown>;
  field[keys.at(-1)!] = replacement;
  return copy;
}

test("routing keeps library, comparison and revision checks with their owners", async () => {
  const none = {
    rust: false,
    go: false,
    python: false,
    comparison: false,
    benchmark: false,
    benchmark_go: false,
    docs: false,
  };
  const check = (expected: Partial<typeof none>, ...paths: string[]) => {
    for (const path of paths) assert.deepEqual(select([path]), { ...none, ...expected }, path);
  };
  const checkIn = (expected: Partial<typeof none>, dir: string, ...names: string[]) =>
    check(expected, ...names.map((name) => `${dir}/${name}`));
  const benchAll = { comparison: true, benchmark: true, benchmark_go: true };
  const bothBench = { benchmark: true, benchmark_go: true };
  const rustGoBench = { rust: true, python: true, ...bothBench, docs: true };

  check({ rust: true, python: true, benchmark: true, docs: true }, "rust/tessera-order/src/lib.rs");
  checkIn(rustGoBench, "rust/tessera-order", "Cargo.toml", "src/engine/thresholds.rs");
  checkIn({ docs: true }, "rust/tessera-trace", "src/lib.rs", "Cargo.lock");
  checkIn({ docs: true }, "bench/plot", "changes.ts", "curves.ts");
  check({ docs: true }, "bench/report/implementation-tone.ts", "docs/explain/keys.md");
  check({ docs: true }, "conformance/semantics.md");
  check({ rust: true }, "LICENSE", "rust/tessera-order/tests/memory.rs");
  checkIn({ rust: true }, ".github", "actions/rust-test/action.yml", "miri-nextest.toml");
  check({ rust: true, ...benchAll }, "Cargo.lock");
  check({ rust: true, python: true, ...benchAll }, "Cargo.toml", ".cargo/config.toml");
  check({ rust: true, python: true, ...benchAll }, "rust-toolchain", "rust-toolchain.toml");
  check(
    { python: true },
    "python/Cargo.toml",
    "python/Cargo.lock",
    "python/pyproject.toml",
    "python/src/lib.rs",
    "python/python/tessera_order/__init__.pyi",
    "python/tests/test_list.py",
    "python/README.md",
    ".github/workflows/python-ci.yml",
    ".github/actions/python-test/action.yml",
  );
  check({ go: true }, "go/AGENTS.md", ".github/workflows/go-ci.yml");
  checkIn({ go: true, comparison: true, benchmark_go: true }, "go/tessera", "go.mod");
  check({ go: true, comparison: true, benchmark_go: true }, "go/tessera/internal/engine/order.go");
  checkIn(benchAll, "bench/rust/src", "plan.rs", "plan/operation.rs", "case.rs");
  checkIn(benchAll, "bench/rust/src", "sampling.rs", "future-coordinator.rs");
  checkIn(benchAll, "bench/rust/src/comparison", "mod.rs", "go.rs", "record.rs");
  checkIn(benchAll, "bench/rust/src/comparison", "variant.rs", "run.rs");
  checkIn(benchAll, "bench", "rust/benches/smoke.rs", "rust/build.rs", "workspace.ts");
  checkIn(benchAll, "bench", "release.ts", "go.ts", "plans/continuous.toml");
  check(benchAll, "tools/process.ts");
  check({ rust: true, go: true }, "conformance/vectors/ordering.json");
  check({ comparison: true, benchmark_go: true }, "bench/go/check.go", "bench/go/worker_test.go");
  check({ comparison: true, benchmark_go: true }, "bench/rust/src/bin/compare.rs");
  check({ comparison: true, benchmark_go: true }, "bench/session.ts");
  check({ comparison: true }, "conformance/vectors/benchmark-inputs.json");
  checkIn({ comparison: true }, "bench/rust", "native/ips.cpp", "src/allocation.rs");
  checkIn({ comparison: true }, "bench/rust", "src/bin/memory.rs", "tests/comparison.rs");
  check({ comparison: true, benchmark: true }, "bench/plans/local.toml", "bench/plans/smoke.toml");
  check(bothBench, ".github/workflows/pr-benchmarks.yml", "bench/continuous/paired.ts");
  check(bothBench, "tools/continuous.ts");
  checkIn(bothBench, "bench/local", "runner.ts", "samples.ts");
  checkIn(bothBench, "bench/tracking", "run.ts", "build.ts", "jobs.ts");
  checkIn(bothBench, "bench/tracking", "publish.ts", "run.sh", "Dockerfile");
  check({ ...bothBench, docs: true }, "bench/go-build.ts", "bench/tracking/result.ts");
  check({ ...bothBench, docs: true }, "bench/tracking/history.ts");
  check({ ...benchAll, docs: true }, "package.json", "bun.lock");
  check({}, ".editorconfig", "biome.json", "tsconfig.json", "fuzz/fuzz_targets/sort.rs");
  check({}, "skills-lock.json");
  checkIn(
    {},
    ".agents/skills/software-design-philosophy",
    "SKILL.md",
    "agents/openai.yaml",
    "references/design-deep-modules.md",
  );
  checkIn({}, "tools", "status.ts", "code.ts", "repository.ts", "experiments.ts");
  checkIn({}, "bench", "code-change.ts", "code-source.ts", "continuous/markdown.ts");
  checkIn({}, "bench", "local/report.ts", "continuous/index.test.ts", "rust/native/build.test.ts");
  check({}, "bench/plans/diagnostics.toml", "bench/python/cases.py");
  check({}, ".github/actions/push-benchmark-data/action.yml");
  checkIn({}, ".github", "dependabot.yml", "pull_request_template.md", "scripts/publish-report.ts");
  for (const w of ["dco", "pr-title", "release", "rust-release", "go-release", "python-release"])
    check({}, `.github/workflows/${w}.yml`);
  for (const w of ["bench-diagnostics", "main-benchmarks"]) check({}, `.github/workflows/${w}.yml`);

  for (const path of ["unknown-input", ".github/workflows/ci.yml", ".gitignore"])
    assert.ok(Object.values(select([path])).every(Boolean), path);
  const tracked = execFileSync("git", ["ls-files", "-z"], { encoding: "utf8" })
    .split("\0")
    .filter(Boolean);
  const fallback = tracked.filter((path) => Object.values(select([path])).every(Boolean)).sort();
  assert.deepEqual(fallback, [".gitattributes", ".github/workflows/ci.yml", ".gitignore"]);
  const combined = select(["rust/tessera-order/src/lib.rs", "bench/rust/native/ips.cpp"]);
  assert.deepEqual(combined, {
    ...none,
    rust: true,
    python: true,
    comparison: true,
    benchmark: true,
    docs: true,
  });
  assert.equal(changedPaths(undefined, "HEAD"), null);
  assert.equal((await routeChanges(undefined, "HEAD")).benchmark_go, true);
  assert.equal(changedPaths("missing-base-ref", "HEAD"), null);
});

test("toolchain pins stay synchronized with their single authorities", async () => {
  const msrv = /^rust-version = "([^"]+)"$/m.exec(await readFile("Cargo.toml", "utf8"))?.[1];
  assert.ok(msrv);
  const rustCi = await readFile(".github/workflows/rust-ci.yml", "utf8");
  const rustPins = [...rustCi.matchAll(/^\s*toolchain:\s*"?([^"\s#$]+)"?/gm)]
    .map((m) => m[1])
    .filter((v) => v !== "stable");
  assert.ok(rustPins.length >= 4 && rustPins.every((pin) => pin === msrv));

  const goMod = /^go (\d+\.\d+)$/m.exec(await readFile("go/tessera/go.mod", "utf8"))?.[1];
  assert.ok(goMod);
  assert.equal(/^go (\d+\.\d+)$/m.exec(await readFile("bench/go/go.mod", "utf8"))?.[1], goMod);
  const workflows = Object.fromEntries(
    await Promise.all(
      (await readdir(".github/workflows"))
        .filter((name) => name.endsWith(".yml"))
        .sort()
        .map(
          async (name) =>
            [
              `.github/workflows/${name}`,
              await readFile(`.github/workflows/${name}`, "utf8"),
            ] as const,
        ),
    ),
  );
  const goTs = await readFile("bench/go.ts", "utf8");
  const unquote = (raw: string) => raw.trim().replace(/^(["'])(.*)\1$/, "$2");
  const normalizeGo = (raw: string) => unquote(raw).replace(/^go(?=\d)/, "");
  const checkGoPins = (tsSource: string, ymlFiles: Record<string, string>) => {
    const selections: string[] = [];
    const tsPins = [...tsSource.matchAll(/\bGOTOOLCHAIN\s*:\s*(["'][^"']*["'])/g)].map((m) =>
      normalizeGo(m[1]),
    );
    assert.ok(tsPins.length >= 1, "bench/go.ts must pin GOTOOLCHAIN");
    selections.push(...tsPins);
    for (const [path, text] of Object.entries(ymlFiles)) {
      const envPins = [...text.matchAll(/^\s*GOTOOLCHAIN:\s*([^\n#]+)/gm)].map((m) =>
        normalizeGo(m[1]),
      );
      selections.push(...envPins);
      const setupSteps = [...text.matchAll(/^\s*-\s*uses:\s*actions\/setup-go@/gm)].length;
      assert.equal(
        /^\s*go-version-file:/m.test(text),
        false,
        `${path}: unexpected go-version-file`,
      );
      const versions = [...text.matchAll(/^\s*go-version:\s*([^\n#]+)/gm)].map((m) =>
        unquote(m[1]),
      );
      assert.equal(versions.length, setupSteps, `${path}: every setup-go step needs go-version`);
      for (const version of versions) {
        if (/^\$\{\{\s*env\.GOTOOLCHAIN\s*\}\}$/.test(version)) {
          assert.equal(envPins.length, 1, `${path}: ambiguous or missing env.GOTOOLCHAIN`);
          selections.push(envPins[0]);
        } else {
          selections.push(normalizeGo(version));
        }
      }
    }
    assert.ok(selections.length >= 7 && new Set(selections).size === 1, `${selections}`);
    assert.match(selections[0], new RegExp(`^${goMod.replace(".", "\\.")}\\.\\d+$`));
  };
  checkGoPins(goTs, workflows);
  assert.throws(() =>
    checkGoPins(goTs, {
      ...workflows,
      ".github/workflows/ci.yml": workflows[".github/workflows/ci.yml"].replace(
        /go-version:\s*["'][^"']+["']/,
        'go-version: "stable"',
      ),
    }),
  );
  assert.throws(() =>
    checkGoPins(goTs, {
      ...workflows,
      ".github/workflows/go-ci.yml": workflows[".github/workflows/go-ci.yml"].replace(
        /GOTOOLCHAIN:\s*\S+/,
        "GOTOOLCHAIN: auto",
      ),
    }),
  );
  assert.throws(() =>
    checkGoPins(goTs, {
      ...workflows,
      ".github/workflows/ci.yml": workflows[".github/workflows/ci.yml"].replace(
        /^\s*go-version:.*$/m,
        "",
      ),
    }),
  );

  const pkg = JSON.parse(await readFile("package.json", "utf8")) as { packageManager: string };
  const bunVersion = /^bun@(.+)$/.exec(pkg.packageManager)?.[1];
  assert.ok(bunVersion);
  const dco = workflows[".github/workflows/dco.yml"];
  assert.equal(/bun-version:\s*([^\s#]+)/.exec(dco)?.[1], bunVersion);
});

test("reuse markers follow lane inputs and trusted files block reuse", async () => {
  const root = await mkdtemp(join(tmpdir(), "tessera-reuse-"));
  const previous = process.cwd();
  const git = (...args: string[]) =>
    execFileSync("git", args, { cwd: root, encoding: "utf8" }).trim();
  const commit = async (path: string, text: string) => {
    await mkdir(join(root, path, ".."), { recursive: true });
    await writeFile(join(root, path), text);
    git("add", "-A");
    git("commit", "-qm", path);
    return git("rev-parse", "HEAD");
  };
  try {
    git("init", "-q");
    git("config", "user.name", "t");
    git("config", "user.email", "t@t");
    await commit("rust/tessera-order/src/lib.rs", "a");
    const base = await commit("docs/guide.md", "a");
    const docs = await commit("docs/guide.md", "b");
    const workflow = await commit(".github/workflows/ci.yml", "b");
    const go = await commit("go/tessera/go.mod", "a");
    const plan = await commit("bench/rust/src/plan.rs", "plan");
    const rustThresholds = await commit("rust/tessera-order/src/engine/thresholds.rs", "t");
    const goThresholds = await commit("go/tessera/internal/engine/thresholds.go", "t");
    const vectors = await commit("conformance/vectors/ordering.json", "a");
    const goInputs = [vectors];
    for (const p of ["plans/continuous.toml", "local/samples.ts", "go/check.go"])
      goInputs.push(await commit(`bench/${p}`, "input"));
    goInputs.push(await commit("bench/continuous/markdown.ts", "input"));
    goInputs.push(await commit("Cargo.lock", "input"));
    const trackingInputs: [string, string, string][] = [];
    for (const p of ["release.ts", "workspace.ts", "tracking/build.ts", "rust/src/sampling.rs"]) {
      const baseline = git("rev-parse", "HEAD");
      trackingInputs.push([`bench/${p}`, baseline, await commit(`bench/${p}`, "input")]);
    }
    const beforePythonLockfile = git("rev-parse", "HEAD");
    const pythonLockfile = await commit("Cargo.lock", "a");
    const pythonToolchainCommits: [string, string, string][] = [];
    let previousPythonRevision = pythonLockfile;
    for (const path of [
      "Cargo.toml",
      ".cargo/config.toml",
      "rust-toolchain",
      "rust-toolchain.toml",
    ]) {
      const current = await commit(path, "a");
      pythonToolchainCommits.push([path, previousPythonRevision, current]);
      previousPythonRevision = current;
    }
    process.chdir(root);
    const at = (tested: string) => ({ tested, head: tested, baseline: base });
    for (const lane of ["rust", "go", "comparison"] as const)
      assert.equal(marker(lane, at(base)), marker(lane, at(docs)));
    assert.notEqual(marker("docs", at(base)), marker("docs", at(docs)));
    assert.notEqual(marker("go", at(workflow)), marker("go", at(go)));
    for (const lane of ["rust", "go"] as const)
      assert.notEqual(marker(lane, at(goThresholds)), marker(lane, at(vectors)));
    const outputs = join(root, "outputs");
    const workflowToGo = await routeChanges(workflow, go, outputs);
    assert.ok(workflowToGo.go && workflowToGo.benchmark_go && workflowToGo.tracking_go);
    assert.match(await readFile(outputs, "utf8"), /^go=true$/m);
    for (const [a, b] of [
      [go, plan],
      [plan, rustThresholds],
    ] as const) {
      const routed = await routeChanges(a, b);
      assert.ok(routed.benchmark_go && routed.tracking_go);
    }
    const thresholdRoute = await routeChanges(rustThresholds, goThresholds);
    assert.ok(
      thresholdRoute.benchmark_go && thresholdRoute.tracking_go && thresholdRoute.comparison,
    );
    assert.notEqual(
      marker("comparison", at(rustThresholds)),
      marker("comparison", at(goThresholds)),
    );
    assert.equal((await routeChanges(base, docs)).tracking_go, false);
    assert.equal((await routeChanges(goThresholds, vectors)).benchmark_go, false);
    for (const [path, baseline, head] of trackingInputs) {
      const routed = await routeChanges(baseline, head);
      assert.ok(routed.tracking_go && routed.benchmark_go && routed.benchmark, path);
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
    const steps = [go, plan, rustThresholds, goThresholds];
    for (let i = 1; i < steps.length; i++)
      assert.notEqual(
        marker("benchmark_go", at(steps[i - 1])),
        marker("benchmark_go", at(steps[i])),
      );
    assert.notEqual(
      marker("benchmark", at(base)),
      marker("benchmark", { ...at(base), baseline: workflow }),
    );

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
      for (const list of [[], [run(base)], [{ ...run(docs), expired: true }]])
        assert.equal(await found(respond(list)), undefined);
      assert.equal(await found(async () => new Response("", { status: 403 })), undefined);
      assert.equal(await found(() => Promise.reject(new Error("offline"))), undefined);
    } finally {
      globalThis.fetch = original;
    }
    assert.equal(changesTrustedFiles(base, docs), false);
    assert.equal(changesTrustedFiles(base, workflow), true);
    assert.equal(marker("python", at(beforePythonLockfile)), marker("python", at(pythonLockfile)));
    for (const [path, previousRevision, current] of pythonToolchainCommits) {
      assert.notEqual(marker("python", at(previousRevision)), marker("python", at(current)), path);
    }
  } finally {
    process.chdir(previous);
    await rm(root, { recursive: true, force: true });
  }
});

test("Dependabot provenance requires every event and identity field", () => {
  for (const action of ["opened", "synchronize"])
    assert.ok(isDependabotUpdate({ ...event, action }, sha, "owner/repo"));
  const badSha = "b".repeat(40);
  const badEvent: [string, unknown[]][] = [
    ["action", ["reopened"]],
    ["after", [badSha, null]],
    ["sender", [null]],
    ["sender.id", [123]],
    ["sender.login", ["someone"]],
    ["sender.type", ["User"]],
    ["repository", [null]],
    ["repository.id", [43, true]],
    ["repository.full_name", ["attacker/repo"]],
    ["pull_request.user", [null]],
    ["pull_request.user.id", [123]],
    ["pull_request.user.login", ["someone"]],
    ["pull_request.user.type", ["User"]],
    ["pull_request.head.repo", [null]],
    ["pull_request.head.repo.id", [43]],
    ["pull_request.base.repo.id", [43]],
    ["pull_request.head.sha", [badSha]],
  ];
  for (const [path, values] of badEvent)
    for (const v of values)
      assert.equal(isDependabotUpdate(replace(event, path, v), sha, "owner/repo"), false, path);
  assert.equal(isDependabotUpdate(event, badSha, "owner/repo"), false);
  assert.ok(isVerifiedDependabot(verified, sha));
  const badCommit: [string, unknown[]][] = [
    ["sha", [badSha]],
    ["author", [null]],
    ["author.id", [123]],
    ["author.login", ["renovate[bot]"]],
    ["author.type", ["User"]],
    ["committer", [null]],
    ["committer.id", [123]],
    ["committer.login", ["someone"]],
    ["commit.author.email", ["someone@example.com"]],
    ["commit.committer.email", ["someone@example.com"]],
    ["commit.verification", [null]],
    ["commit.verification.verified", [false, "true"]],
    ["commit.verification.reason", ["unsigned", "bad_email"]],
  ];
  for (const [path, values] of badCommit)
    for (const v of values)
      assert.equal(isVerifiedDependabot(replace(verified, path, v), sha), false, path);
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
  assert.equal(await verifyCommit(sha, { ...env, GITHUB_TRIGGERING_ACTOR: "m" }, fetcher), true);
  const badRepos = ["", "owner/repo/../../other", "https://example.com", "owner/repo?token"];
  for (const override of [
    { GH_TOKEN: "" },
    { GITHUB_ACTOR_ID: "" },
    { GITHUB_ACTOR_ID: "123" },
    { GITHUB_EVENT_NAME: "workflow_dispatch" },
    ...badRepos.map((GITHUB_REPOSITORY) => ({ GITHUB_REPOSITORY })),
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
  const timeout = async () => Promise.reject(new Error("timeout"));
  assert.equal(await verifyCommit(sha, env, timeout), false);
  await rm(path);
  assert.equal(await verifyCommit(sha, env, fetcher), false);
});

test("DCO enforces each commit independently of a later sign-off or bot exception", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "tessera-dco-repo-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const before = process.cwd();
  const git = (...args: string[]) =>
    execFileSync("git", args, { cwd: root, encoding: "utf8" }).trim();
  git("init", "-q");
  git("config", "user.name", "Contributor");
  git("config", "user.email", "contributor@example.com");
  git("config", "commit.gpgsign", "false");
  git("config", "core.hooksPath", "/dev/null");
  const emptyCommit = (msg: string, ...extra: string[]) =>
    git("commit", "--allow-empty", "-qm", msg, ...extra);
  emptyCommit("base");
  const base = git("rev-parse", "HEAD");
  try {
    process.chdir(root);
    emptyCommit("signed\n\nSigned-off-by: Contributor <contributor@example.com>");
    assert.deepEqual(await checkDco(base, "HEAD"), []);
    emptyCommit("dependency", "--author", `dependabot[bot] <${BOT_EMAIL}>`);
    assert.equal((await checkDco(base, "HEAD", async () => false)).length, 1);
    assert.deepEqual(await checkDco(base, "HEAD", async () => true), []);
    emptyCommit("unsigned human");
    assert.equal((await checkDco(base, "HEAD", async () => true)).length, 1);
    const cliEnv = { ...process.env, GITHUB_EVENT_NAME: "" };
    for (const args of [
      [resolve(before, ".github/scripts/check-dco.ts"), base, "HEAD"],
      [resolve(before, "tools/index.ts"), "ci", "dco", base, "HEAD"],
    ]) {
      const result = spawnSync(process.execPath, args, {
        cwd: root,
        encoding: "utf8",
        env: cliEnv,
      });
      assert.equal(result.status, 1);
      assert.equal(JSON.parse(result.stdout).missing.length, 2);
      assert.match(result.stderr, /::error::.*no Signed-off-by/);
      assert.match(result.stderr, /git commit -s.*CONTRIBUTING.md/);
    }
    emptyCommit("later\n\nSigned-off-by: Contributor <contributor@example.com>");
    assert.equal((await checkDco(base, "HEAD", async () => true)).length, 1);
    emptyCommit("other bot", "--author", "renovate[bot] <renovate@example.com>");
    assert.equal((await checkDco(base, "HEAD", async () => true)).length, 2);
  } finally {
    process.chdir(before);
  }
});

test("Clausecker full notice and tracked shell SPDX headers are enforced", async (t) => {
  const spdx = "// SPDX-License-Identifier: BSD-2-Clause\n";
  const copyrightOnly = "Copyright (c) 2025, 2026 Robert Clausecker <clausecker@zib.de>";
  const withoutDisclaimer = CLAUSECKER_NOTICE.split("THIS SOFTWARE IS PROVIDED")[0];
  const withoutCondition2 = CLAUSECKER_NOTICE.replace(
    /2\. Redistributions[\s\S]*?distribution\./,
    "",
  );
  for (const path of [
    "rust/tessera-order/src/engine/block.rs",
    "go/tessera/internal/engine/block.go",
  ]) {
    assert.deepEqual(checkLicenseHeader(path, await readFile(path, "utf8")), []);
    assert.deepEqual(checkLicenseHeader(path, `${spdx}/* ${CLAUSECKER_NOTICE} */\n`), []);
    for (const incomplete of [copyrightOnly, withoutDisclaimer, withoutCondition2])
      assert.equal(checkLicenseHeader(path, `${spdx}// ${incomplete}\n`).length, 1, path);
  }

  const root = await mkdtemp(join(tmpdir(), "tessera-source-spdx-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const checker = resolve(".github/scripts/check-architecture.ts");
  execFileSync("git", ["init", "-q"], { cwd: root });
  await mkdir(join(root, "go"), { recursive: true });
  await mkdir(join(root, "rust/tessera-order"), { recursive: true });
  for (const target of ["AGENTS.md", "go/AGENTS.md", "README.md", "LICENSE"])
    await writeFile(join(root, target), "placeholder\n");
  await symlink("AGENTS.md", join(root, "CLAUDE.md"));
  await symlink("AGENTS.md", join(root, "go/CLAUDE.md"));
  await symlink("../../README.md", join(root, "rust/tessera-order/README.md"));
  await symlink("../../LICENSE", join(root, "rust/tessera-order/LICENSE"));
  const cases: [string, string, string][] = [
    [
      "bench/helper.sh",
      "#!/usr/bin/env bash\nset -euo pipefail\n",
      "#!/usr/bin/env bash\n# SPDX-License-Identifier: BSD-2-Clause\nset -euo pipefail\n",
    ],
    [
      "fuzz/fuzz_targets/extra.rs",
      "fn main() {}\n",
      "// SPDX-License-Identifier: BSD-2-Clause\nfn main() {}\n",
    ],
    [
      "docs/.vitepress/helper.ts",
      "export const x = 1;\n",
      "// SPDX-License-Identifier: BSD-2-Clause\nexport const x = 1;\n",
    ],
    [
      "docs/.vitepress/theme/components/Extra.vue",
      "<template><div /></template>\n",
      "<!-- SPDX-License-Identifier: BSD-2-Clause -->\n<template><div /></template>\n",
    ],
    [
      "docs/.vitepress/theme/extra.css",
      ".x { color: inherit; }\n",
      "/* SPDX-License-Identifier: BSD-2-Clause */\n.x { color: inherit; }\n",
    ],
  ];
  for (const [rel, invalidSrc] of cases) {
    await mkdir(join(root, dirname(rel)), { recursive: true });
    await writeFile(join(root, rel), invalidSrc);
    execFileSync("git", ["add", rel], { cwd: root });
  }
  const missing = spawnSync(process.execPath, [checker], { cwd: root, encoding: "utf8" });
  assert.equal(missing.status, 1, missing.stderr);
  for (const [rel] of cases)
    assert.ok(missing.stderr.includes(`${rel}:1:1 [license-header]`), missing.stderr);

  for (const [rel, , validSrc] of cases) await writeFile(join(root, rel), validSrc);
  const valid = spawnSync(process.execPath, [checker], { cwd: root, encoding: "utf8" });
  assert.equal(valid.status, 0, valid.stderr);

  await rm(join(root, "go/CLAUDE.md"));
  await rm(join(root, "go/AGENTS.md"));
  const missingBoth = spawnSync(process.execPath, [checker], { cwd: root, encoding: "utf8" });
  assert.equal(missingBoth.status, 1, missingBoth.stderr);
  assert.match(missingBoth.stderr, /go\/CLAUDE\.md:1:1 \[symlink\]/);
});

test("push-benchmark-data retries on latest remote history and fails on fetch errors", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "tessera-push-bench-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const action = await readFile(".github/actions/push-benchmark-data/action.yml", "utf8");
  const script = action
    .split("      run: |\n")[1]
    .split("\n")
    .map((line) => line.slice(8))
    .join("\n");

  const bare = join(root, "remote.git");
  const peer = join(root, "peer");
  const workspace = join(root, "workspace");
  const bin = join(root, "bin");
  await mkdir(join(workspace, "bench/tracking"), { recursive: true });
  await mkdir(join(workspace, "bench/results/growth"), { recursive: true });
  await mkdir(bin, { recursive: true });
  execFileSync("git", ["init", "--bare", "-q", bare]);
  const realGit = execFileSync("which", ["git"], { encoding: "utf8" }).trim();

  await writeFile(join(bin, "gh"), "#!/bin/sh\nexit 0\n");
  await chmod(join(bin, "gh"), 0o755);
  await writeFile(
    join(bin, "git"),
    [
      "#!/usr/bin/env bash",
      "set -euo pipefail",
      // biome-ignore lint/suspicious/noTemplateCurlyInString: POSIX shell parameter expansion
      'if [ "${1:-}" = ls-remote ] && [ "${FAIL_LS_REMOTE:-}" = 1 ]; then exit 128; fi',
      // biome-ignore lint/suspicious/noTemplateCurlyInString: POSIX shell parameter expansion
      'if [ "${1:-}" = fetch ] && [ -f "$ROOT/fail-fetch" ]; then exit 128; fi',
      // biome-ignore lint/suspicious/noTemplateCurlyInString: POSIX shell parameter expansion
      'if [ "${1:-}" = push ] && [ -f "$ROOT/race-once" ]; then',
      '  peer_val=$(cat "$ROOT/race-once")',
      '  rm -f "$ROOT/race-once"',
      '  rm -rf "$PEER" && "$REAL_GIT" clone -q -b benchmark-data "$BARE" "$PEER"',
      '  (cd "$PEER" && "$REAL_GIT" config user.name p && "$REAL_GIT" config user.email p@p &&',
      '    printf "%s\\n" "$peer_val" > peer.txt &&',
      '    "$REAL_GIT" add peer.txt && "$REAL_GIT" commit -qm peer && "$REAL_GIT" push -q origin benchmark-data)',
      // biome-ignore lint/suspicious/noTemplateCurlyInString: POSIX shell parameter expansion
      '  [ "${ARM_FETCH_FAIL:-}" != 1 ] || touch "$ROOT/fail-fetch"',
      "  exit 1",
      "fi",
      'exec "$REAL_GIT" "$@"',
    ].join("\n"),
  );
  await chmod(join(bin, "git"), 0o755);

  await writeFile(
    join(workspace, "bench/tracking/publish.ts"),
    [
      'import { existsSync, readFileSync, writeFileSync } from "node:fs";',
      "const [, , , input] = process.argv;",
      "const value = readFileSync(input, 'utf8').trim();",
      "const peer = existsSync('peer.txt') ? readFileSync('peer.txt', 'utf8').trim() : 'none';",
      "writeFileSync('growth.json', JSON.stringify({ value }) + '\\n');",
      "writeFileSync('comparison.json', JSON.stringify({ value, peer }) + '\\n');",
    ].join("\n"),
  );

  const runAction = async (value: string, extraEnv: Record<string, string> = {}) => {
    await writeFile(join(workspace, "bench/results/growth/growth.json"), `${value}\n`);
    return spawnSync("bash", ["-c", script], {
      cwd: workspace,
      encoding: "utf8",
      env: {
        ...process.env,
        PATH: `${bin}:${process.env.PATH}`,
        ROOT: root,
        BARE: bare,
        PEER: peer,
        REAL_GIT: realGit,
        GH_TOKEN: "token",
        GITHUB_REPOSITORY: "owner/repo",
        GITHUB_WORKSPACE: workspace,
        GITHUB_SHA: "1234567890abcdef",
        TARGET: "growth",
        INPUT: "../growth/growth.json",
        SUMMARY: "memory growth",
        ALLOW_ORPHAN: "false",
        GIT_CONFIG_COUNT: "1",
        GIT_CONFIG_KEY_0: `url.${bare}.insteadOf`,
        GIT_CONFIG_VALUE_0: "https://github.com/owner/repo.git",
        ...extraEnv,
      },
    });
  };
  const showRemote = (file: string) =>
    JSON.parse(
      execFileSync(realGit, ["--git-dir", bare, "show", `benchmark-data:${file}`], {
        encoding: "utf8",
      }),
    );
  const commitCount = () =>
    Number(
      execFileSync(realGit, ["--git-dir", bare, "rev-list", "--count", "benchmark-data"], {
        encoding: "utf8",
      }).trim(),
    );

  // Absent branch fails unless allow-orphan is enabled; transport failure always fails.
  assert.notEqual((await runAction("v1")).status, 0);
  assert.notEqual((await runAction("v1", { ALLOW_ORPHAN: "true", FAIL_LS_REMOTE: "1" })).status, 0);
  const init = await runAction("v1", { ALLOW_ORPHAN: "true" });
  assert.equal(init.status, 0, init.stderr);
  assert.deepEqual(showRemote("comparison.json"), { value: "v1", peer: "none" });
  assert.equal(commitCount(), 1);

  // (c) Genuinely unchanged remote record succeeds without adding a commit.
  const unchanged = await runAction("v1");
  assert.equal(unchanged.status, 0, unchanged.stderr);
  assert.equal(commitCount(), 1);

  // (a) Rejected push + successful fetch regenerates on latest remote history and pushes.
  await writeFile(join(root, "race-once"), "peer-1");
  const retried = await runAction("v2");
  assert.equal(retried.status, 0, retried.stderr);
  assert.deepEqual(showRemote("comparison.json"), { value: "v2", peer: "peer-1" });
  assert.equal(commitCount(), 3);

  // (b) Rejected push + failed fetch fails non-zero without reporting publication.
  await writeFile(join(root, "race-once"), "peer-2");
  const failedFetch = await runAction("v3", { ARM_FETCH_FAIL: "1" });
  assert.notEqual(failedFetch.status, 0);
  assert.deepEqual(showRemote("comparison.json"), { value: "v2", peer: "peer-1" });
  assert.equal(
    execFileSync(realGit, ["--git-dir", bare, "show", "benchmark-data:peer.txt"], {
      encoding: "utf8",
    }).trim(),
    "peer-2",
  );
});
