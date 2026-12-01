// SPDX-License-Identifier: BSD-2-Clause
import { onMounted, ref, shallowRef } from "vue";
import { type Engine, loadEngine } from "./sim/engine";
import wasmUrl from "./sim/tessera_trace.wasm?url";

/** Loads the shared WebAssembly figure engine on mount and tracks load failure. */
export function useFigureEngine(loader: () => Promise<Engine> = () => loadEngine(wasmUrl)) {
  const engine = shallowRef<Engine | null>(null);
  const failed = ref(false);
  onMounted(async () => {
    try {
      engine.value = await loader();
    } catch (error) {
      failed.value = true;
      console.error(error);
    }
  });
  return { engine, failed };
}
