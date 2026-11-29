// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { test } from "node:test";
import { catalog, criterionId, type Execution, type Operation } from "./catalog.ts";
import { validateGoInventory } from "./release.ts";

function inventory(operation: Operation) {
  const executions: Execution[] =
    operation.kind === "sort" || operation.kind === "argsort" ? ["serial", "t1", "t4"] : ["serial"];
  const listed = executions.flatMap((execution) => [
    `go-tessera/${execution}\tstable\t${catalog.types
      .filter((ty) => ty.id !== "row_u64")
      .map((ty) => ty.id)
      .join(",")}\tdirect route`,
    `go-tessera/${execution}\tstable\trow_u64\tkeyed route`,
  ]);
  // These genuine opponent declines must not weaken the Go library's promise:
  // pdqsort has no argsort or float route; radsort has no full-width u128 route.
  if (operation.kind === "sort") {
    listed.push("go-pdqsort/serial\tunstable\tu32,u64\tpdqsort.Slice");
    listed.push("go-radsort/serial\tstable\tu32,u64,f64\tradsort.SortKey");
  }
  const timed = executions.flatMap((execution) =>
    catalog.types.flatMap(({ id: ty }) =>
      ["random", "d16"].map((distribution) =>
        criterionId({ ty, distribution, len: 32, operation }, execution, "go"),
      ),
    ),
  );
  return { listed, timed };
}

test("Go smoke requires every promised library type and execution, allowing opponent declines", () => {
  for (const operation of [
    { kind: "sort" },
    { kind: "argsort" },
    { kind: "select_nth", index: 16 },
    { kind: "partition-buckets", bucket_count: 17 },
  ] satisfies Operation[]) {
    const { listed, timed } = inventory(operation);
    validateGoInventory(operation, listed.join("\n"), timed.join("\n"));
  }
});

test("one missing keyed argsort route fails either smoke inventory", () => {
  const operation = { kind: "argsort" } as const;
  const { listed, timed } = inventory(operation);
  for (const execution of ["serial", "t4"]) {
    const missingRoute = listed.filter(
      (line) => !line.startsWith(`go-tessera/${execution}\tstable\trow_u64\t`),
    );
    assert.throws(
      () => validateGoInventory(operation, missingRoute.join("\n"), timed.join("\n")),
      new RegExp(`Comparison inventory omits.*go-tessera/${execution}/argsort/row_u64`),
    );
    const id = `go/argsort/row_u64/random/32/s1/${execution}`;
    assert.throws(
      () =>
        validateGoInventory(
          operation,
          listed.join("\n"),
          timed.filter((value) => value !== id).join("\n"),
        ),
      new RegExp(`Shared Criterion inventory omits.*${id}`),
    );
  }
});
