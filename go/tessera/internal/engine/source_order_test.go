// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"cmp"
	"slices"
	"testing"
)

type sparseRecord struct {
	key     uint64
	owner   *int
	padding [112]byte
}

func sparseRecords(length, ties int) []sparseRecord {
	records := make([]sparseRecord, length)
	for i := range records {
		records[i].key = uint64(i/ties) * 0x10000000000
		records[i].owner = new(int)
		*records[i].owner = i
	}
	return records
}

func sparseExtractor() extractor[sparseRecord] {
	return extractor[sparseRecord]{get: func(record *sparseRecord) Uint128 { return Uint128{Lo: record.key} }, mask: lowMask(64)}
}

func TestSparseWholeOrderCertificate(t *testing.T) {
	for _, ties := range []int{1, 3} {
		records := sparseRecords(513, ties)
		// Ascending clusters of displaced values require revisiting the preceding
		// surviving run, rather than collecting only initial inversion endpoints.
		for i, source := range []int{0, 5, 6, 3, 4, 1, 2, 7} {
			records[100+i].key = uint64((100+source)/ties) * 0x10000000000
		}
		original := slices.Clone(records)
		expected := slices.Clone(records)
		slices.SortStableFunc(expected, func(a, b sparseRecord) int { return compareKey(Uint128{Lo: a.key}, Uint128{Lo: b.key}) })
		e := sparseExtractor()
		varying := scanVarying(records, e.mask, &e)
		plan := planNode(records, varying, tileCapacity[sparseRecord](tileBytes), &e)
		done := finishSparseOrder(records, varying, allRanks, plan, &e)
		if done && !slices.Equal(records, expected) {
			t.Fatal("certificate accepted an unstable order")
		}
		if !done && !slices.Equal(records, original) {
			t.Fatal("declined certificate moved records")
		}
	}
	records := sparseRecords(512, 1)
	for i := 0; i < 3; i++ {
		records[10+i], records[400+i] = records[400+i], records[10+i]
	}
	expected := slices.Clone(records)
	slices.SortStableFunc(expected, func(a, b sparseRecord) int { return compareKey(Uint128{Lo: a.key}, Uint128{Lo: b.key}) })
	e := sparseExtractor()
	varying := scanVarying(records, e.mask, &e)
	plan := planNode(records, varying, tileCapacity[sparseRecord](tileBytes), &e)
	if !finishSparseOrder(records, varying, allRanks, plan, &e) || !slices.Equal(records, expected) {
		t.Fatal("opposite-end sparse clusters were not resolved")
	}
	records = sparseRecords(512, 1)
	rotateLeft(records, 1)
	original := slices.Clone(records)
	e = sparseExtractor()
	varying = scanVarying(records, e.mask, &e)
	plan = planNode(records, varying, tileCapacity[sparseRecord](tileBytes), &e)
	if finishSparseOrder(records, varying, allRanks, plan, &e) || !slices.Equal(records, original) {
		t.Fatal("background-shifting order must decline without movement")
	}
}

func TestSparseWholeOrderThroughSchedulers(t *testing.T) {
	records := sparseRecords(8193, 3)
	for i := 10; i < 60; i += 2 {
		records[i], records[len(records)-1-i] = records[len(records)-1-i], records[i]
	}
	expected := slices.Clone(records)
	slices.SortStableFunc(expected, func(a, b sparseRecord) int { return compareKey(Uint128{Lo: a.key}, Uint128{Lo: b.key}) })
	e := sparseExtractor()
	for _, parallel := range []bool{false, true} {
		actual := slices.Clone(records)
		if parallel {
			refineParallel(actual, e, 4)
		} else {
			refine(actual, &e, allRanks, tileBytes)
		}
		if !slices.Equal(actual, expected) {
			t.Fatalf("parallel %v lost stable pointer-bearing records", parallel)
		}
	}
}

func TestSparseWholeOrderChangingKeysKeepsRecords(t *testing.T) {
	records := sparseRecords(512, 1)
	original := slices.Clone(records)
	calls := uint64(0)
	e := extractor[sparseRecord]{get: func(record *sparseRecord) Uint128 {
		calls++
		return Uint128{Lo: record.key ^ (calls * 0x9e3779b97f4a7c15)}
	}}
	varying := scanVarying(records, lowMask(64), &e)
	plan := planNode(records, varying, tileCapacity[sparseRecord](tileBytes), &e)
	finishSparseOrder(records, varying, allRanks, plan, &e)
	slices.SortFunc(records, func(a, b sparseRecord) int { return *a.owner - *b.owner })
	if !slices.Equal(records, original) {
		t.Fatal("changing keys lost or duplicated a record")
	}
}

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
			assertStableSelection(t, records[:], expected[:], rank, compare)
		}
	}
	if accepted == 0 {
		t.Fatal("no sparse permutation was exercised")
	}
}
