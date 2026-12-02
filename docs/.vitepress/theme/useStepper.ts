// SPDX-License-Identifier: BSD-2-Clause
import { computed, type MaybeRef, onBeforeUnmount, type Ref, ref, unref, watch } from "vue";

/** Frame index and play/pause controls for a step-through animation. */
export function useStepper(count: Ref<number>, intervalMs: MaybeRef<number> = 700) {
  const index = ref(0);
  const playing = ref(false);
  let timer: ReturnType<typeof setInterval> | undefined;

  const last = computed(() => Math.max(0, count.value - 1));
  const stop = () => {
    playing.value = false;
    if (timer) clearInterval(timer);
    timer = undefined;
  };
  const play = () => {
    if (index.value >= last.value) index.value = 0;
    playing.value = true;
    if (timer) clearInterval(timer);
    timer = setInterval(() => {
      if (index.value >= last.value) stop();
      else index.value++;
    }, unref(intervalMs));
  };
  const toggle = () => (playing.value ? stop() : play());
  const step = (delta: number) => {
    stop();
    index.value = Math.min(last.value, Math.max(0, index.value + delta));
  };
  const seek = (to: number) => {
    stop();
    index.value = Math.min(last.value, Math.max(0, to));
  };
  watch(
    () => unref(intervalMs),
    () => playing.value && play(),
  );
  watch(count, () => seek(0));
  onBeforeUnmount(stop);
  return { index, playing, play, stop, toggle, step, seek };
}
