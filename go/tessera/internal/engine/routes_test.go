// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"slices"
	"testing"
)

func TestRankProjectsAfterRunRotation(t *testing.T) {
	const n = 193
	high, low := n/3, n-n/3
	for _, rank := range []int{2, low - 1, low, n - 1} {
		rows := make([]ownedRow, n)
		for i := range rows {
			rows[i] = ownedRow{key: uint64(i%19) * 0x9e3779b97f4a7c15 >> 1, id: i}
			if i < high {
				rows[i].key |= 1 << 63
			}
		}
		want := slices.Clone(rows)
		compare := func(a, b ownedRow) int { return compareKey(Uint128{Lo: a.key}, Uint128{Lo: b.key}) }
		slices.SortStableFunc(want, compare)
		e := testKeyed[ownedRow, uint64](func(row *ownedRow) uint64 { return row.key })
		var scratch workspace[ownedRow]
		executeNode(rows, lowMask(64), rank, 2, &scratch, &e, nodePlan{boundary: high, set: true})
		if rows[rank] != want[rank] {
			t.Fatalf("rank %d selected wrong stable record", rank)
		}
		slices.SortStableFunc(rows[:rank], compare)
		slices.SortStableFunc(rows[rank+1:], compare)
		if !slices.Equal(rows, want) {
			t.Fatalf("rank %d changed stable membership", rank)
		}
	}
}
