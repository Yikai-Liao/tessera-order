// SPDX-License-Identifier: BSD-2-Clause

import type { Command } from "commander";
import { runTitleCheck } from "../.github/scripts/check_pr_title.ts";
import { runDcoCheck } from "../.github/scripts/check-dco.ts";
import { routeChanges } from "../.github/scripts/ci_changes.ts";
import { readTagNotes, verifyRelease } from "../.github/scripts/release.ts";
import { repositoryRoot, resultDirectory, runTask } from "../bench/process.ts";
import { checkImplementations } from "../bench/release.ts";
import { fetchNative } from "../bench/rust/native/fetch.ts";

/** Register repository checks and native-source operations, not CI scheduling policy. */
export function repositoryCommands(program: Command) {
  const ci = program
    .command("ci")
    .description("Reproduce harness, change routing, PR title and DCO checks");
  ci.command("check")
    .description("Run comparison harness checks, not a performance experiment")
    .option("--go", "verify mixed Rust and Go cases without timing")
    .option("--native", "include native adapters and verify sequential linkage (Linux)")
    .option("--out <directory>", "new result directory (default: bench/results/<timestamp>)")
    .action(async (options: { native?: boolean; go?: boolean; out?: string }) => {
      const root = await repositoryRoot();
      const out = resultDirectory(root, options.out);
      await runTask(out, Boolean(program.opts().verbose), () =>
        checkImplementations(root, out, Boolean(options.native), options.go),
      );
    });
  ci.command("changes")
    .option("--base <commit>", "base commit; unavailable history checks every language")
    .option("--head <commit>", "head commit", "HEAD")
    .option("--out <file>", "append GitHub Actions key=value outputs")
    .action(async (options: { base?: string; head: string; out?: string }) => {
      console.log(JSON.stringify(await routeChanges(options.base, options.head, options.out)));
    });
  ci.command("title [title]")
    .description("Validate a squash title (default: PR_TITLE)")
    .action((title?: string) => {
      runTitleCheck(title ?? process.env.PR_TITLE ?? "");
    });
  ci.command("dco <base> <head>")
    .description("Check sign-offs; authenticated Dependabot exceptions fail closed")
    .action(async (base: string, head: string) => {
      await runDcoCheck(base, head);
    });

  program
    .command("native")
    .description("Manage pinned native benchmark sources")
    .command("fetch")
    .description("Fetch and verify archives, licenses and source trees")
    .action(async () => console.log(JSON.stringify(await fetchNative(await repositoryRoot()))));

  const release = program
    .command("release")
    .description("Validate release inputs without publishing");
  release
    .command("verify")
    .requiredOption("--tag <tag>", "release tag")
    .option("--commit <commit>", "commit the release tag must point at")
    .option("--check-published", "verify embedded Rust crate is published on crates.io")
    .action(async (options: { tag: string; commit?: string; checkPublished?: boolean }) =>
      console.log(
        JSON.stringify(
          await verifyRelease(options.tag, await repositoryRoot(), {
            commit: options.commit,
            checkPublished: Boolean(options.checkPublished),
          }),
        ),
      ),
    );
  release
    .command("notes")
    .description("Print the release notes held in an annotated tag's message")
    .requiredOption("--tag <tag>", "release tag")
    .option("--commit <commit>", "commit the tag must point at")
    .action(async (options: { tag: string; commit?: string }) => {
      process.stdout.write(readTagNotes(options.tag, await repositoryRoot(), options.commit));
    });
}
