// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"cmp"
	"math"
	"slices"
	"sort"
)

// A valid cut needs no movement, even when the outer regions are unordered.
// Absolute key bounds certify one side without reading it.
func finishCut[T any](records []T, rank int, e *extractor[T]) bool {
	if rank == allRanks {
		return false
	}
	if rank == 0 || rank == len(records)-1 {
		return finishEndpoint(records, rank, e)
	}
	pivot := e.get(&records[rank])
	variable := pivot.and(e.mask)
	if variable != e.mask {
		for i := 0; i < rank; i++ {
			if less(pivot, e.get(&records[i])) {
				return false
			}
		}
	}
	if variable != (Uint128{}) {
		for i := rank + 1; i < len(records); i++ {
			if less(e.get(&records[i]), pivot) {
				return false
			}
		}
	}
	return true
}

// An endpoint needs one extremum, not a partition. Prefer the first minimum
// and last maximum. Only peers of the displaced endpoint can make a swap
// unstable, so discover them in the same scan and rotate only when needed.
func finishEndpoint[T any](records []T, rank int, e *extractor[T]) bool {
	last := len(records) - 1
	if rank != 0 && rank != last {
		return false
	}
	anchor := e.get(&records[rank])
	variable := anchor.and(e.mask)
	if rank == 0 && variable == (Uint128{}) || rank == last && variable == e.mask {
		return true
	}
	best, winner, peer := anchor, rank, false
	for i := range records {
		if i == rank {
			continue
		}
		current := e.get(&records[i])
		peer = peer || current == anchor
		if rank == 0 && less(current, best) || rank == last && (!less(current, best) && (current != best || i > winner)) {
			best, winner = current, i
		}
	}
	if winner == rank {
		return true
	}
	if !peer {
		records[rank], records[winner] = records[winner], records[rank]
	} else if rank == 0 {
		rotateLeft(records[:winner+1], winner)
	} else {
		rotateLeft(records[winner:], 1)
	}
	return true
}

type selectionEntry struct {
	key    Uint128
	source int
}

func compareSelection(a, b selectionEntry) int {
	if order := compareKey(a.key, b.key); order != 0 {
		return order
	}
	return cmp.Compare(a.source, b.source)
}

// A short end can choose records by metadata before moving wide payloads.
// Bound candidates by a tile and sqrt(n). If displaced end records cross no
// outside peers, only end and selected source slots need movement; otherwise
// ordinary stable refinement owns the operation.
func finishShortEnd[T any](records []T, rank int, e *extractor[T]) bool {
	if rank == allRanks || recordBytes[T]() <= recordBytes[selectionEntry]() {
		return false
	}
	count := min(rank+1, len(records)-rank)
	limit := min(tileCapacity[selectionEntry](tileBytes)/2, int(math.Sqrt(float64(len(records)))))
	if count > limit {
		return false
	}
	start := 0
	upper := rank >= len(records)/2
	if upper {
		start = len(records) - count
	}
	original := make(map[Uint128]int, count)
	entries := make([]selectionEntry, 0, 2*count)
	for i := start; i < start+count; i++ {
		key := e.get(&records[i])
		original[key] = -1
		entries = append(entries, selectionEntry{key, i})
	}
	keep := func() {
		slices.SortFunc(entries, compareSelection)
		if len(entries) > count {
			if upper {
				copy(entries, entries[len(entries)-count:])
			}
			entries = entries[:count]
		}
	}
	keep()
	for i := range records {
		if i >= start && i < start+count {
			continue
		}
		key := e.get(&records[i])
		if peer, tracked := original[key]; tracked && (peer < 0 || upper) {
			original[key] = i
		}
		entry := selectionEntry{key, i}
		boundary := entries[count-1]
		if upper {
			boundary = entries[0]
		}
		order := compareSelection(entry, boundary)
		if !upper && order < 0 || upper && order > 0 {
			entries = append(entries, entry)
			if len(entries) == 2*count {
				keep()
			}
		}
	}
	keep()
	chosenEnd := make([]bool, count)
	positions := make([]int, 0, 2*count)
	for _, entry := range entries {
		if entry.source >= start && entry.source < start+count {
			chosenEnd[entry.source-start] = true
		} else {
			positions = append(positions, entry.source)
		}
	}
	displaced := make([]int, 0, count)
	for i, chosen := range chosenEnd {
		positions = append(positions, start+i)
		if !chosen {
			displaced = append(displaced, start+i)
		}
	}
	slices.Sort(positions)
	// A selected outside peer cannot share a key with a displaced end record:
	// stable top-k would prefer the earlier prefix/later suffix record first.
	// Thus every outside peer of a displaced key stays outside, and first/last
	// peer positions suffice to prove that its physical destination crosses none.
	for i, source := range displaced {
		peer, tracked := original[e.get(&records[source])]
		if !tracked {
			return false
		}
		destination := positions[i]
		if !upper {
			destination = positions[count+i]
		}
		if peer >= 0 && (!upper && peer <= destination || upper && peer >= destination) {
			return false
		}
	}
	sources := make([]int, 0, len(positions))
	if upper {
		sources = append(sources, displaced...)
	}
	for _, entry := range entries {
		sources = append(sources, entry.source)
	}
	if !upper {
		sources = append(sources, displaced...)
	}
	for i, source := range sources {
		sources[i] = sort.SearchInts(positions, source)
	}
	applyPermutation(sources, func(left, right int) {
		leftSource := positions[left]
		rightSource := positions[right]
		records[leftSource], records[rightSource] = records[rightSource], records[leftSource]
	})
	return true
}
