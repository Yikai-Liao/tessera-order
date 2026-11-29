// SPDX-License-Identifier: BSD-2-Clause

package engine

import "math/bits"

// SortCached binds cache storage once: native compact keys retain their width,
// while padded composites use their encoded value. Both use one collector and
// the same ordering engine. A callback panic precedes every record movement.
func SortCached[T, K any](records []T, key func(*T) K) {
	codec := BindKey[K]()
	if recordBytes[K]() > recordBytes[Uint128]() {
		encoded := func(record *T) Uint128 { return codec.Encode(key(record)) }
		sortCached(records, encoded, func(value Uint128) Uint128 { return value })
	} else {
		sortCached(records, key, codec.Encode)
	}
}

func sortCached[T, K any](records []T, key func(*T) K, encode func(K) Uint128) {
	if len(records) < 2 || recordBytes[T]() == 0 {
		return
	}
	keys := make([]K, len(records))
	keys[0] = key(&records[0])
	first := encode(keys[0])
	previous := first
	var varying Uint128
	ascending, descending, strict := true, true, true
	for i := 1; i < len(records); i++ {
		keys[i] = key(&records[i])
		current := encode(keys[i])
		varying = varying.or(current.xor(first))
		ascending = ascending && !less(current, previous)
		descending = descending && !less(previous, current)
		strict = strict && current != previous
		previous = current
	}
	if ascending {
		return
	}
	low := trailingBits(varying)
	width := uint(varying.bitLen()) - low
	if width <= uint(bits.Len(uint(min(1<<maxRadixBits, maxDigitBuckets)))-1) {
		distributeCached(records, keys, encode, Digit{low, width})
		return
	}
	indices := identityIndices(len(records))
	indexed := extractor[int]{get: func(index *int) Uint128 { return encode(keys[*index]) }, mask: varying}
	if descending {
		direction := descendingTies
		if strict {
			direction = descendingStrict
		}
		finishOrdered(indices, direction, &indexed)
	} else {
		tileLen := tileCapacity[int](tileBytes)
		if !insertionProbe(indices, &indexed, tileLen) {
			var scratch workspace[int]
			sortNode(indices, varying, allRanks, tileLen, &scratch, &indexed)
		}
	}
	applyPermutation(indices, func(a, b int) { records[a], records[b] = records[b], records[a] })
}

// Frozen observations are replayed once in source order. The ordinary stable
// distribution completes every key, with no permutation or recursive finish.
func distributeCached[T, K any](records []T, keys []K, encode func(K) Uint128, digit Digit) {
	next := 0
	e := extractor[T]{get: func(*T) Uint128 {
		value := encode(keys[next])
		next++
		return value
	}}
	if len(records) <= tileCapacity[T](tileBytes) {
		var scratch tileScratch[T]
		var counts [maxDigitBuckets]uint16
		countingPasses(&scratch, records, []Digit{digit}, &counts, &e)
	} else {
		var scratch blockBuffers[T]
		size := blockSize(len(records), recordBytes[T](), 1<<digit.Width, serialDescriptorBytes())
		partitionBlocks(records, digit.Width, size, &scratch, blockClassifier{digit: digit}, &e, nil)
	}
}
