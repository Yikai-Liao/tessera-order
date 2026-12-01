// SPDX-License-Identifier: BSD-2-Clause

#ifndef TESSERA_BENCH_LAYOUT_H
#define TESSERA_BENCH_LAYOUT_H
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef struct {
  uint32_t key;
  uint32_t row;
} BenchRow32;
typedef struct {
  uint64_t key;
  uint32_t row;
} BenchRow64;
typedef struct {
  uint64_t key;
  uint8_t payload[120];
} BenchRecord;

static inline uint64_t bench_f64_key(double value) {
  uint64_t bits;
  memcpy(&bits, &value, sizeof(bits));
  return bits >> 63 ? ~bits : bits ^ (UINT64_C(1) << 63);
}
#endif

#if !defined(__cplusplus) && defined(BENCH_SCANDUM_SORT)
#ifndef BENCH_SCANDUM_CAT
#define BENCH_SCANDUM_CAT2(A, B) A##B
#define BENCH_SCANDUM_CAT(A, B) BENCH_SCANDUM_CAT2(A, B)
#endif
#ifdef BENCH_SCANDUM_SUFFIX
#define FUNC(NAME) BENCH_SCANDUM_CAT(BENCH_SCANDUM_CAT(NAME, _), BENCH_SCANDUM_SUFFIX)
#define QUAD_CACHE 4294967295
#include <quadsort.c>
#include BENCH_SCANDUM_SOURCE
void FUNC(BENCH_SCANDUM_CAT(bench_, BENCH_SCANDUM_SORT))(void *r, size_t n) {
  FUNC(BENCH_SCANDUM_SORT)(r, n, NULL);
}
#undef QUAD_CACHE
#undef FUNC
#undef cmp
#undef VAR
#undef BENCH_SCANDUM_SUFFIX
#else
void BENCH_SCANDUM_CAT(bench_, BENCH_SCANDUM_CAT(BENCH_SCANDUM_SORT, _u32))(void *r, size_t n) {
  BENCH_SCANDUM_CAT(BENCH_SCANDUM_SORT, _uint32)(r, n, NULL);
}
void BENCH_SCANDUM_CAT(bench_, BENCH_SCANDUM_CAT(BENCH_SCANDUM_SORT, _u64))(void *r, size_t n) {
  BENCH_SCANDUM_CAT(BENCH_SCANDUM_SORT, _uint64)(r, n, NULL);
}
#define VAR double
#define BENCH_SCANDUM_SUFFIX f64
#define cmp(a, b) (bench_f64_key(*(a)) > bench_f64_key(*(b)))
#include "layout.h"
#define VAR BenchRow32
#define BENCH_SCANDUM_SUFFIX row32
#define cmp(a, b) ((a)->key > (b)->key)
#include "layout.h"
#define VAR BenchRow64
#define BENCH_SCANDUM_SUFFIX row64
#define cmp(a, b) ((a)->key > (b)->key)
#include "layout.h"
#define VAR BenchRecord
#define BENCH_SCANDUM_SUFFIX record
#define cmp(a, b) ((a)->key > (b)->key)
#include "layout.h"
#undef BENCH_SCANDUM_CAT
#undef BENCH_SCANDUM_CAT2
#undef BENCH_SCANDUM_SOURCE
#undef BENCH_SCANDUM_SORT
#endif
#endif
