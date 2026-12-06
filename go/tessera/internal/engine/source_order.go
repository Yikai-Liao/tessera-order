// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"cmp"
	"math"
	"slices"
)

type sourceEntry struct {
	key    Uint128
	source int
}

func compareSource(a, b sourceEntry) int {
	if order := compareKey(a.key, b.key); order != 0 {
		return order
	}
	return cmp.Compare(a.source, b.source)
}

type sourceRun struct{ start, end int }

// Rust SourceOrder::exception_limit budgets a tile of metadata per square
// root of the input's metadata tiles. Charge the Go representations retained
// here: a cached entry, a surviving run, source positions and cycle indices.
func sparseExceptionLimit(length int) int {
	entryBytes := recordBytes[sourceEntry]() + recordBytes[sourceRun]() + 2*recordBytes[int]()
	tile := max(tileBytes/entryBytes, 1)
	return tile * int(math.Sqrt(float64(ceilDiv(length, tile))))
}

// Finish a whole order whose surviving source stream can stay in place.
// Discovery follows Rust SourceOrder::for_node's surviving runs and inverted
// pair deletion. A full stable-order certificate replaces its span merge:
// if the background would shift, decline before any record has moved.
// The existing node plan owns dominant-key and certified-cut decisions;
// sparse discovery never duplicates or supersedes that analysis. Metadata
// ordering is restricted to records wider than their cached key/source entry.
func finishSparseOrder[T any](records []T, varying Uint128, rank int, plan nodePlan, e *extractor[T]) bool {
	if rank != AllRanks || len(records) < keySampleLen || recordBytes[T]() <= recordBytes[sourceEntry]() {
		return false
	}
	if plan.mode || plan.boundary != 0 {
		return false
	}
	if _, complete := completeDigit(varying); complete {
		return false
	}
	limit := sparseExceptionLimit(len(records))
	allowance := ceilDiv(limit*keySampleLen, len(records))
	inversions := 0
	for j := 0; j < keySampleLen; j++ {
		i := min(sampleIndex(len(records), j), len(records)-2)
		key := e.get(&records[i])
		if less(e.get(&records[i+1]), key) {
			inversions++
			if inversions > allowance {
				return false
			}
		}
	}
	var runs []sourceRun
	var removed []sourceEntry
	for index := 0; index < len(records); {
		previous := e.get(&records[index])
		if n := len(runs); n != 0 {
			last := &runs[n-1]
			source := last.end - 1
			held := e.get(&records[source])
			if less(previous, held) {
				if len(removed)+2 > limit {
					return false
				}
				removed = append(removed, sourceEntry{held, source}, sourceEntry{previous, index})
				last.end--
				if last.start == last.end {
					runs = runs[:n-1]
				}
				index++
				continue
			}
		}
		start := index
		index++
		for ; index < len(records); index++ {
			next := e.get(&records[index])
			if less(next, previous) {
				break
			}
			previous = next
		}
		// Changing keys can erase an inversion between probes; adjacent surviving
		// intervals still coalesce, so every source belongs to exactly one stream.
		if n := len(runs); n != 0 && runs[n-1].end == start {
			runs[n-1].end = index
		} else {
			runs = append(runs, sourceRun{start, index})
		}
	}
	positions := make([]int, len(removed))
	for i, entry := range removed {
		positions[i] = entry.source
	}
	slices.Sort(positions)
	slices.SortFunc(removed, compareSource)
	// Compare original positions as well as keys: a sorted exceptional record
	// must not cross an equal-key record that remains in the background.
	at := 0
	var previous sourceEntry
	for destination := range records {
		var current sourceEntry
		if at < len(positions) && positions[at] == destination {
			current = removed[at]
			at++
		} else {
			current = sourceEntry{e.get(&records[destination]), destination}
		}
		if destination != 0 && compareSource(current, previous) < 0 {
			return false
		}
		previous = current
	}
	sources := make([]int, len(removed))
	for i, entry := range removed {
		sources[i] = entry.source
	}
	applySparsePermutation(records, positions, sources)
	return true
}
