// SPDX-License-Identifier: BSD-2-Clause

package engine

type cachedEntry struct {
	key   Uint128
	index int
}

// SortCached observes encoded keys once in source order, resolves a stable
// source permutation through the shared engine, then applies its cycles.
// The indexed key buffer is private until extraction and ordering complete;
// a key panic happens before any source record moves.
func SortCached[T, K any](records []T, key func(*T) K) {
	codec := BindKey[K]()
	if len(records) < 2 || recordBytes[T]() == 0 {
		return
	}
	entries := make([]cachedEntry, len(records))
	first := codec.Encode(key(&records[0]))
	entries[0] = cachedEntry{key: first}
	previous := first
	var varying Uint128
	ascending, descending, strict := true, true, true
	for i := 1; i < len(records); i++ {
		current := codec.Encode(key(&records[i]))
		entries[i] = cachedEntry{key: current, index: i}
		varying = varying.or(current.xor(first))
		ascending = ascending && !less(current, previous)
		descending = descending && !less(previous, current)
		strict = strict && current != previous
		previous = current
	}
	if ascending {
		return
	}
	e := extractor[cachedEntry]{get: func(entry *cachedEntry) Uint128 { return entry.key }, mask: varying}
	if descending {
		direction := descendingTies
		if strict {
			direction = descendingStrict
		}
		finishOrdered(entries, direction, &e)
	} else {
		tileLen := tileCapacity[cachedEntry](tileBytes)
		if !insertionProbe(entries, &e, tileLen) {
			var scratch workspace[cachedEntry]
			sortNode(entries, varying, allRanks, tileLen, &scratch, &e)
		}
	}
	applyCachedCycles(records, entries)
}

// Mark finished positions in the same indexed key buffer, so the cycles take
// linear time together without another output or visitation allocation.
func applyCachedCycles[T any](records []T, entries []cachedEntry) {
	for start := range entries {
		position := start
		for {
			source := entries[position].index
			entries[position].index = position
			if source == start {
				break
			}
			records[position], records[source] = records[source], records[position]
			position = source
		}
	}
}
