// SPDX-License-Identifier: BSD-2-Clause

import { resolve } from "node:path";
import { type Command, InvalidArgumentError } from "commander";
import { CONTINUOUS_SHARDS, GO_CONTINUOUS_SHARDS } from "../bench/continuous/paired.ts";
import { type SubmissionOptions, submitContinuous } from "../bench/continuous/runner.ts";
import { readPrepared } from "../bench/local/model.ts";
import { compareLocal, comparePrepared } from "../bench/local/runner.ts";
import { loadPlan } from "../bench/plan.ts";
import { repositoryRoot, resultDirectory, runTask } from "../bench/process.ts";
import { parseLogicalCpu } from "./experiments.ts";

/** Decode a complete-case partition; the runner owns inventory assignment. */
export function parseShard(value: string) {
  const match = /^([1-9]\d*)\/([1-9]\d*)$/.exec(value);
  if (!match || Number(match[1]) > Number(match[2]) || Number(match[2]) > 64)
    throw new InvalidArgumentError("expected index/count with 1 <= index <= count <= 64");
  return { index: Number(match[1]), count: Number(match[2]) };
}

export function hostedMatrix(cases: number, cap: number) {
  const count = Math.min(cases, cap);
  return {
    include: Array.from({ length: count }, (_, index) => ({
      shard: `${index + 1}/${count}`,
      artifact: `paired-${index + 1}`,
    })),
  };
}

/** Register the build, measurement and JSON-only publication stages. */
export function continuousCommands(program: Command) {
  const continuous = program
    .command("continuous")
    .description("Prepare, measure and submit continuous revision comparisons");
  continuous
    .command("matrix")
    .description("Print the hosted measurement matrix without building or timing")
    .option("--prepared <directory>", "size the matrix from its frozen inventory")
    .action(async ({ prepared }: { prepared?: string }) => {
      const pair = prepared ? await readPrepared(prepared) : undefined;
      console.log(
        JSON.stringify(
          hostedMatrix(
            pair?.cases.length ?? CONTINUOUS_SHARDS,
            pair?.go ? GO_CONTINUOUS_SHARDS : CONTINUOUS_SHARDS,
          ),
        ),
      );
    });
  continuous
    .command("prepare [revision]")
    .description("Freeze a revision pair without timing (baseline: HEAD; plan: continuous)")
    .option("--plan <name-or-file>", "JSON/TOML selection or local/continuous preset", "continuous")
    .option("--out <directory>", "new prepared directory (default: bench/results/<timestamp>)")
    .option("--language <language>", "rust or go", "rust")
    .action(
      async (
        baseline: string | undefined,
        options: { plan: string; out?: string; language: string },
      ) => {
        const plan = await loadPlan(options.plan);
        const root = await repositoryRoot();
        const out = resultDirectory(root, options.out);
        if (options.language !== "go" && options.language !== "rust")
          throw new Error("Unsupported benchmark language");
        const language = options.language;
        const comparison = {
          root,
          baseline: baseline ?? "HEAD",
          plan: language === "go" ? { ...plan, implementations: ["go-tessera"] } : plan,
          out,
          language,
          prepareOnly: true,
        } as const;
        await compareLocal(comparison, (operation) =>
          runTask(out, Boolean(program.opts().verbose), operation),
        );
      },
    );
  continuous
    .command("measure <directory>")
    .description("Measure and report a frozen revision pair without compiling")
    .option("--out <directory>", "new result directory (default: bench/results/<timestamp>)")
    .option("--cpu <list>", "pin measurement to a CPU list (Linux)", parseLogicalCpu)
    .option("--shard <index/count>", "measure one complete-case partition", parseShard)
    .action(
      async (
        directory: string,
        options: {
          out?: string;
          cpu?: string;
          shard?: { index: number; count: number };
        },
      ) => {
        const root = await repositoryRoot();
        const out = resultDirectory(root, options.out);
        await runTask(out, Boolean(program.opts().verbose), () =>
          comparePrepared({
            root,
            prepared: resolve(directory),
            out,
            cpu: options.cpu,
            shard: options.shard,
          }),
        );
      },
    );
  continuous
    .command("submit")
    .description("Upload complete paired shards; never executes measured code")
    .requiredOption("--prepared <directory>", "this run’s prepared revision pair")
    .requiredOption("--artifacts <directory>", "downloaded paired-* artifact directories")
    .requiredOption("--hash <sha>", "exact measured source commit")
    .requiredOption("--base-hash <sha>", "exact same-run baseline commit")
    .requiredOption("--project <id>", "Bencher project")
    .requiredOption("--out <directory>", "new report directory")
    .option("--pr <number>", "record under pr-N rather than main")
    .option("--language <language>", "rust or go", "rust")
    .action(async (options: SubmissionOptions) => {
      const out = resolve(options.out);
      await runTask(out, Boolean(program.opts().verbose), () =>
        submitContinuous({ ...options, out, artifacts: resolve(options.artifacts) }),
      );
    });
}
