// SPDX-License-Identifier: BSD-2-Clause

//go:build !goexperiment.simd

package engine

func scanFirstInversion[T any](records []T, e *extractor[T]) int {
	return firstInversion(records, e)
}

func scanConfirmAscending[T any](records []T, e *extractor[T], previous Uint128) bool {
	return confirmAscending(records, e, previous)
}
