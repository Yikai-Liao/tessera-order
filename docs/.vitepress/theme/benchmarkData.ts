// SPDX-License-Identifier: BSD-2-Clause

export const REPOSITORY_URL = "https://github.com/Yikai-Liao/tessera-order";
export const BENCHMARK_DATA_URL =
  "https://raw.githubusercontent.com/Yikai-Liao/tessera-order/benchmark-data/";

export class DataError extends Error {}

export async function fetchBenchmarkText(
  url: string,
  label = "performance data",
  signal?: AbortSignal,
) {
  const res = await fetch(url, { signal, cache: "no-cache" }).catch((cause) => {
    if (signal?.aborted) throw cause;
    throw new DataError(
      `The ${label} could not be reached. Check the connection and reload the page.`,
      { cause },
    );
  });
  if (!res.ok)
    throw new DataError(
      `The ${label} could not be downloaded (HTTP ${res.status}). Reload the page to try again.`,
    );
  return res.text();
}

export function parseBenchmarkData<T>(read: () => T, label = "performance data"): T {
  try {
    return read();
  } catch (cause) {
    throw new DataError(`The published ${label} has a format this page cannot read.`, { cause });
  }
}

export function formatDataError(scope: string, cause: unknown, label = "performance data"): string {
  console.error(`${scope}:`, cause);
  return cause instanceof DataError ? cause.message : `The ${label} could not be displayed.`;
}
