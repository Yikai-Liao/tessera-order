// SPDX-License-Identifier: BSD-2-Clause

//go:build !goexperiment.simd

package engine

func nativeIntegerFirstInversion[T any](records []T) (int, bool) {
	return -1, false
}
