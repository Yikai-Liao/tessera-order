// SPDX-License-Identifier: BSD-2-Clause

package engine

import "math"

func scanFirstInversion[T any](records []T, e *extractor[T]) int {
	if e.first != nil {
		return e.first(records)
	}
	if index, ok := nativeFirstInversion(records, e.direct); ok {
		return index
	}
	return firstInversion(records, e)
}

func scanConfirmAscending[T any](records []T, e *extractor[T], previous Uint128) bool {
	if len(records) != 0 && (e.direct || e.first != nil) && less(e.get(&records[0]), previous) {
		return false
	}
	if e.first != nil {
		return e.first(records) < 0
	}
	if index, ok := nativeFirstInversion(records, e.direct); ok {
		return index < 0
	}
	return confirmAscending(records, e, previous)
}

func nativeFirstInversion[T any](records []T, direct bool) (int, bool) {
	if !direct {
		return -1, false
	}
	switch values := any(records).(type) {
	case []float32:
		return floatFirstInversion(values), true
	case []float64:
		return floatFirstInversion(values), true
	case []Uint128:
		return uint128FirstInversion(values), true
	default:
		return nativeIntegerFirstInversion(records)
	}
}

// Rust scan_pairs delegates one-lane keys to order::by_key. Direct Uint128
// records are already encoded, so that scalar scan needs no extractor call.
func uint128FirstInversion(records []Uint128) int {
	var previous Uint128
	for i, current := range records {
		if less(current, previous) {
			return i - 1
		}
		previous = current
	}
	return -1
}

// Direct floats keep total-order bits in the scan rather than invoking the
// extractor and codec for every record. This includes NaN payloads and -0.
func floatFirstInversion[F float32 | float64](records []F) int {
	// Zero is the least encoded key, so the first record cannot invert.
	var previous uint64
	for i, value := range records {
		var current uint64
		if recordBytes[F]() == 4 {
			current = floatBits(math.Float32bits(float32(value))).Lo
		} else {
			current = floatBits(math.Float64bits(float64(value))).Lo
		}
		if current < previous {
			return i - 1
		}
		previous = current
	}
	return -1
}

// firstInversion retains the previous key so a callback runs once per scanned
// record. No records move during this scan.
func firstInversion[T any](records []T, e *extractor[T]) int {
	if len(records) == 0 {
		return -1
	}
	previous := e.get(&records[0])
	for i := 1; i < len(records); i++ {
		current := e.get(&records[i])
		if less(current, previous) {
			return i - 1
		}
		previous = current
	}
	return -1
}

// Only candidate bits are returned, so changing keys cannot restore a parent
// digit and prevent recursion from making progress.
func scanVarying[T any](records []T, candidate Uint128, e *extractor[T]) Uint128 {
	if candidate == (Uint128{}) {
		return Uint128{}
	}
	if e.bulk != nil {
		return e.bulk.varying(records, candidate)
	}
	return scanVariationBatches(records, candidate, func(chunk []T) variationSummary {
		first := e.get(&chunk[0])
		summary := variationSummary{first, first}
		for i := 1; i < len(chunk); i++ {
			key := e.get(&chunk[i])
			summary.union = summary.union.or(key)
			summary.intersection = summary.intersection.and(key)
		}
		return summary
	})
}

// The batch schedule and candidate mask belong to this complete scan, as in
// Rust order::scan_varying_bits. Batch readers differ only in key access.
type variationSummary struct{ union, intersection Uint128 }

func scanVariationBatches[T any](records []T, candidate Uint128, scan func([]T) variationSummary) Uint128 {
	if len(records) == 0 || candidate == (Uint128{}) {
		return Uint128{}
	}
	end := min(len(records), 65) // first key plus the first 64-record batch
	summary := scan(records[:end])
	varying := summary.union.xor(summary.intersection).and(candidate)
	for batch := 128; end < len(records) && varying != candidate; {
		stop := end + min(batch, len(records)-end)
		part := scan(records[end:stop])
		summary.union = summary.union.or(part.union)
		summary.intersection = summary.intersection.and(part.intersection)
		varying = summary.union.xor(summary.intersection).and(candidate)
		end = stop
		batch += min(batch, max(0, len(records)-batch))
	}
	return varying
}

// A budget exit leaves a stable permutation. The lifted record is inserted
// in its current vacancy before returning normally.
func insertionLoop[T any](records []T, budget int, e *extractor[T]) (int, bool) {
	var value T
	swaps := 0
	for start := 0; start < len(records); {
		offset := scanFirstInversion(records[start:], e)
		if offset < 0 {
			break
		}
		index := start + offset + 1
		hole := index - 1
		value = records[index]
		records[index] = records[hole]
		swaps++
		for swaps <= budget && hole > 0 {
			previous := e.get(&records[hole-1])
			if !less(e.get(&value), previous) {
				break
			}
			records[hole] = records[hole-1]
			hole--
			swaps++
		}
		records[hole] = value
		if swaps > budget {
			return swaps, false
		}
		start = index
	}
	return swaps, true
}

// Combine each group's ordering results before rejecting. A callback may
// read the rest of a group after the first inversion.
func confirmAscending[T any](records []T, e *extractor[T], previous Uint128) bool {
	i := 0
	for ; i+4 <= len(records); i += 4 {
		ordered := true
		for j := i; j < i+4; j++ {
			current := e.get(&records[j])
			if less(current, previous) {
				ordered = false
			}
			previous = current
		}
		if !ordered {
			return false
		}
	}
	for ; i < len(records); i++ {
		current := e.get(&records[i])
		if less(current, previous) {
			return false
		}
		previous = current
	}
	return true
}
