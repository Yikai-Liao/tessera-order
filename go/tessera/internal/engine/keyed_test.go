// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"slices"
	"testing"
)

func TestKeyedIntegerReaders(t *testing.T) {
	t.Run("u8", checkKeyedIntegerReader[uint8])
	t.Run("u16", checkKeyedIntegerReader[uint16])
	t.Run("u32", checkKeyedIntegerReader[uint32])
	t.Run("u64", checkKeyedIntegerReader[uint64])
	t.Run("uint", checkKeyedIntegerReader[uint])
	t.Run("uintptr", checkKeyedIntegerReader[uintptr])
	t.Run("i8", checkKeyedIntegerReader[int8])
	t.Run("i16", checkKeyedIntegerReader[int16])
	t.Run("i32", checkKeyedIntegerReader[int32])
	t.Run("i64", checkKeyedIntegerReader[int64])
	t.Run("int", checkKeyedIntegerReader[int])
}

func checkKeyedIntegerReader[I integer](t *testing.T) {
	type row struct {
		key     I
		index   int
		touched bool
	}
	codec := BindKey[I]()
	flip := I(uint64(1) << (recordBytes[I]()*8 - 1))
	mapped := func(value I) I { return (value ^ flip) ^ I(0x59) }
	for _, n := range []int{2, 63, 64, 65, 1000, 8193} {
		records := make([]row, n)
		for i := range records {
			records[i] = row{key: I(i*157 ^ i>>2), index: i}
		}
		want := slices.Clone(records)
		for i := range want {
			want[i].touched = true
		}
		slices.SortStableFunc(want, func(a, b row) int {
			x, y := codec.Encode(mapped(a.key)), codec.Encode(mapped(b.key))
			if less(x, y) {
				return -1
			}
			if less(y, x) {
				return 1
			}
			return 0
		})
		nested := false
		Keyed(records, func(value *row) I {
			value.touched = true
			if !nested {
				nested = true
				inner := []int{3, 1, 2}
				Keyed(inner, func(v *int) int { return *v }, Refine, allRanks)
				if !slices.IsSorted(inner) {
					t.Fatal("nested keyed sort failed")
				}
			}
			return mapped(value.key)
		}, Refine, allRanks)
		if !slices.Equal(records, want) {
			t.Fatalf("length %d: lost callback order, stability or pointer mutation", n)
		}
	}
}
