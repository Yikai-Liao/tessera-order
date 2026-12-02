<!-- SPDX-License-Identifier: BSD-2-Clause -->
<script setup lang="ts">
import { computed } from "vue";
import { bucketColor, recordLabel } from "../palette";
import { useStepper } from "../useStepper";

// One stable counting pass, as in `counting_pass` in tile.rs: histogram,
// exclusive prefix sum, then scatter into a second buffer.
const BUCKETS = 4;
const keys = [31, 12, 7, 25, 14, 38, 3, 19, 22, 11, 30, 16];
const digit = (key: number) => Math.floor(key / 10);

type Phase = "histogram" | "prefix" | "scatter" | "done";
interface Frame {
  phase: Phase;
  caption: string;
  counts: number[];
  cursor: number[] | null;
  output: (number | null)[];
  reading: number | null;
  bucket: number | null;
  wrote: number | null;
}

const frames = computed<Frame[]>(() => {
  const out: Frame[] = [];
  const counts = new Array(BUCKETS).fill(0);
  const output: (number | null)[] = new Array(keys.length).fill(null);
  const push = (f: Omit<Frame, "counts" | "output"> & { cursor: number[] | null }) =>
    out.push({
      ...f,
      counts: [...counts],
      output: [...output],
      cursor: f.cursor ? [...f.cursor] : null,
    });
  push({
    phase: "histogram",
    caption:
      "The digit is the tens place, so there are four buckets. First, count how many keys fall in each bucket.",
    cursor: null,
    reading: null,
    bucket: null,
    wrote: null,
  });
  keys.forEach((key, i) => {
    counts[digit(key)]++;
    push({
      phase: "histogram",
      caption: `Key ${key} has digit ${digit(key)}: bucket ${digit(key)} now counts ${counts[digit(key)]}.`,
      cursor: null,
      reading: i,
      bucket: digit(key),
      wrote: null,
    });
  });
  const cursor = new Array(BUCKETS).fill(0);
  let sum = 0;
  for (let b = 0; b < BUCKETS; b++) {
    cursor[b] = sum;
    sum += counts[b];
    push({
      phase: "prefix",
      caption: `Bucket ${b} starts at output position ${cursor[b]}: the number of keys in the buckets before it.`,
      cursor: cursor.map((c, i) => (i <= b ? c : NaN)),
      reading: null,
      bucket: b,
      wrote: null,
    });
  }
  keys.forEach((key, i) => {
    const b = digit(key);
    const slot = cursor[b]++;
    output[slot] = i;
    push({
      phase: "scatter",
      caption: `Key ${key} goes to position ${slot}, and bucket ${b}'s cursor moves to ${cursor[b]}. Reading the input front to back keeps equal digits in input order.`,
      cursor,
      reading: i,
      bucket: b,
      wrote: slot,
    });
  });
  push({
    phase: "done",
    caption:
      "Every key is grouped by its digit, and within a group the input order is kept: the pass is stable. It needed an output buffer as large as the input.",
    cursor,
    reading: null,
    bucket: null,
    wrote: null,
  });
  return out;
});

const stepper = useStepper(computed(() => frames.value.length));
const frame = computed(() => frames.value[stepper.index.value]);

const phases: { number?: number; label: string; phase: Phase }[] = [
  { number: 1, label: "Histogram", phase: "histogram" },
  { number: 2, label: "Prefix sum", phase: "prefix" },
  { number: 3, label: "Scatter", phase: "scatter" },
  { label: "Done", phase: "done" },
];
const phaseStart = (i: number) => frames.value.findIndex((f) => f.phase === phases[i].phase);
const activePhase = computed(() => phases.findIndex((p) => p.phase === frame.value.phase));

const HISTOGRAM_AT = 1;
const PREFIX_AT = HISTOGRAM_AT + keys.length;
const SCATTER_AT = PREFIX_AT + BUCKETS;
function seekInput(i: number) {
  const scatter = SCATTER_AT + i;
  const histogram = HISTOGRAM_AT + i;
  const useScatter =
    (frame.value.phase === "scatter" && stepper.index.value !== scatter) ||
    stepper.index.value === histogram;
  stepper.seek(useScatter ? scatter : histogram);
}
const seekSlot = (slot: number) => stepper.seek(frames.value.findIndex((f) => f.wrote === slot));

function onKey(event: KeyboardEvent) {
  if (event.key === "ArrowRight") stepper.step(1);
  else if (event.key === "ArrowLeft") stepper.step(-1);
  else if (event.key === " ") stepper.toggle();
  else return;
  event.preventDefault();
}

const CW = 40;
const LEFT = 92;
const width = LEFT + keys.length * CW + 12;
</script>

<template>
  <figure class="tsr-figure">
    <div class="tsr-bar">
      <ol class="tsr-phases">
        <li v-for="(p, i) in phases" :key="p.label">
          <button type="button" :class="{ active: i === activePhase, past: i < activePhase }" @click="stepper.seek(phaseStart(i))">
            <span v-if="p.number" class="number">{{ p.number }}</span>{{ p.label }}
          </button>
        </li>
      </ol>
      <!-- biome-ignore lint/a11y/noNoninteractiveTabindex: the toolbar takes focus to receive the arrow-key and space shortcuts. -->
      <div class="tsr-steps" role="toolbar" tabindex="0" aria-label="Steps: arrow keys step, space plays" @keydown="onKey">
        <button type="button" class="tsr-button" aria-label="Previous step" title="Previous step (←)" @click="stepper.step(-1)">◀</button>
        <button type="button" class="tsr-button tsr-next" title="Next step (→)" @click="stepper.step(1)">Next ▶</button>
        <button type="button" class="tsr-button tsr-play" :title="stepper.playing.value ? 'Pause (space)' : 'Play (space)'" @click="stepper.toggle">
          {{ stepper.playing.value ? "Pause" : "Play" }}
        </button>
      </div>
    </div>

    <div class="tsr-captions" aria-live="polite">
      <p v-for="(f, i) in frames" :key="i" :class="{ current: f === frame }" :aria-hidden="f !== frame">{{ f.caption }}</p>
    </div>

    <svg :viewBox="`0 0 ${width} 256`" :width="width" role="img" aria-label="Counting pass: input, bucket counters and output buffer">
      <text x="0" y="38" font-size="12">Input</text>
      <!-- biome-ignore lint/a11y/noStaticElementInteractions: pointer shortcuts; the step toolbar and its keys reach every step. -->
      <g v-for="(key, i) in keys" :key="`in${i}`" class="tsr-cell tsr-jump" @click="seekInput(i)">
        <text :x="LEFT + i * CW + CW / 2" y="12" text-anchor="middle" font-size="9" :font-weight="frame.reading === i ? 700 : 400" :style="{ fill: frame.reading === i ? 'var(--tsr-focus)' : 'var(--vp-c-text-2)' }">{{ i }}</text>
        <rect :x="LEFT + i * CW + 2" y="18" :width="CW - 4" height="36" rx="5" :fill="frame.output.includes(i) ? 'var(--tsr-stale)' : bucketColor(digit(key), BUCKETS)" :stroke="frame.reading === i ? 'var(--tsr-focus)' : 'none'" stroke-width="2.5" />
        <text :x="LEFT + i * CW + CW / 2" y="37" text-anchor="middle" font-size="13" font-weight="600" :style="{ fill: frame.output.includes(i) ? 'var(--vp-c-text-3)' : 'var(--tsr-ink)' }">{{ key }}</text>
        <text :x="LEFT + i * CW + CW / 2" y="49" text-anchor="middle" font-size="9" :style="{ fill: frame.output.includes(i) ? 'var(--vp-c-text-3)' : 'var(--tsr-ink)' }">{{ recordLabel(i) }}</text>
      </g>

      <text x="0" y="102" font-size="12">Buckets</text>
      <!-- biome-ignore lint/a11y/noStaticElementInteractions: pointer shortcuts; the step toolbar and its keys reach every step. -->
      <g v-for="b in BUCKETS" :key="`b${b}`" class="tsr-jump" @click="stepper.seek(PREFIX_AT + b - 1)">
        <rect :x="LEFT + (b - 1) * 120 + 2" y="78" width="112" height="44" rx="6" fill="transparent" :stroke="frame.bucket === b - 1 ? 'var(--vp-c-brand-1)' : 'var(--tsr-line)'" :stroke-width="frame.bucket === b - 1 ? 2.5 : 1" />
        <rect :x="LEFT + (b - 1) * 120 + 8" y="86" width="12" height="12" rx="3" :fill="bucketColor(b - 1, BUCKETS)" />
        <text :x="LEFT + (b - 1) * 120 + 26" y="96" font-size="11">digit {{ b - 1 }}</text>
        <text :x="LEFT + (b - 1) * 120 + 8" y="115" font-size="11">
          count {{ frame.counts[b - 1] }}<tspan v-if="frame.cursor && !Number.isNaN(frame.cursor[b - 1])"> · next {{ frame.cursor[b - 1] }}</tspan>
        </text>
      </g>

      <text x="0" y="178" font-size="12">Output</text>
      <text x="0" y="192" font-size="10" opacity="0.7">n slots</text>
      <!-- biome-ignore lint/a11y/noStaticElementInteractions: pointer shortcuts; the step toolbar and its keys reach every step. -->
      <g v-for="(id, slot) in frame.output" :key="`out${slot}`" class="tsr-cell tsr-jump" @click="seekSlot(slot)">
        <rect :x="LEFT + slot * CW + 2" y="158" :width="CW - 4" height="36" rx="5" :fill="id === null ? 'transparent' : bucketColor(digit(keys[id]), BUCKETS)" :stroke="frame.wrote === slot ? 'var(--vp-c-text-1)' : id === null ? 'var(--tsr-line)' : 'none'" :stroke-width="frame.wrote === slot ? 2.5 : 1" :stroke-dasharray="id === null ? '3 3' : undefined" />
        <template v-if="id !== null">
          <text :x="LEFT + slot * CW + CW / 2" y="177" text-anchor="middle" font-size="13" font-weight="600" style="fill: var(--tsr-ink)">{{ keys[id] }}</text>
          <text :x="LEFT + slot * CW + CW / 2" y="189" text-anchor="middle" font-size="9" style="fill: var(--tsr-ink)">{{ recordLabel(id) }}</text>
        </template>
        <text :x="LEFT + slot * CW + CW / 2" y="210" text-anchor="middle" font-size="9" opacity="0.6">{{ slot }}</text>
      </g>
      <text :x="LEFT" y="242" font-size="11" opacity="0.8">This n-record buffer is what Tessera avoids.</text>
    </svg>
    <div class="tsr-legend"><span>Tap an input cell, bucket or output slot to jump there; ← → step.</span></div>
  </figure>
</template>
