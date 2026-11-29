// SPDX-License-Identifier: BSD-2-Clause

package engine

// Rust key::Direct/DirectKeys bind complete operations over native records.
// These Go bindings keep the same scan and histogram algorithms while moving
// indirect calls outside their loops. ByKey never receives these operations.
type directOps[T any] struct {
	varying func([]T, Uint128) Uint128
	count   func([]T, Digit) keyCounts[T]
}

func integerVarying[K integer](records []K, candidate Uint128) Uint128 {
	return scanVariationBatches(records, candidate, func(chunk []K) variationSummary {
		union, intersection := chunk[0], chunk[0]
		for _, key := range chunk[1:] {
			union |= key
			intersection &= key
		}
		// Flipping a constant sign bit does not change union XOR intersection.
		return variationSummary{Uint128{Lo: uint64(union)}, Uint128{Lo: uint64(intersection)}}
	})
}

// This is Rust KeyCounts::count over Go integer records: bind shift and mask
// once, use the shared static encoding and update a bounded byte-indexed table.
func integerWindow[K integer](records []K, digit Digit) keyCounts[K] {
	counts := newKeyCounts[K](digit.Width)
	mask := uint64(1)<<digit.Width - 1
	shift := digit.Shift
	for i := range records {
		bucket := byte(integerEncoding(records[i]).Lo >> shift & mask)
		counts.add(bucket, &records[i])
	}
	return counts
}
