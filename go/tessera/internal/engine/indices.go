// SPDX-License-Identifier: BSD-2-Clause

package engine

import "math/bits"

const indexBands = 1 << 8

// Fill the output permutation, or describe source spans that the caller can
// expand into that same buffer or apply to its records directly.
func orderIndices[T any, V encoded](values []T, recordLen int, e *extractor[T, V], indexed *extractor[int, V]) ([]int, sourceOrder) {
	length := len(values)
	indices := make([]int, length)
	for i := range indices {
		indices[i] = i
	}
	if length < 2 {
		return indices, nil
	}

	tileLen := tileCapacity[int](tileBytes)
	varying := prepare(indices, e.mask, indexed, tileLen, true)
	if varying == (Uint128{}) {
		return indices, nil
	}
	var scratch workspace[int]
	if length <= tileLen {
		sortTile(&scratch.tile, indices, varying, indexed)
		return indices, nil
	}
	if order := sourceOrderForNode(values, varying, allRanks, e, recordLen); order != nil {
		return indices, order
	}
	low := trailingBits(varying)
	digitShift := uint(max(varying.bitLen()-8, int(low)))
	lower := varying.and(lowMask(digitShift))
	packed := packIndices(length)
	// Dense high-byte bands amortize sorting a packed prefix before
	// extracting more source keys for the remaining ties.
	var prefixBits uint
	if (length-1)/indexBands+1 > indexBands {
		prefixBits = min(uint(packed), packed.spare())
	}
	prefixShift := uint(max(lower.bitLen()-int(prefixBits), int(low)))
	prefixMask := lower.rsh(prefixShift)
	ends := scatterIndices(values, indices, e, digitShift, prefixShift, uint(packed), prefixMask != (Uint128{}))
	if lower == (Uint128{}) {
		return indices, nil
	}
	remaining := lower.and(lowMask(prefixShift))
	prefix := packed.extractor()
	start := 0
	for _, end := range ends {
		if end == start {
			continue
		}
		band := indices[start:end]
		start = end
		if prefixMask == (Uint128{}) {
			sortChild(band, remaining, allRanks, tileLen, &scratch, indexed)
			continue
		}
		sortChild(band, prefixMask, allRanks, tileLen, &scratch, &prefix)
		for len(band) != 0 {
			ties, rest := packed.takeTies(band)
			sortChild(ties, remaining, allRanks, tileLen, &scratch, indexed)
			band = rest
		}
	}
	return indices, nil
}

// Index words hold a source index below an unsigned key prefix. The prefix
// may set int's sign bit; only unsigned shifts may inspect packed words.
type indexPacking uint

func packIndices(length int) indexPacking {
	return indexPacking(bits.Len(uint(length - 1)))
}

func (p indexPacking) spare() uint          { return wordBits - uint(p) }
func (p indexPacking) mask() int            { return int(^uint(0) >> p.spare()) }
func (p indexPacking) prefix(word int) uint { return uint(word) >> uint(p) }

func (p indexPacking) extractor() extractor[int, uint64] {
	return extractor[int, uint64]{encode: func(word *int) Uint128 {
		return Uint128{Lo: uint64(p.prefix(*word))}
	}}
}

// Find the complete tie before restoring indices, so no prefix is lost while
// its boundary is still being discovered. Both serial and parallel finishers
// use this operation on their exclusive bands.
func (p indexPacking) takeTies(words []int) ([]int, []int) {
	prefix := p.prefix(words[0])
	end := 1
	for end < len(words) && p.prefix(words[end]) == prefix {
		end++
	}
	ties := words[:end:end]
	mask := p.mask()
	for i := range ties {
		ties[i] &= mask
	}
	return ties, words[end:]
}

func shiftedWord[V encoded](key V, shift uint) uint {
	if isWide[V]() {
		return uint(any(key).(Uint128).rsh(shift).Lo)
	}
	return uint(lowWord(key) >> shift)
}

// Changed extractor results may invalidate the first-pass counts. A
// mismatched directory panics while the index output is still private.
func scatterIndices[T any, V encoded](records []T, words []int, e *extractor[T, V], shift, prefixShift, indexBits uint, pack bool) [indexBands]int {
	digit := Digit{shift, 8}
	var counts, ends, next [indexBands]int
	for i := range records {
		counts[keyDigit(e.get(&records[i]), digit)]++
	}
	start := 0
	for bucket, count := range counts {
		next[bucket] = start
		start += count
		ends[bucket] = start
	}
	for i := range records {
		key := e.get(&records[i])
		bucket := keyDigit(key, digit)
		slot := next[bucket]
		if slot >= ends[bucket] {
			panic("tessera: inconsistent radix partition")
		}
		word := i
		if pack {
			word |= int(shiftedWord(key, prefixShift) << indexBits)
		}
		words[slot] = word
		next[bucket]++
	}
	if next != ends {
		panic("tessera: inconsistent radix partition")
	}
	return ends
}

// Mark finished positions so the cycles take linear time together.
func applyCycles[T any](records []T, indices []int) {
	for start := range indices {
		position := start
		for {
			source := indices[position]
			indices[position] = position
			if source == start {
				break
			}
			records[position], records[source] = records[source], records[position]
			position = source
		}
	}
}
