<!-- SPDX-License-Identifier: BSD-2-Clause -->
<script setup lang="ts">
import { computed, ref } from "vue";
import { bucketColor } from "../palette";
import type { Digit, Engine } from "../sim/engine";
import { useFigureEngine } from "../useFigureEngine";

const props = defineProps<{ loader?: () => Promise<Engine> }>();

const BITS = 32;
const RECORDS = 8192;
const RECORD_BYTES = 4;
const varying = ref((1n << 32n) - 1n);
const width = ref(14);
const simdMsd = ref(true);

const { engine, failed } = useFigureEngine(props.loader);

const decision = computed(() =>
  engine.value
    ? {
        digits: engine.value.planDigits(varying.value, width.value, RECORDS, simdMsd.value),
        leaf: engine.value.chooseTileLeaf(
          RECORDS,
          varying.value,
          width.value,
          RECORD_BYTES,
          simdMsd.value,
        ),
      }
    : null,
);
const tileLeafLabel = computed(() =>
  decision.value
    ? ({ done: "already ordered", insertion: "insertion sort", msd: "MSD", lsd: "LSD" })[
        decision.value.leaf
      ]
    : "",
);
const presets: [string, bigint][] = [
  ["all 32 bits", (1n << 32n) - 1n],
  ["low 25 bits", (1n << 25n) - 1n],
  ["low 20 bits", (1n << 20n) - 1n],
  ["two bytes with a gap", 0xff00ffn],
  ["scattered", 0x80f0_0f01n],
];

function toggle(bit: number) {
  varying.value ^= 1n << BigInt(bit);
}
const isSet = (bit: number) => ((varying.value >> BigInt(bit)) & 1n) === 1n;

const tileLeafReason = computed(() => {
  if (!decision.value) return "";
  if (varying.value === 0n) return "No key bits vary, so no pass is needed.";
  if (decision.value.leaf === "lsd") {
    return "At most two flat passes finish this tile; their split minimizes table slots.";
  }
  return simdMsd.value
    ? "One top-digit partition exposes child variation. Direct-key SIMD finishing is a whole-tile option only when every bucket fits within the overlap limit; if any bucket exceeds it, buckets finish ordinarily by insertion or nested tile plans."
    : "One top-digit partition exposes child variation, and each bucket finishes ordinarily by insertion or nested tile plans with SIMD finishing unavailable.";
});
/** Fixed windows of the full width from the top bit down, for comparison. */
const fixed = computed<Digit[]>(() => {
  const out: Digit[] = [];
  let remaining = varying.value;
  while (remaining !== 0n) {
    const high = remaining.toString(2).length - 1;
    const low = Math.max(0, high + 1 - width.value);
    out.push({ shift: low, width: high - low + 1 });
    remaining &= ~(((1n << BigInt(high - low + 1)) - 1n) << BigInt(low));
  }
  return out;
});
const slots = (digits: Digit[]) => digits.reduce((sum, d) => sum + 2 ** d.width, 0);

const CW = 19;
const LEFT = 80;
const svgWidth = LEFT + BITS * CW + 8;
const xOf = (bit: number) => LEFT + (BITS - 1 - bit) * CW;
</script>

<template>
  <figure class="tsr-figure">
    <div class="tsr-input">
      <label>
        Widest digit (cursor table): {{ width }} bits
        <input v-model.number="width" type="range" min="6" max="14" />
      </label>
      <label>
        <input v-model="simdMsd" type="checkbox" />
        Direct-key SIMD MSD (8+ lanes)
      </label>
      <span>Presets:</span>
      <button v-for="[name, mask] in presets" :key="name" type="button" class="preset" @click="varying = mask">
        {{ name }}
      </button>
    </div>
    <p v-if="!decision" class="tsr-caption" :role="failed ? 'alert' : 'status'">
      {{ failed ? "The figure engine failed to load." : "Loading the figure engine…" }}
    </p>
    <template v-else>
      <svg :viewBox="`0 0 ${svgWidth} 168`" :width="svgWidth" role="img" aria-label="Digit plan over 32 key bits">
        <text x="0" y="24" font-size="11">varying</text>
        <text x="0" y="36" font-size="9" opacity="0.6">click a bit</text>
        <!-- biome-ignore lint/a11y/useSemanticElements: SVG has no `<button>`; the group takes its role. -->
        <g
          v-for="bit in BITS"
          :key="bit"
          role="button"
          tabindex="0"
          :aria-label="`Toggle bit ${bit - 1}`"
          :aria-pressed="isSet(bit - 1)"
          style="cursor: pointer"
          @click="toggle(bit - 1)"
          @keydown.enter.space.prevent="toggle(bit - 1)"
        >
          <rect
            :x="xOf(bit - 1) + 1"
            y="12"
            :width="CW - 2"
            height="26"
            rx="3"
            :fill="isSet(bit - 1) ? 'var(--vp-c-brand-soft)' : 'transparent'"
            :stroke="isSet(bit - 1) ? 'var(--vp-c-brand-1)' : 'var(--tsr-line)'"
          />
          <text :x="xOf(bit - 1) + CW / 2" y="30" text-anchor="middle" font-size="11">{{ isSet(bit - 1) ? 1 : 0 }}</text>
          <text v-if="(bit - 1) % 4 === 0" :x="xOf(bit - 1) + CW / 2" y="52" text-anchor="middle" font-size="9" opacity="0.6">
            {{ bit - 1 }}
          </text>
        </g>

        <template v-for="(row, r) in [{ name: 'Tessera', digits: decision.digits }, { name: 'fixed', digits: fixed }]" :key="row.name">
          <text x="0" :y="84 + r * 50" font-size="11">{{ row.name }}</text>
          <g v-for="(d, i) in row.digits" :key="`${row.name}${i}`">
            <rect
              :x="xOf(d.shift + d.width - 1) + 1"
              :y="68 + r * 50"
              :width="d.width * CW - 2"
              height="26"
              rx="5"
              :fill="bucketColor(i, Math.max(row.digits.length, 2))"
              opacity="0.85"
            />
            <text
              :x="xOf(d.shift + d.width - 1) + (d.width * CW) / 2"
              :y="85 + r * 50"
              text-anchor="middle"
              font-size="11"
              font-weight="600"
              style="fill: var(--tsr-ink)"
            >
              {{ d.width > 1 ? `pass ${row.digits.length - i} · ${d.width}b` : row.digits.length - i }}
            </text>
          </g>
        </template>
      </svg>
      <table class="tsr-table">
        <thead>
          <tr><th>Plan</th><th>Selected passes</th><th>Digit widths, execution order</th><th>Selected bucket slots</th></tr>
        </thead>
        <tbody>
          <tr>
            <td>Tessera (<code>plan_digits</code>)</td>
            <td>{{ decision.digits.length }}</td>
            <td>{{ [...decision.digits].reverse().map((d) => d.width).join(' + ') || '—' }}</td>
            <td>{{ slots(decision.digits).toLocaleString('en-US') }}</td>
          </tr>
          <tr>
            <td>Fixed windows of {{ width }} bits</td>
            <td>{{ fixed.length }}</td>
            <td>{{ [...fixed].reverse().map((d) => d.width).join(' + ') || '—' }}</td>
            <td>{{ slots(fixed).toLocaleString('en-US') }}</td>
          </tr>
        </tbody>
      </table>
      <p class="tsr-note">
        LSD passes run from the lowest window to the highest. An MSD plan shows only its first partition,
        not the unknown child work. Windows may contain constant gaps, but their endpoints vary.
      </p>
      <p class="tsr-note">
        For 8,192 <code>u32</code> keys with the selected {{ width }}-bit table limit, the planner selects
        <strong>{{ tileLeafLabel }}</strong>. The engine itself uses a 14-bit limit at this tile size.
        {{ tileLeafReason }}
      </p>
    </template>
  </figure>
</template>

<style scoped>
.preset {
  padding: 1px 9px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 999px;
  font-size: 12px;
}
.preset:hover {
  border-color: var(--vp-c-brand-1);
}
</style>
