// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"math"
	"slices"
	"testing"
)

func TestScanDispatchBoundaries(t *testing.T) {
	t.Run("u8", checkScanBoundaries(uint8(0), ^uint8(0)))
	t.Run("u16", checkScanBoundaries(uint16(0), ^uint16(0)))
	t.Run("u32", checkScanBoundaries(uint32(0), ^uint32(0)))
	t.Run("u64", checkScanBoundaries(uint64(0), ^uint64(0)))
	t.Run("uint", checkScanBoundaries(uint(0), ^uint(0)))
	t.Run("i8", checkScanBoundaries(int8(math.MinInt8), int8(math.MaxInt8)))
	t.Run("i16", checkScanBoundaries(int16(math.MinInt16), int16(math.MaxInt16)))
	t.Run("i32", checkScanBoundaries(int32(math.MinInt32), int32(math.MaxInt32)))
	t.Run("i64", checkScanBoundaries(int64(math.MinInt64), int64(math.MaxInt64)))
	t.Run("int", checkScanBoundaries(-maxInt-1, maxInt))
	t.Run("f32", checkScanBoundaries(math.Float32frombits(0xffffffff), math.Float32frombits(0x7fffffff)))
	t.Run("f64", checkScanBoundaries(math.Float64frombits(0xffffffffffffffff), math.Float64frombits(0x7fffffffffffffff)))
}

func checkScanBoundaries[T any](lo, hi T) func(*testing.T) {
	return func(t *testing.T) {
		codec := BindKey[T]()
		e := extractor[T]{get: func(record *T) Uint128 { return codec.Encode(*record) }, direct: true}
		var previous Uint128
		// Include a four-vector group after the four-pair peel, covering
		// 0..3*lanes+1 for widths up to 512 bits and the 64-record cutoff.
		maxLen := max(65, 4*64/recordBytes[T]()+6)
		for n := 0; n <= maxLen; n++ {
			records := make([]T, n)
			for i := range records {
				records[i] = hi
			}
			if got := scanFirstInversion(records, &e); got != -1 || !scanConfirmAscending(records, &e, previous) {
				t.Fatalf("constant input of length %d failed, inversion %d", n, got)
			}
			for at := n - 2; at >= 0; at-- {
				records[at+1] = lo
				got := scanFirstInversion(records, &e)
				want := firstInversion(records, &e)
				if got != want || got != at {
					t.Fatalf("length %d, inversion at %d: dispatch %d, scalar %d", n, at, got, want)
				}
				if got, want := scanConfirmAscending(records, &e, previous), confirmAscending(records, &e, previous); got || got != want {
					t.Fatalf("length %d, inversion at %d: ascending dispatch %v, scalar %v", n, at, got, want)
				}
			}
			if n >= 2 {
				high := codec.VaryingMask
				if scanConfirmAscending(records[1:], &e, high) {
					t.Fatalf("length %d: missed an inversion at the predecessor", n)
				}
			}
		}
	}
}

func TestPrefixSumBoundaries(t *testing.T) {
	for n := 0; n <= 3*32+1; n++ {
		counts := make([]uint16, n)
		want := make([]uint16, n)
		var offset, largest uint16
		for i := range counts {
			count := uint16(i * 137 % 251)
			if i == n-1 {
				count = ^uint16(0) - offset
			}
			counts[i], want[i] = count, offset
			offset += count
			largest = max(largest, count)
		}
		if got := prefixSum(counts); got != largest || !slices.Equal(counts, want) {
			t.Fatalf("length %d: wrong prefix or largest count %d (want %d)", n, got, largest)
		}
	}
}
