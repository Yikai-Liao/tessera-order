// SPDX-License-Identifier: BSD-2-Clause

import { z } from "zod";

export const goBuildSchema = z.object({
  GoVersion: z.string(),
  Settings: z.array(z.object({ Key: z.string(), Value: z.string() })),
  Deps: z.array(z.json()),
});
export type GoBuild<Dependency = z.infer<typeof goBuildSchema>["Deps"][number]> = Omit<
  z.infer<typeof goBuildSchema>,
  "Deps"
> & { Deps: Dependency[] };

/** Benchmark workers use one compiler configuration in local, paired and tracking runs. */
export function readGoBuild(value: unknown): GoBuild {
  const info = goBuildSchema.parse(value);
  if (
    !info.GoVersion ||
    !info.Settings.some(({ Key, Value }) => Key === "GOEXPERIMENT" && Value === "simd")
  )
    throw new Error("Expected a Go SIMD benchmark build");
  return info;
}
