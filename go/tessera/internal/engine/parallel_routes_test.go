// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"math/rand/v2"
	"slices"
	"testing"
)

func TestParallelRootBoundaries(t *testing.T) {
	e := extractor[uint64]{get: func(key *uint64) Uint128 { return Uint128{Lo: *key} }, mask: lowMask(64)}
	for _, test := range []struct {
		name    string
		length  int
		tileLen int
		direct  bool
		makeKey func(int, uint64) uint64
	}{
		{"below four tiles", 255, 64, false, func(_ int, key uint64) uint64 { return key }},
		{"four tiles", 256, 64, false, func(_ int, key uint64) uint64 { return key }},
		{"below second task", 2*minTaskBytes/8 - 1, 64, false, func(_ int, key uint64) uint64 { return key }},
		{"at second task", 2 * minTaskBytes / 8, 64, false, func(_ int, key uint64) uint64 { return key }},
		{"existing runs", 256, 64, false, func(i int, key uint64) uint64 { return key>>1 | uint64(1-i/128)<<63 }},
		{"equality", 512, 64, false, func(i int, key uint64) uint64 {
			if i%8 != 0 {
				return 1 << 63
			}
			return key
		}},
		{"count full direct digit", 256, 64, true, func(_ int, key uint64) uint64 { return key & 63 }},
		{"scatter full keyed digit", 256, 64, false, func(_ int, key uint64) uint64 { return key & 63 }},
	} {
		t.Run(test.name, func(t *testing.T) {
			rng := rand.New(rand.NewPCG(27, 51))
			records := make([]uint64, test.length)
			for i := range records {
				records[i] = test.makeKey(i, rng.Uint64())
			}
			want := slices.Clone(records)
			slices.Sort(want)
			extract := e
			if test.direct {
				extract.direct = true
			}
			varying := scanVarying(records, e.mask, &e)
			var scratch workspace[uint64]
			sortParallelRoot(records, varying, test.tileLen, &scratch, &extract, 4)
			if !slices.Equal(records, want) {
				t.Fatal("parallel root changed direct key order")
			}
		})
	}
}

func TestParallelArgsortKeyShapes(t *testing.T) {
	const length = 1 << 16
	input := make([]Uint128, length)
	e := extractor[Uint128]{get: func(key *Uint128) Uint128 { return *key }, mask: lowMask(128)}
	rng := rand.New(rand.NewPCG(61, 3))
	for _, test := range []struct {
		name    string
		makeKey func(int, uint64) Uint128
	}{
		{"ordered", func(i int, _ uint64) Uint128 { return Uint128{Lo: uint64(i / 2)} }},
		{"narrow keys", func(_ int, key uint64) Uint128 { return Uint128{Lo: key & 127} }},
		{"wide ties", func(_ int, key uint64) Uint128 { return Uint128{Hi: key & 0xffff, Lo: key >> 16} }},
		{"late variation", func(i int, key uint64) Uint128 {
			// A constant prefix cannot certify the rest of the input.
			if i < 512 {
				key = 0
			}
			return Uint128{Hi: uint64(i&1) << 63, Lo: key}
		}},
	} {
		t.Run(test.name, func(t *testing.T) {
			for i := range input {
				input[i] = test.makeKey(i, rng.Uint64())
			}
			got := argsortParallel(input, e, 4)
			want := make([]int, len(input))
			for i := range want {
				want[i] = i
			}
			slices.SortStableFunc(want, func(a, b int) int { return compareKey(input[a], input[b]) })
			if !slices.Equal(got, want) {
				t.Fatal("parallel argsort changed stable order")
			}
		})
	}
}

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
			b := uint64(i * 61 & 255)
			integers[i] = b<<48 | 0x123456789ab
			wideKeys[i] = Uint128{Hi: 0x123456789ab0 | b>>4, Lo: 0xfedcba987654321 | b<<60}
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
