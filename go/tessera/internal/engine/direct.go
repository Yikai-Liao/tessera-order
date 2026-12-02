// SPDX-License-Identifier: BSD-2-Clause

package engine

// Rust key::Direct/DirectKeys bind complete operations over native records.
// These Go bindings keep the same scan and histogram algorithms while moving
// indirect calls outside their loops. ByKey never receives these operations.
type directOps[T any] struct {
	varying  func([]T, Uint128) Uint128
	count    func([]T, Digit) keyCounts[T]
	classify func([]T, Digit, []uint16)
}

func integerVarying[K integer](records []K, candidate Uint128) Uint128 {
	return scanVariationBatches(records, candidate, func(chunk []K) variationSummary {
		u0, i0 := chunk[0], chunk[0]
		u1, i1 := u0, i0
		u2, i2 := u0, i0
		u3, i3 := u0, i0
		tail := chunk[1:]
		// Unroll four elements per iteration to break the loop-carried OR/AND
		// chain and avoid cache-line alignment cliffs on tight scalar loops.
		n := len(tail) &^ 3
		for j := 0; j < n; j += 4 {
			s := tail[j : j+4 : j+4]
			a, b, c, d := s[0], s[1], s[2], s[3]
			u0 |= a
			i0 &= a
			u1 |= b
			i1 &= b
			u2 |= c
			i2 &= c
			u3 |= d
			i3 &= d
		}
		union := (u0 | u1) | (u2 | u3)
		intersection := (i0 & i1) & (i2 & i3)
		for _, key := range tail[n:] {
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

// Prefill the classification IDs used by Rust tile::counting_pass. Keeping
// caller-owned cursor arrays out of this function-value boundary lets Go keep
// those tables on the stack; the shared histogram reads the compact IDs.
func integerClassify[K integer](records []K, digit Digit, ids []uint16) {
	mask := uint64(1)<<digit.Width - 1
	shift := digit.Shift
	for i, record := range records {
		ids[i] = uint16(integerEncoding(record).Lo >> shift & mask)
	}
}
