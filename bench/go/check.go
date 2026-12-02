// SPDX-License-Identifier: BSD-2-Clause

package main

import (
	"cmp"
	"fmt"
	"hash/fnv"
	"runtime"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"unsafe"
)

type prepared struct {
	bytes   int
	restore func(int)
	run     func()
	check   func() error
	digest  func() string
}

type rank64 struct {
	key uint64
	idx int
}

type rank128 struct {
	hi, lo uint64
	idx    int
}

func cmpRank64(a, b rank64) int {
	if a.key != b.key {
		return cmp.Compare(a.key, b.key)
	}
	return cmp.Compare(a.idx, b.idx)
}

func cmpRank128(a, b rank128) int {
	if a.hi != b.hi {
		return cmp.Compare(a.hi, b.hi)
	}
	if a.lo != b.lo {
		return cmp.Compare(a.lo, b.lo)
	}
	return cmp.Compare(a.idx, b.idx)
}

// sortRanked sorts packed key-index pairs using Go's standard library sort across
// GOMAXPROCS workers, independent of tessera. Unique indices preserve stable ties.
func sortRanked[E any](entries []E, compare func(E, E) int) []E {
	const minChunk = 16384
	workers := runtime.GOMAXPROCS(0)
	if workers <= 1 || len(entries) < minChunk*2 {
		slices.SortFunc(entries, compare)
		return entries
	}
	chunks := min(workers, len(entries)/minChunk)
	bounds := make([]int, chunks+1)
	for i := range bounds {
		bounds[i] = i * len(entries) / chunks
	}
	var wg sync.WaitGroup
	for i := 1; i < chunks; i++ {
		lo, hi := bounds[i], bounds[i+1]
		wg.Add(1)
		go func() {
			defer wg.Done()
			slices.SortFunc(entries[lo:hi], compare)
		}()
	}
	slices.SortFunc(entries[bounds[0]:bounds[1]], compare)
	wg.Wait()

	src := entries
	dst := make([]E, len(entries))
	for len(bounds) > 2 {
		next := make([]int, 0, (len(bounds)+1)/2)
		next = append(next, 0)
		pairs := (len(bounds) - 1) / 2
		for p := 0; p < pairs; p++ {
			lo, mid, hi := bounds[2*p], bounds[2*p+1], bounds[2*p+2]
			next = append(next, hi)
			if p == 0 {
				continue
			}
			wg.Add(1)
			go func() {
				defer wg.Done()
				mergeRuns(dst[lo:hi], src[lo:mid], src[mid:hi], compare)
			}()
		}
		if (len(bounds)-1)%2 == 1 {
			lo, hi := bounds[len(bounds)-2], bounds[len(bounds)-1]
			next = append(next, hi)
			wg.Add(1)
			go func() {
				defer wg.Done()
				copy(dst[lo:hi], src[lo:hi])
			}()
		}
		mergeRuns(dst[bounds[0]:bounds[2]], src[bounds[0]:bounds[1]], src[bounds[1]:bounds[2]], compare)
		wg.Wait()
		src, dst = dst, src
		bounds = next
	}
	return src
}

func mergeRuns[E any](dst, left, right []E, compare func(E, E) int) {
	i, j, k := 0, 0, 0
	for i < len(left) && j < len(right) {
		if compare(left[i], right[j]) <= 0 {
			dst[k] = left[i]
			i++
		} else {
			dst[k] = right[j]
			j++
		}
		k++
	}
	copy(dst[k:], left[i:])
	copy(dst[k+len(left)-i:], right[j:])
}

func computeRanks[T any](values []T, keyOf func(T) word, op operation, wideKey bool) []int {
	ranks := make([]int, len(values))
	if op.Kind == "partition-buckets" {
		entries := make([]rank64, len(values))
		for i, v := range values {
			entries[i] = rank64{key: uint64(category(keyOf(v), op.Buckets)), idx: i}
		}
		sorted := sortRanked(entries, cmpRank64)
		for i, e := range sorted {
			ranks[i] = e.idx
		}
		return ranks
	}
	if wideKey {
		entries := make([]rank128, len(values))
		for i, v := range values {
			w := keyOf(v)
			entries[i] = rank128{hi: w.Hi, lo: w.Lo, idx: i}
		}
		sorted := sortRanked(entries, cmpRank128)
		for i, e := range sorted {
			ranks[i] = e.idx
		}
		return ranks
	}
	entries := make([]rank64, len(values))
	for i, v := range values {
		entries[i] = rank64{key: keyOf(v).Lo, idx: i}
	}
	sorted := sortRanked(entries, cmpRank64)
	for i, e := range sorted {
		ranks[i] = e.idx
	}
	return ranks
}

func assemble[T comparable, K any](c inputCase, req request, r records[T, K]) (prepared, string) {
	if recordSize[T]() != req.RecordBytes {
		return prepared{}, "record width differs from the catalog"
	}
	run, route := chooseCall(c, req, r)
	if run == nil {
		return prepared{}, route
	}
	if r.values == nil {
		return prepared{bytes: req.RecordBytes}, route
	}
	op := c.Operation
	wideKey := c.Type == "u128"
	// An independent reference compares original indices as the final tie-break.
	ranks := computeRanks(r.values, r.order, op, wideKey)
	size := req.RecordBytes * c.Len
	if r.owned {
		size += 16 * c.Len
	}
	indexBytes := int(unsafe.Sizeof(int(0)))
	var offsets []int
	var original []T
	switch op.Kind {
	case "argsort":
		size = indexBytes * c.Len
		original = slices.Clone(r.values)
	case "partition-buckets":
		size += indexBytes * (op.Buckets + 1)
		offsets = make([]int, op.Buckets+1)
		next := 0
		for bucket := range offsets {
			for next < len(ranks) && category(r.order(r.values[ranks[next]]), op.Buckets) < bucket {
				next++
			}
			offsets[bucket] = next
		}
	}
	// Float equality here is bit identity, including NaNs and signed zero.
	// Nil means direct `==` on comparable values without per-record closure copies.
	var same func(T, T) bool
	if c.Type == "f64" || c.Type == "reverse_f64" {
		same = func(a, b T) bool { return r.order(a) == r.order(b) }
	}
	eq := same
	if eq == nil {
		eq = func(a, b T) bool { return a == b }
	}

	var buffers [][]T
	var outputs [][]int
	return prepared{
		bytes: size,
		restore: func(batch int) {
			bufferCount := len(buffers)
			buffers = slices.Grow(buffers[:bufferCount], max(0, batch-bufferCount))
			buffers = buffers[:batch]
			for i := range buffers {
				if op.Kind == "argsort" {
					buffers[i] = r.values
					continue
				}
				if buffers[i] == nil {
					buffers[i] = make([]T, c.Len)
				}
				copy(buffers[i], r.values)
				if r.owned {
					for j := range buffers[i] {
						// Retain the independently allocated string until this slot ends.
						v := any(&buffers[i][j]).(*owned)
						v.payload = strings.Clone(v.payload)
					}
				}
			}
			outputs = slices.Grow(outputs[:0], batch)[:batch]
			clear(outputs)
		},
		run: func() {
			for i, values := range buffers {
				outputs[i] = run(values)
			}
		},
		check: func() error {
			if op.Kind == "argsort" && !slices.EqualFunc(r.values, original, eq) {
				return fmt.Errorf("argsort modified the source records")
			}
			for i, values := range buffers {
				if op.Kind == "argsort" {
					if !slices.Equal(outputs[i], ranks) {
						return fmt.Errorf("output differs from the stable index permutation")
					}
					continue
				}
				if !slices.Equal(outputs[i], offsets) {
					return fmt.Errorf("category offsets differ from the reference")
				}
				if err := checkRecords(values, r.values, ranks, op, r.order, wideKey, same); err != nil {
					return err
				}
			}
			return nil
		},
		digest: func() string {
			hash := fnv.New64a()
			const flushBytes = 64 << 10
			buffer := make([]byte, 0, flushBytes+256)
			for _, v := range r.values {
				buffer = r.append(buffer, v)
				if len(buffer) >= flushBytes {
					hash.Write(buffer)
					buffer = buffer[:0]
				}
			}
			if len(buffer) > 0 {
				hash.Write(buffer)
			}
			return fmt.Sprintf("%016x", hash.Sum64())
		},
	}, route
}

func matchRange[T comparable](actual, original []T, expected []int, same func(T, T) bool) bool {
	if same != nil {
		for i, index := range expected {
			if !same(actual[i], original[index]) {
				return false
			}
		}
		return true
	}
	for i, index := range expected {
		if actual[i] != original[index] {
			return false
		}
	}
	return true
}

func matchIndexedRange[T comparable](actual, original []T, localRanks, expected []int, same func(T, T) bool) bool {
	if same != nil {
		for i, index := range expected {
			if !same(actual[localRanks[i]], original[index]) {
				return false
			}
		}
		return true
	}
	for i, index := range expected {
		if actual[localRanks[i]] != original[index] {
			return false
		}
	}
	return true
}

func checkRecords[T comparable](values, original []T, ranks []int, op operation, keyOf func(T) word, wideKey bool, same func(T, T) bool) error {
	matches := func(actual []T, expected []int) bool {
		workers := runtime.GOMAXPROCS(0)
		if workers <= 1 || len(expected) < 65536 {
			return matchRange(actual, original, expected, same)
		}
		chunks := min(workers, len(expected)/32768)
		var failed atomic.Bool
		var wg sync.WaitGroup
		for c := 1; c < chunks; c++ {
			lo := c * len(expected) / chunks
			hi := (c + 1) * len(expected) / chunks
			wg.Add(1)
			go func() {
				defer wg.Done()
				if !matchRange(actual[lo:hi], original, expected[lo:hi], same) {
					failed.Store(true)
				}
			}()
		}
		if !matchRange(actual[:len(expected)/chunks], original, expected[:len(expected)/chunks], same) {
			failed.Store(true)
		}
		wg.Wait()
		return !failed.Load()
	}
	if op.Kind == "select_nth" {
		rank := op.Index
		if same != nil {
			if !same(values[rank], original[ranks[rank]]) {
				return fmt.Errorf("selected record differs from the stable rank")
			}
		} else if values[rank] != original[ranks[rank]] {
			return fmt.Errorf("selected record differs from the stable rank")
		}
		for _, side := range [][2]int{{0, rank}, {rank + 1, len(values)}} {
			sub := values[side[0]:side[1]]
			localRanks := computeRanks(sub, keyOf, operation{Kind: "sort"}, wideKey)
			if !matchIndexedRange(sub, original, localRanks, ranks[side[0]:side[1]], same) {
				return fmt.Errorf("outer region differs from the stable rank membership")
			}
		}
	} else if !matches(values, ranks) {
		return fmt.Errorf("output differs from stable reference (order, permutation or stability)")
	}
	return nil
}
