// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"slices"
	"testing"
)

func TestParallelKeyCountsPreserveWindowValues(t *testing.T) {
	codec := BindKey[uint64]()
	native := extractor[uint64]{get: func(value *uint64) Uint128 { return codec.Encode(*value) }, direct: true, mask: codec.VaryingMask, bulk: codec.bulk}
	fallback := native
	fallback.bulk = nil
	wide := extractor[Uint128]{get: func(value *Uint128) Uint128 { return *value }, direct: true, mask: lowMask(128)}
	for _, length := range []int{0, 1, 65, 257, 4097} {
		integers := make([]uint64, length)
		wideKeys := make([]Uint128, length)
		for i := range integers {
			digit := uint64(i * 61 & 255)
			integers[i] = digit<<48 | 0x123456789ab
			wideKeys[i] = Uint128{Hi: 0x123456789ab0 | digit>>4, Lo: 0xfedcba987654321 | digit<<60}
		}
		checkCountScheduling(t, integers, Digit{Shift: 48, Width: 8}, native)
		checkCountScheduling(t, integers, Digit{Shift: 48, Width: 8}, fallback)
		checkCountScheduling(t, wideKeys, Digit{Shift: 60, Width: 8}, wide)
	}
}

func checkCountScheduling[T comparable](t *testing.T, source []T, digit Digit, e extractor[T]) {
	t.Helper()
	expected := slices.Clone(source)
	slices.SortStableFunc(expected, func(a, b T) int { return compareKey(e.get(&a), e.get(&b)) })
	serial := slices.Clone(source)
	if !tryCountWindow(serial, digit, &e) || !slices.Equal(serial, expected) {
		t.Fatal("serial window lost values")
	}
	for _, workers := range []int{1, 2, 4} {
		actual := slices.Clone(source)
		if !tryCountParallelWindow(actual, digit, &e, workers) || !slices.Equal(actual, expected) {
			t.Fatalf("length %d workers %d native %v lost window values", len(source), workers, e.bulk != nil)
		}
	}
}
