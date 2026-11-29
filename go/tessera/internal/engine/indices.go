// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"math/bits"
	"sort"
)

// Spare output bits cache the high varying key prefix. Both schedulers use
// this representation; only unresolved ties read source keys again.
type indexPrefix struct {
	indexBits, shift   uint
	indexMask          int
	varying, remaining Uint128
	order              order
}

func prepareIndexPrefix[T any](records []T, e *extractor[T]) indexPrefix {
	if len(records) < 2 {
		return indexPrefix{}
	}
	varying, resolved := resolveVarying(records, e.mask, e, probeOrder(records, e))
	return planIndexPrefix(len(records), varying, resolved)
}

func packIndices[T any](records []T, e *extractor[T]) ([]int, indexPrefix) {
	p := prepareIndexPrefix(records, e)
	return packIndexPrefix(records, e, p), p
}

// Required facts let cached observations use the same representation without
// repeating source analysis. Refinement of words and remaining ties stays in
// the ordinary engine, including its insertion probes.
func packPreparedIndices[T any](records []T, e *extractor[T], varying Uint128, resolved order) ([]int, indexPrefix) {
	p := planIndexPrefix(len(records), varying, resolved)
	return packIndexPrefix(records, e, p), p
}

func planIndexPrefix(length int, varying Uint128, resolved order) indexPrefix {
	p := indexPrefix{order: resolved}
	if varying == (Uint128{}) || resolved != unordered {
		return p
	}
	p.indexBits = uint(bits.Len(uint(length - 1)))
	spare := wordBits - p.indexBits
	p.indexMask = int(^uint(0) >> spare)
	prefixBits := min(uint(varying.bitLen())-trailingBits(varying), spare)
	p.shift = uint(varying.bitLen()) - prefixBits
	p.varying = varying.rsh(p.shift)
	p.remaining = varying.and(lowMask(p.shift))
	return p
}

func packIndexPrefix[T any](records []T, e *extractor[T], p indexPrefix) []int {
	if p.varying == (Uint128{}) {
		return identityIndices(len(records))
	}
	words := make([]int, len(records))
	fillIndexPrefix(words, records, e, p, 0)
	return words
}

// Each disjoint output range keeps absolute source positions in its low bits.
// The highest varying prefix bit determines the same packed mask in every task.
func fillIndexPrefix[T any](words []int, records []T, e *extractor[T], p indexPrefix, start int) {
	mask := uint(1)<<uint(p.varying.bitLen()) - 1
	for i := range words {
		at := start + i
		prefix := uint(e.get(&records[at]).rsh(p.shift).Lo) & mask
		words[i] = int(prefix<<p.indexBits) | at
	}
}

func (p indexPrefix) prefix(word int) uint { return uint(word) >> p.indexBits }

// Discover a complete prefix tie before erasing any prefix. Unsigned reads
// preserve int's high bit; source positions stay within the low index mask.
func (p indexPrefix) takeTies(words []int) ([]int, []int) {
	prefix := p.prefix(words[0])
	end := 1
	for end < len(words) && p.prefix(words[end]) == prefix {
		end++
	}
	ties := words[:end:end]
	for i := range ties {
		ties[i] &= p.indexMask
	}
	return ties, words[end:]
}

func argsort[T any](records []T, source extractor[T]) []int {
	words, p := packIndices(records, &source)
	return finishPackedIndices(records, source, words, p)
}

func finishPackedIndices[T any](records []T, source extractor[T], words []int, p indexPrefix) []int {
	indexed := extractor[int]{get: func(index *int) Uint128 { return source.get(&records[*index]) }, mask: p.remaining}
	if p.varying == (Uint128{}) {
		finishOrdered(words, p.order, &indexed)
		return words
	}
	prefix := extractor[int]{get: func(word *int) Uint128 { return Uint128{Lo: uint64(p.prefix(*word))} }, mask: p.varying}
	refine(words, &prefix, allRanks, tileBytes)
	for rest := words; len(rest) > 0; {
		ties, tail := p.takeTies(rest)
		if len(ties) > 1 && p.remaining != (Uint128{}) {
			refine(ties, &indexed, allRanks, tileBytes)
		}
		rest = tail
	}
	return words
}

// Separate scheduling entries keep goroutine escapes out of ordered serial
// sorts. Packing, tie restoration and all refinement rules have one owner.
func argsortParallel[T any](records []T, source extractor[T], workers int) []int {
	// Match Rust parallel argsort: source reads can cost more than index writes,
	// while the root still needs at least four index tiles to partition.
	parallel := len(records) >= 4*tileCapacity[int](tileBytes) &&
		!useSerial(len(records), max(recordBytes[T](), recordBytes[int]()), workers)
	p := prepareIndexPrefix(records, &source)
	var words []int
	if p.varying == (Uint128{}) || !parallel {
		words = packIndexPrefix(records, &source, p)
	} else {
		words = make([]int, len(records))
		chunk := ceilDiv(len(records), workers)
		runTasks(workers, ceilDiv(len(records), chunk), func(_, task int) {
			start := task * chunk
			end := start + min(chunk, len(records)-start)
			fillIndexPrefix(words[start:end], records, &source, p, start)
		})
	}
	indexed := extractor[int]{get: func(index *int) Uint128 { return source.get(&records[*index]) }, mask: p.remaining}
	if p.varying == (Uint128{}) {
		finishOrdered(words, p.order, &indexed)
		return words
	}
	prefix := extractor[int]{get: func(word *int) Uint128 { return Uint128{Lo: uint64(p.prefix(*word))} }, mask: p.varying}
	if parallel {
		refineParallelRoot(words, &prefix, workers)
	} else {
		refine(words, &prefix, allRanks, tileBytes)
	}
	for rest := words; len(rest) > 0; {
		ties, tail := p.takeTies(rest)
		if len(ties) > 1 && p.remaining != (Uint128{}) {
			refineParallel(ties, indexed, workers)
		}
		rest = tail
	}
	return words
}

func identityIndices(length int) []int {
	indices := make([]int, length)
	for i := range indices {
		indices[i] = i
	}
	return indices
}

// Positions are sorted distinct physical slots; sources is a permutation of
// those slots in destination order. Translate it once and reuse the cycle rule.
func applySparsePermutation[T any](records []T, positions, sources []int) {
	for i, source := range sources {
		sources[i] = sort.SearchInts(positions, source)
	}
	applyPermutation(sources, func(left, right int) {
		leftSource := positions[left]
		rightSource := positions[right]
		records[leftSource], records[rightSource] = records[rightSource], records[leftSource]
	})
}

// Apply a destination-to-source permutation and mark finished positions in
// its own buffer. The caller supplies the physical swap, so dense records and
// a bounded directory of sparse record positions use the same cycle rule.
func applyPermutation(order []int, swap func(int, int)) {
	for start := range order {
		position := start
		for {
			source := order[position]
			order[position] = position
			if source == start {
				break
			}
			swap(position, source)
			position = source
		}
	}
}
