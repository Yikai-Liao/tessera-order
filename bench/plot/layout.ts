// SPDX-License-Identifier: BSD-2-Clause

import * as Plot from "@observablehq/plot";
import { ink, label, textWidth } from "./annotations.ts";
import { theme } from "./theme.ts";

export interface NameCell {
  input: string;
  tag: string;
  sub: string;
  strong?: boolean;
}

/** A build's already-formatted finding; no alert or measurement protocol leaks in. */
export interface Headline {
  name: string;
  value: string;
  detail: string;
  tone: "primary" | "radix" | "muted" | "text";
}

/** Annotate a matrix's headline and row names with the shared typography. */
export function matrixHeader(headline: Headline, left: number): Plot.Markish[] {
  const nameX = left + textWidth(headline.value, theme.font.headline) + 12;
  return [
    label(headline.value, left, 50, {
      size: theme.font.headline,
      strong: true,
      tone: ink[headline.tone],
    }),
    label(headline.name, nameX, 36, { strong: true }),
    label(headline.detail, nameX, 51, { size: 11, tone: ink.muted }),
  ];
}

/** Title, guide and horizontal divider shared by single-axis row and curve panels. */
export function panelHeader(title: string, guide: string, width: number): Plot.Markish[] {
  const { pad, headerRule } = theme.layout;
  return [
    label(title, pad, 40, { size: theme.font.title, strong: true }),
    label(guide, pad, 60, { size: 11, tone: ink.muted }),
    Plot.ruleY([headerRule], { x1: pad, x2: width - pad, stroke: ink.rule }),
  ];
}

/** Title, subtitle, divider and column headlines shared by change and trend matrices. */
export function matrixPanelHeader(
  title: NameCell,
  columns: Headline[],
  cols: { left: number }[],
  width: number,
): Plot.Markish[] {
  const { pad, headerRule } = theme.layout;
  return [
    label(title.input, pad, 36, { strong: true }),
    label(title.sub, pad, 51, { size: 11, tone: ink.muted }),
    Plot.ruleY([headerRule], { x1: pad, x2: width - pad, stroke: ink.rule }),
    ...columns.flatMap((column, index) => matrixHeader(column, cols[index].left)),
  ];
}

/** Measure a label column, including secondary text and qualifier pills. */
export function nameWidth(names: NameCell[]) {
  return Math.max(
    110,
    ...names.map((name) =>
      Math.max(
        textWidth(name.input, 13) * (name.strong ? 1.05 : 1) +
          (name.tag ? textWidth(name.tag, 10) + 18 : 0),
        textWidth(name.sub, 11),
      ),
    ),
  );
}

/** Place titled row groups vertically from the header rule, returning group geometry and final y. */
export function placeGroups<R>(groups: { title: string; rows: R[] }[], rowHeight: number) {
  const top = theme.layout.headerRule + 14;
  let y = top;
  const placed = groups.map((group, index) => {
    y += index ? 10 : 0;
    const titleY = y + 12;
    y += 22;
    const rows = group.rows.map((row) => {
      const cy = y + rowHeight / 2;
      y += rowHeight;
      return { row, cy };
    });
    return { title: group.title, titleY, placed: rows };
  });
  return { top, y, groups: placed };
}

/** Lay out one label column and equally sized build columns, expanding to the host width if supplied. */
export function matrixLayout(count: number, namesWidth: number, minimumWidth = 0) {
  const width = Math.max(
    minimumWidth,
    theme.layout.width + Math.max(0, count - 2) * 180,
    2 * theme.layout.pad + Math.ceil(namesWidth) + 24 + count * 140 + (count - 1) * 20,
  );
  const left = theme.layout.pad + Math.ceil(namesWidth) + 24;
  const columnWidth = (width - theme.layout.pad - left - 20 * (count - 1)) / count;
  return {
    W: width,
    cols: Array.from({ length: count }, (_, index) => {
      const x = left + index * (columnWidth + 20);
      return { left: x, right: x + columnWidth, plotR: x + columnWidth - 58 };
    }),
  };
}
