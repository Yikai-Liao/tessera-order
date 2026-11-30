// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"math/bits"
	"slices"
)

const splitBits = 8
const keySampleLen = 128
const modeShareDenominator = 4

// Each stratum supplies one sample. A golden-ratio offset avoids aliasing
// with periodic input.
func sampleIndex(length, stratum int) int {
	stride := length / min(length, keySampleLen)
	fraction := uint64(stratum) * 0x9e37_79b9_7f4a_7c15
	offset, _ := bits.Mul64(fraction, uint64(stride))
	return stratum*stride + int(offset)
}

func compareKey(a, b Uint128) int {
	if less(a, b) {
		return -1
	}
	if a == b {
		return 0
	}
	return 1
}

func sampleKeys[T any](records []T, e *extractor[T], keys *[keySampleLen]Uint128) []Uint128 {
	sample := keys[:min(len(records), keySampleLen)]
	for i := range sample {
		sample[i] = e.get(&records[sampleIndex(len(records), i)])
	}
	slices.SortFunc(sample, compareKey)
	return sample
}

func sampleMode(sample []Uint128) (Uint128, bool) {
	var mode Uint128
	best := 0
	for start := 0; start < len(sample); {
		end := start + 1
		for end < len(sample) && sample[start] == sample[end] {
			end++
		}
		if end-start >= best {
			best = end - start
			mode = sample[start]
		}
		start = end
	}
	return mode, len(sample) > 0 && best*modeShareDenominator >= len(sample)
}

func topDigitOccupancy(sample []Uint128, digit Digit) int {
	previous := -1
	occupied := 0
	for _, key := range sample {
		bucket := keyDigit(key, digit)
		if bucket != previous {
			occupied++
			previous = bucket
		}
	}
	return occupied
}

func chooseSplitDigit(length, tileLen int, varying Uint128, sample []Uint128) Digit {
	top := uint(varying.bitLen())
	children := max(length/(max(tileLen, 64)/2), 2)
	width := max(1, min(uint(max(bits.Len(uint(children-1)), 3)), splitBits, top))
	// Widen a concentrated digit until a quarter of its buckets are sampled.
	for width < top && width+2 <= maxRadixBits {
		if 1<<width <= 4*len(sample) && topDigitOccupancy(sample, Digit{top - width, width})*4 >= 1<<width {
			break
		}
		wider := min(width+2, top)
		if varying.and(lowMask(wider-width).lsh(top-wider)) == (Uint128{}) {
			break
		}
		width = wider
	}
	return Digit{top - width, width}
}

// A top bit already in two runs needs at most one stable rotation.
func twoRuns[T any](records []T, bit Uint128, e *extractor[T]) (int, bool) {
	mask := bit
	var zero Uint128
	first := e.get(&records[0]).and(mask) != zero
	boundary := 1
	for boundary < len(records) && e.get(&records[boundary]).and(mask) != zero == first {
		boundary++
	}
	if boundary == len(records) {
		return 0, false
	}
	for i := boundary + 1; i < len(records); i++ {
		if e.get(&records[i]).and(mask) != zero == first {
			return 0, false
		}
	}
	return boundary, first
}

func completeDigit(varying Uint128) (Digit, bool) {
	low := trailingBits(varying)
	width := uint(varying.bitLen()) - low
	return Digit{low, width}, width <= splitBits
}

type nodePlan struct {
	digit    Digit
	equal    Uint128
	mode     bool
	boundary int
	set      bool
}

func planNode[T any](records []T, varying Uint128, tileLen int, e *extractor[T]) nodePlan {
	if digit, ok := completeDigit(varying); ok {
		return nodePlan{digit: digit}
	}
	var keys [keySampleLen]Uint128
	var sample []Uint128
	if len(records)/4 >= tileLen {
		sample = sampleKeys(records, e, &keys)
		if equal, ok := sampleMode(sample); ok {
			return nodePlan{equal: equal, mode: true}
		}
	}
	if boundary, set := twoRuns(records, topBit(varying), e); boundary != 0 {
		return nodePlan{boundary: boundary, set: set}
	}
	if sample == nil {
		sample = sampleKeys(records, e, &keys)
	}
	return nodePlan{digit: chooseSplitDigit(len(records), tileLen, varying, sample)}
}
