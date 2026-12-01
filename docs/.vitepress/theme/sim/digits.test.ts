// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { instantiate } from "./engine.ts";

// `bun run docs:test` builds `tessera_trace.wasm` first.
const engine = await instantiate(readFileSync(new URL("tessera_trace.wasm", import.meta.url)));

function optimalDigitCost(bits: bigint, width: number): { passes: number; slots: number } {
  if (bits === 0n) return { passes: 0, slots: 0 };
  const high = bits.toString(2).length;
  let best = { passes: Number.POSITIVE_INFINITY, slots: Number.POSITIVE_INFINITY };
  for (let span = 1; span <= Math.min(width, high); span++) {
    const remaining = bits & ~(((1n << BigInt(span)) - 1n) << BigInt(high - span));
    const sub = optimalDigitCost(remaining, width);
    const passes = sub.passes + 1;
    const slots = sub.slots + (1 << span);
    if (passes < best.passes || (passes === best.passes && slots < best.slots)) {
      best = { passes, slots };
    }
  }
  return best;
}

test("top_window snaps constant low bits out of the window", () => {
  assert.equal(engine.topWindow(0n, 8), null);
  const compact = engine.topWindow(0x010cn, 8)!;
  assert.deepEqual(compact.digit, { shift: 2, width: 7 });
  assert.equal(0x010cn & ~compact.window, 0n);

  const high128 = (1n << 127n) | 1n;
  const top = engine.topWindow(high128, 14)!;
  assert.deepEqual(top.digit, { shift: 127, width: 1 });
  assert.equal(high128 & ~top.window, 1n);
});

test("short flat plans balance shifted runs and sparse bits", () => {
  for (const shift of [0n, 17n, 96n]) {
    const plan = engine.planDigits(0xfffffn << shift, 14);
    assert.deepEqual(
      plan.map((digit) => digit.width),
      [10, 10],
    );
    assert.equal(engine.chooseTileLeaf(8192, 0xfffffn << shift, 14, 16), "lsd");
  }
  // Compare against an independent exhaustive oracle so exact-fit lower digits
  // cannot be silently dropped into MSD.
  for (let mask = 1n; mask < 256n; mask++) {
    const optimum = optimalDigitCost(mask, 3);
    const plan = engine.planDigits(mask, 3);
    const leaf = engine.chooseTileLeaf(1024, mask, 3, 16);
    let covered = 0n;
    let slots = 0;
    for (const digit of plan) {
      const bits = ((1n << BigInt(digit.width)) - 1n) << BigInt(digit.shift);
      assert.equal(covered & bits, 0n);
      assert.ok(digit.width <= 3);
      covered |= bits;
      slots += 1 << digit.width;
    }
    if (optimum.passes <= 2) {
      assert.equal(leaf, "lsd");
      assert.equal(plan.length, optimum.passes);
      assert.equal(slots, optimum.slots);
      assert.equal(covered & mask, mask);
    } else {
      assert.equal(leaf, "msd");
      assert.equal(plan.length, 1);
      assert.notEqual(covered & mask, 0n);
    }
  }
  // Exact-fit lower digit (width === tableWidth) must stay a two-pass LSD plan.
  const exactFit = (1n << 11n) | (1n << 5n) | 1n;
  assert.equal(engine.chooseTileLeaf(1024, exactFit, 6, 2), "lsd");
  assert.deepEqual(engine.planDigits(exactFit, 6), [
    { shift: 11, width: 1 },
    { shift: 0, width: 6 },
  ]);
  const sparse = (1n << 127n) | 1n;
  assert.deepEqual(engine.planDigits(sparse, 14), [
    { shift: 127, width: 1 },
    { shift: 0, width: 1 },
  ]);
});

test("wide tiles partition without sampling and short tiles retain 64-bit byte thresholds", () => {
  const varying = (1n << 64n) - 1n;
  assert.equal(engine.chooseTileLeaf(1024, varying, 12, 8), "msd");
  assert.equal(engine.chooseTileLeaf(8192, 0n, 14, 8), "done");
  assert.equal(engine.chooseTileLeaf(24, varying, 6, 8), "insertion");
  assert.equal(engine.chooseTileLeaf(24, varying, 6, 128), "msd");
  assert.deepEqual(engine.planDigits(varying, 12), [{ shift: 52, width: 12 }]);

  // Direct-key SIMD MSD overrides a two-pass LSD split only when one top digit
  // provides at least one bucket per record with fewer table slots.
  const bits25 = (1n << 25n) - 1n;
  assert.equal(engine.chooseTileLeaf(8192, bits25, 13, 4, false), "lsd");
  assert.deepEqual(engine.planDigits(bits25, 13, 8192, false), [
    { shift: 12, width: 13 },
    { shift: 0, width: 12 },
  ]);
  assert.equal(engine.chooseTileLeaf(8192, bits25, 13, 4, true), "msd");
  assert.deepEqual(engine.planDigits(bits25, 13, 8192, true), [{ shift: 12, width: 13 }]);
  assert.equal(engine.chooseTileLeaf(8192, (0xffn << 24n) | 0xffn, 13, 4, true), "lsd");
  assert.equal(engine.chooseTileLeaf(8192, (1n << 16n) - 1n, 13, 4, true), "lsd");
});
