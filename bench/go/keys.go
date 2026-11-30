// SPDX-License-Identifier: BSD-2-Clause

package main

import (
	"cmp"
	"github.com/Yikai-Liao/tessera-order/go/tessera"
)

type word = tessera.Uint128

func floatOrder(raw uint64) uint64 {
	return raw ^ (uint64(int64(raw)>>63) | 1<<63)
}

func wordOrder(a, b word) int {
	if a.Hi != b.Hi {
		return cmp.Compare(a.Hi, b.Hi)
	}
	return cmp.Compare(a.Lo, b.Lo)
}
