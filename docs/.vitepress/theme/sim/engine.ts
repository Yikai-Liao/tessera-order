// SPDX-License-Identifier: BSD-2-Clause
// Runs the engine's own block partition and tile planner, compiled to
// WebAssembly from `rust/tessera-trace`, and decodes their outputs.

export type Event =
  | { kind: "begin"; len: number; blockSize: number; buckets: number; scratchBlocks: number }
  | { kind: "writer"; bucket: number; physical: number }
  | { kind: "scatter"; input: number; bucket: number; physical: number; slot: number }
  | { kind: "source"; bucket: number; physical: number; len: number }
  | { kind: "final"; physical: number }
  | { kind: "relocate"; source: number; from: number; to: number }
  | { kind: "transfer"; source: number; physical: number; start: number; overlapped: boolean }
  | { kind: "band"; bucket: number; start: number; len: number };

export interface Partition {
  events: Event[];
  output: number[];
}

export interface Digit {
  shift: number;
  width: number;
}

export type TileLeaf = "done" | "insertion" | "msd" | "lsd";

export interface Engine {
  partition(keys: readonly number[], radix: number, blockSize: number, divisor: number): Partition;
  topWindow(remaining: bigint, width: number): { digit: Digit; window: bigint } | null;
  planDigits(varying: bigint, tableWidth: number, records?: number, simdMsd?: boolean): Digit[];
  chooseTileLeaf(
    records: number,
    varying: bigint,
    tableWidth: number,
    recordBytes: number,
    simdMsd?: boolean,
  ): TileLeaf;
}

interface Exports {
  memory: WebAssembly.Memory;
  keys(len: number): number;
  partition(radix: number, blockSize: number, divisor: number): number;
  top_window(remainingLo: bigint, remainingHi: bigint, width: number): number;
  plan_tile(
    records: number,
    varyingLo: bigint,
    varyingHi: bigint,
    tableWidth: number,
    recordBytes: number,
    simdMsd: number,
  ): number;
  events(): number;
}

const WORDS = 5;
const MAX_U128 = (1n << 128n) - 1n;
const LEAVES: readonly TileLeaf[] = ["done", "insertion", "msd", "lsd"];

function split128(v: bigint): [bigint, bigint] {
  if (v < 0n || v > MAX_U128) throw new RangeError("mask must fit in u128");
  return [BigInt.asUintN(64, v), BigInt.asUintN(64, v >> 64n)];
}

function decode(w: Uint32Array, at: number): Event {
  const [tag, a, b, c, d] = w.subarray(at, at + WORDS);
  switch (tag) {
    case 0:
      return { kind: "begin", len: a, blockSize: b, buckets: c, scratchBlocks: d };
    case 1:
      return { kind: "writer", bucket: a, physical: b };
    case 2:
      return { kind: "scatter", input: a, bucket: b, physical: c, slot: d };
    case 3:
      return { kind: "source", bucket: a, physical: b, len: c };
    case 4:
      return { kind: "final", physical: a };
    case 5:
      return { kind: "relocate", source: a, from: b, to: c };
    case 6:
      return { kind: "transfer", source: a, physical: b, start: c, overlapped: d !== 0 };
    case 7:
      return { kind: "band", bucket: a, start: b, len: c };
    default:
      throw new Error(`unknown event tag ${tag}`);
  }
}

/** Instantiates the engine from the bytes of `tessera_trace.wasm`. */
export async function instantiate(bytes: BufferSource): Promise<Engine> {
  const { instance } = await WebAssembly.instantiate(bytes);
  const wasm = instance.exports as unknown as Exports;
  const queryTile = (n: number, v: bigint, w: number, bytesPerRec: number, simd: boolean) => {
    const [lo, hi] = split128(v);
    const len = wasm.plan_tile(n >>> 0, lo, hi, w, bytesPerRec >>> 0, simd ? 1 : 0);
    const out = new Uint32Array(wasm.memory.buffer, wasm.events(), len);
    const digits: Digit[] = [];
    for (let i = 1; i < len; i += 2) digits.push({ shift: out[i], width: out[i + 1] });
    return { leaf: LEAVES[out[0]], digits };
  };
  return {
    partition(keys, radix, blockSize, divisor) {
      const input = wasm.keys(keys.length);
      new Uint32Array(wasm.memory.buffer, input, keys.length).set(keys);
      const words = wasm.partition(radix, blockSize, divisor);
      const log = new Uint32Array(wasm.memory.buffer, wasm.events(), words);
      const events: Event[] = [];
      for (let at = 0; at < words; at += WORDS) events.push(decode(log, at));
      return {
        events,
        output: Array.from(new Uint32Array(wasm.memory.buffer, input, keys.length)),
      };
    },
    topWindow(remaining, width) {
      const [lo, hi] = split128(remaining);
      const words = wasm.top_window(lo, hi, width);
      if (!words) return null;
      const o = new Uint32Array(wasm.memory.buffer, wasm.events(), words);
      const window =
        BigInt(o[2]) | (BigInt(o[3]) << 32n) | (BigInt(o[4]) << 64n) | (BigInt(o[5]) << 96n);
      return { digit: { shift: o[0], width: o[1] }, window };
    },
    planDigits: (varying, tableWidth, records = 0xffff_ffff, simdMsd = false) =>
      queryTile(records, varying, tableWidth, 0, simdMsd).digits,
    chooseTileLeaf: (records, varying, tableWidth, recordBytes, simdMsd = false) =>
      queryTile(records, varying, tableWidth, recordBytes, simdMsd).leaf,
  };
}

const cached = new Map<string, Promise<Engine>>();

/** Loads and shares one WebAssembly figure engine per URL across site components. */
export function loadEngine(url: string): Promise<Engine> {
  let pending = cached.get(url);
  if (!pending) {
    pending = fetch(url)
      .then((r) => (r.ok ? r.arrayBuffer() : Promise.reject(new Error(`HTTP ${r.status}`))))
      .then(instantiate)
      .catch((err) => {
        cached.delete(url);
        throw err;
      });
    cached.set(url, pending);
  }
  return pending;
}
