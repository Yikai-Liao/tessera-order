// SPDX-License-Identifier: BSD-2-Clause

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { parseHTML } from "linkedom";
import ts from "typescript6";
import * as vue from "vue";
import { compileScript, parse } from "vue/compiler-sfc";
import * as palette from "../palette.ts";
import { type Engine, instantiate } from "../sim/engine.ts";
import * as figureEngine from "../useFigureEngine.ts";

const wasmEngine = await instantiate(
  readFileSync(new URL("../sim/tessera_trace.wasm", import.meta.url)),
);

/** Compiles an SFC from disk so tests exercise the real template and setup code. */
function loadSfc(file: string): vue.Component {
  const filename = new URL(file, import.meta.url).pathname;
  const { descriptor } = parse(readFileSync(filename, "utf8"), { filename });
  const compiled = compileScript(descriptor, { id: file, inlineTemplate: true });
  const cjs = ts.transpileModule(compiled.content, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2023,
    },
  }).outputText;
  const module = { exports: {} as { default: vue.Component } };
  const deps: Record<string, unknown> = {
    vue,
    "../palette": palette,
    "../useFigureEngine": figureEngine,
  };
  new Function("exports", "module", "require", cjs)(module.exports, module, (specifier: string) => {
    if (specifier in deps) return deps[specifier];
    throw new Error(`unexpected import ${specifier}`);
  });
  return module.exports.default;
}

const DigitPlanner = loadSfc("./DigitPlanner.vue");
const VaryingBits = loadSfc("./VaryingBits.vue");

function mountComponent(component: vue.Component, loader: () => Promise<Engine>) {
  const { window, document } = parseHTML("<!doctype html><html><body><div></div></body></html>");
  const listeners = new WeakMap<Element, Map<string, EventListener>>();
  const renderer = vue.createRenderer<Node, Element>({
    insert: (child, parent, anchor) => parent.insertBefore(child, anchor ?? null),
    remove: (child) => child.parentNode?.removeChild(child),
    createElement: (tag, ns) =>
      (ns === "svg"
        ? document.createElementNS("http://www.w3.org/2000/svg", tag)
        : document.createElement(tag)) as unknown as Element,
    createText: (text) => document.createTextNode(text) as unknown as Node,
    createComment: (text) => document.createComment(text) as unknown as Node,
    setText: (node, text) => {
      node.nodeValue = text;
    },
    setElementText: (el, text) => {
      el.textContent = text;
    },
    parentNode: (node) => node.parentNode as Element | null,
    nextSibling: (node) => node.nextSibling,
    patchProp(el, key, _prev, next) {
      if (key.startsWith("on") && key.length > 2) {
        const event = key[2].toLowerCase() + key.slice(3);
        let map = listeners.get(el);
        if (!map) {
          map = new Map();
          listeners.set(el, map);
        }
        const prevHandler = map.get(event);
        if (prevHandler) el.removeEventListener(event, prevHandler);
        if (typeof next === "function") {
          el.addEventListener(event, next as EventListener);
          map.set(event, next as EventListener);
        } else map.delete(event);
      } else if (key === "value" && "value" in el) {
        (el as unknown as HTMLInputElement).value = next == null ? "" : String(next);
      } else if (next == null || next === false) {
        el.removeAttribute(key);
      } else {
        el.setAttribute(key, next === true ? "" : String(next));
      }
    },
  });
  const host = document.querySelector("div") as unknown as Element;
  const app = renderer.createApp(component, { loader });
  app.mount(host);
  return {
    host,
    window,
    cleanup: () => app.unmount(),
  };
}

async function flush() {
  await vue.nextTick();
  await new Promise<void>((resolve) => setImmediate(resolve));
  await vue.nextTick();
}

function silenceConsoleError<T>(run: () => Promise<T>): Promise<T> {
  const original = console.error;
  console.error = () => {};
  return run().finally(() => {
    console.error = original;
  });
}

test("DigitPlanner withholds invented plans while loading or failed, then renders WASM plans", async () => {
  const loading = mountComponent(DigitPlanner, () => new Promise(() => {}));
  try {
    const low20 = [...loading.host.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "low 20 bits",
    )!;
    low20.dispatchEvent(new loading.window.Event("click"));
    await flush();
    assert.match(loading.host.textContent ?? "", /Loading the figure engine…/);
    assert.equal(loading.host.querySelector("svg"), null);
    assert.equal(loading.host.querySelector("table"), null);
    assert.doesNotMatch(
      loading.host.textContent ?? "",
      /the planner selects|Selected passes|Selected bucket slots/,
    );
  } finally {
    loading.cleanup();
  }

  await silenceConsoleError(async () => {
    const failed = mountComponent(DigitPlanner, () => Promise.reject(new Error("load error")));
    try {
      await flush();
      const alert = failed.host.querySelector('[role="alert"]');
      assert.ok(alert);
      assert.match(alert.textContent ?? "", /The figure engine failed to load\./);
      assert.equal(failed.host.querySelector("svg"), null);
      assert.equal(failed.host.querySelector("table"), null);
      assert.doesNotMatch(
        failed.host.textContent ?? "",
        /the planner selects|Selected passes|Selected bucket slots/,
      );
    } finally {
      failed.cleanup();
    }
  });

  const ready = mountComponent(DigitPlanner, () => Promise.resolve(wasmEngine));
  try {
    await flush();
    const low20 = [...ready.host.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "low 20 bits",
    )!;
    low20.dispatchEvent(new ready.window.Event("click"));
    await flush();
    const cells = [...ready.host.querySelectorAll("tbody tr:first-child td")].map((td) =>
      td.textContent?.trim(),
    );
    assert.deepEqual(cells, ["Tessera (plan_digits)", "2", "10 + 10", "2,048"]);
    assert.equal(ready.host.querySelector("strong")?.textContent?.trim(), "LSD");

    // Clear all 20 set bits (`0..19`) to reach the zero-variation mask.
    const bitGroups = [...ready.host.querySelectorAll('svg [role="button"]')];
    for (let bit = 0; bit < 20; bit++)
      bitGroups[bit].dispatchEvent(new ready.window.Event("click"));
    await flush();
    const zeroCells = [...ready.host.querySelectorAll("tbody tr:first-child td")].map((td) =>
      td.textContent?.trim(),
    );
    assert.deepEqual(zeroCells, ["Tessera (plan_digits)", "0", "—", "0"]);
    assert.equal(ready.host.querySelector("strong")?.textContent?.trim(), "already ordered");
  } finally {
    ready.cleanup();
  }
});

test("VaryingBits withholds pass counts until loaded, surfaces failures, and counts windows", async () => {
  const setInput = async (mounted: ReturnType<typeof mountComponent>, value: string) => {
    const textarea = mounted.host.querySelector("textarea") as unknown as HTMLTextAreaElement;
    textarea.value = value;
    textarea.dispatchEvent(new mounted.window.Event("input"));
    await flush();
  };

  const loading = mountComponent(VaryingBits, () => new Promise(() => {}));
  try {
    await setInput(loading, "0, 65535");
    const caption = loading.host.querySelector(".tsr-caption")?.textContent ?? "";
    assert.match(caption, /16 of 16 bits vary\./);
    assert.match(caption, /Loading the figure engine…/);
    assert.doesNotMatch(caption, /need \d+/);
  } finally {
    loading.cleanup();
  }

  await silenceConsoleError(async () => {
    const failed = mountComponent(VaryingBits, () => Promise.reject(new Error("load error")));
    try {
      await flush();
      const alert = failed.host.querySelector('[role="alert"]');
      assert.ok(alert);
      assert.match(alert.textContent ?? "", /The figure engine failed to load\./);
      assert.doesNotMatch(alert.textContent ?? "", /need \d+/);
    } finally {
      failed.cleanup();
    }
  });

  const ready = mountComponent(VaryingBits, () => Promise.resolve(wasmEngine));
  try {
    await flush();
    assert.match(ready.host.querySelector(".tsr-caption")?.textContent ?? "", /need 1\./);

    await setInput(ready, "0, 65535");
    assert.match(
      ready.host.querySelector(".tsr-caption")?.textContent ?? "",
      /16 of 16 bits vary\..*need 2\./s,
    );

    await setInput(ready, "42, 42");
    assert.match(
      ready.host.querySelector(".tsr-caption")?.textContent ?? "",
      /0 of 16 bits vary\..*need 0\./s,
    );
  } finally {
    ready.cleanup();
  }
});
