// SPDX-License-Identifier: BSD-2-Clause

package engine

// Argsort changes the records to source positions and reuses the same engine.
// Source records are only observed by the extractor, never moved.
func argsort[T any](records []T, source extractor[T]) []int {
	indices := identityIndices(len(records))
	indexed := extractor[int]{get: func(index *int) Uint128 { return source.get(&records[*index]) }, mask: source.mask}
	refine(indices, &indexed, allRanks, tileBytes)
	return indices
}

// Keep goroutine escapes out of the serial entry: sharing a worker-count
// branch here makes even ordered full sorts allocate their extractor closure.
// The representation and refinement rules remain the same.
func argsortParallel[T any](records []T, source extractor[T], workers int) []int {
	indices := identityIndices(len(records))
	indexed := extractor[int]{get: func(index *int) Uint128 { return source.get(&records[*index]) }, mask: source.mask}
	refineParallel(indices, indexed, workers)
	return indices
}

func identityIndices(length int) []int {
	indices := make([]int, length)
	for i := range indices {
		indices[i] = i
	}
	return indices
}
