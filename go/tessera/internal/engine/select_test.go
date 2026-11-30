// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"cmp"
	"slices"
	"testing"
)

func TestShortEndSparsePermutationPreservesStableMembership(t *testing.T) {
	type row struct {
		key     uint64
		id      int
		payload [112]byte
	}
	e := extractor[row]{get: func(record *row) Uint128 { return Uint128{Lo: record.key} }, mask: lowMask(64)}
	compare := func(a, b row) int { return cmp.Compare(a.key, b.key) }
	accepted := 0
	// Exhaustive ties exercise both sides of the displaced-peer boundary.
	for code := range 6561 { // 3^8
		var original [8]row
		digits := code
		for i := range original {
			original[i] = row{key: uint64(digits % 3), id: i}
			original[i].payload[0] = byte(i)
			digits /= 3
		}
		expected := original
		slices.SortStableFunc(expected[:], compare)
		for _, rank := range []int{1, 6} {
			records := original
			if !finishShortEnd(records[:], rank, &e) {
				if records != original {
					t.Fatalf("rejected code %d rank %d moved records", code, rank)
				}
				continue
			}
			accepted++
			if records[rank] != expected[rank] {
				t.Fatalf("code %d rank %d chose unstable member", code, rank)
			}
			slices.SortStableFunc(records[:rank], compare)
			slices.SortStableFunc(records[rank+1:], compare)
			if records != expected {
				t.Fatalf("code %d rank %d changed stable region membership", code, rank)
			}
		}
	}
	if accepted == 0 {
		t.Fatal("no sparse permutation was exercised")
	}
}
