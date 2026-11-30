// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"cmp"
	"slices"
	"testing"
)

func TestIntegerBulkOperationsPreserveKeySemantics(t *testing.T) {
	t.Run("u8", checkIntegerBulk[uint8])
	t.Run("u16", checkIntegerBulk[uint16])
	t.Run("u32", checkIntegerBulk[uint32])
	t.Run("u64", checkIntegerBulk[uint64])
	t.Run("uint", checkIntegerBulk[uint])
	t.Run("uintptr", checkIntegerBulk[uintptr])
	t.Run("i8", checkIntegerBulk[int8])
	t.Run("i16", checkIntegerBulk[int16])
	t.Run("i32", checkIntegerBulk[int32])
	t.Run("i64", checkIntegerBulk[int64])
	t.Run("int", checkIntegerBulk[int])
}

func checkIntegerBulk[K integer](t *testing.T) {
	codec := BindKey[K]()
	width := uint(recordBytes[K]() * 8)
	checkIntegerVariationBatches(t, codec)
	checkIntegerTileClassification(t, codec)
	for _, shift := range []uint{0, width - 8} {
		original := make([]K, 1025)
		window := uint64(255) << shift
		outside := uint64(0xfedcba9876543210) & lowMask(width).Lo &^ window
		for i := range original {
			original[i] = K(outside | (uint64(i*61)&255)<<shift)
		}
		if got := codec.bulk.varying(original, codec.VaryingMask); got != (Uint128{Lo: window}) {
			t.Fatalf("shift%d variation=%v", shift, got)
		}
		expected := slices.Clone(original)
		slices.Sort(expected)
		for _, parallel := range []bool{false, true} {
			records := slices.Clone(original)
			if parallel {
				DirectParallel(records, Refine)
			} else {
				Direct(records, Refine, allRanks)
			}
			if !slices.Equal(records, expected) {
				t.Fatalf("shift%d parallel%v native ordering", shift, parallel)
			}
		}
		// The same record/key type with a user callback must retain ByKey behavior.
		records := slices.Clone(original)
		Keyed(records, func(value *K) K { return ^*value }, Refine, allRanks)
		slices.SortFunc(expected, func(a, b K) int { return cmp.Compare(b, a) })
		if !slices.Equal(records, expected) {
			t.Fatalf("shift%d callback was bypassed", shift)
		}
	}
}

// Compare the native reader and encoded fallback against a full mathematical
// variation, with the only differing bit at and beyond scan batch boundaries.
func checkIntegerVariationBatches[K integer](t *testing.T, codec Codec[K]) {
	highest := uint64(1) << (recordBytes[K]()*8 - 1)
	base := codec.VaryingMask.Lo &^ highest
	native := extractor[K]{get: func(value *K) Uint128 { return codec.Encode(*value) }, direct: true, mask: codec.VaryingMask, bulk: codec.bulk}
	fallback := native
	fallback.bulk = nil
	for _, length := range []int{64, 65, 66, 192, 193, 1025} {
		records := make([]K, length)
		for i := range records {
			records[i] = K(base)
		}
		records[length-1] = K(base ^ highest)
		first := codec.Encode(records[0])
		var expected Uint128
		for _, record := range records {
			expected = expected.or(codec.Encode(record).xor(first))
		}
		for _, mask := range []Uint128{{}, {Lo: 1}, {Lo: highest}, codec.VaryingMask} {
			mask = mask.and(codec.VaryingMask)
			want := expected.and(mask)
			gotNative := scanVarying(records, mask, &native)
			gotFallback := scanVarying(records, mask, &fallback)
			if gotNative != want || gotFallback != want {
				t.Fatalf("length%d mask%v native%v fallback%v want%v", length, mask, gotNative, gotFallback, want)
			}
		}
	}
}

func checkIntegerTileClassification[K integer](t *testing.T, codec Codec[K]) {
	source := make([]K, 521)
	for i := range source {
		source[i] = K(uint64(i+1) * 0x9e3779b97f4a7c15)
	}
	width := uint(recordBytes[K]() * 8)
	digits := []Digit{{Shift: 0, Width: 6}, {Shift: width - 6, Width: 6}}
	if width >= 14 {
		digits = append(digits, Digit{Shift: width - 14, Width: 14})
	}
	native := extractor[K]{get: func(value *K) Uint128 { return codec.Encode(*value) }, direct: true, mask: codec.VaryingMask, bulk: codec.bulk}
	fallback := native
	fallback.bulk = nil
	for _, digit := range digits {
		expected := slices.Clone(source)
		slices.SortStableFunc(expected, func(a, b K) int { return cmp.Compare(digit.Bucket(codec.Encode(a)), digit.Bucket(codec.Encode(b))) })
		for _, e := range []*extractor[K]{&native, &fallback} {
			destination := make([]K, len(source))
			cursor := make([]uint16, 1<<digit.Width)
			ids := make([]uint16, len(source))
			countingPass(source, destination, digit, cursor, ids, e)
			if !slices.Equal(destination, expected) {
				t.Fatalf("digit%v native%v changed stable distribution", digit, e.bulk != nil)
			}
		}
	}
}
