// SPDX-License-Identifier: BSD-2-Clause

package main

import (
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
	bytes         int
	restore       func(int)
	run           func()
	check         func() error
	digest        func() string
	decodedDigest func() string
}

type rank64 struct {
	key uint64
	idx int
}

type rank128 struct {
	hi, lo uint64
	idx    int
}

// lsdSort64 is a textbook 256-bin LSD counting sort independent of tessera.
// Skipping constant bytes and relying on inherent stability preserves original
// index tie-break order in O(N) time even on a single core.
func lsdSort64(entries []rank64) []rank64 {
	if len(entries) <= 1 {
		return entries
	}
	first := entries[0].key
	var diff uint64
	for _, e := range entries[1:] {
		diff |= e.key ^ first
	}
	if diff == 0 {
		return entries
	}
	src := entries
	dst := make([]rank64, len(entries))
	for shift := uint(0); shift < 64; shift += 8 {
		if (diff>>shift)&0xff == 0 {
			continue
		}
		var counts [256]int
		for _, e := range src {
			counts[(e.key>>shift)&0xff]++
		}
		total := 0
		for i, c := range counts {
			counts[i] = total
			total += c
		}
		for _, e := range src {
			b := (e.key >> shift) & 0xff
			dst[counts[b]] = e
			counts[b]++
		}
		src, dst = dst, src
	}
	return src
}

// lsdSort128 stably sorts 128-bit packed keys by low then high word bytes.
func lsdSort128(entries []rank128) []rank128 {
	if len(entries) <= 1 {
		return entries
	}
	firstHi, firstLo := entries[0].hi, entries[0].lo
	var diffHi, diffLo uint64
	for _, e := range entries[1:] {
		diffHi |= e.hi ^ firstHi
		diffLo |= e.lo ^ firstLo
	}
	if diffHi == 0 && diffLo == 0 {
		return entries
	}
	src := entries
	dst := make([]rank128, len(entries))
	for shift := uint(0); shift < 64; shift += 8 {
		if (diffLo>>shift)&0xff == 0 {
			continue
		}
		var counts [256]int
		for _, e := range src {
			counts[(e.lo>>shift)&0xff]++
		}
		total := 0
		for i, c := range counts {
			counts[i] = total
			total += c
		}
		for _, e := range src {
			b := (e.lo >> shift) & 0xff
			dst[counts[b]] = e
			counts[b]++
		}
		src, dst = dst, src
	}
	for shift := uint(0); shift < 64; shift += 8 {
		if (diffHi>>shift)&0xff == 0 {
			continue
		}
		var counts [256]int
		for _, e := range src {
			counts[(e.hi>>shift)&0xff]++
		}
		total := 0
		for i, c := range counts {
			counts[i] = total
			total += c
		}
		for _, e := range src {
			b := (e.hi >> shift) & 0xff
			dst[counts[b]] = e
			counts[b]++
		}
		src, dst = dst, src
	}
	return src
}

func computeRanks[T any](values []T, keyOf func(T) word, op operation, wideKey bool) []int {
	ranks := make([]int, len(values))
	if op.Kind == "partition-buckets" {
		if op.Buckets <= 1<<17 {
			counts := make([]int, op.Buckets)
			cats := make([]int, len(values))
			for i, v := range values {
				c := category(keyOf(v), op.Buckets)
				cats[i] = c
				counts[c]++
			}
			total := 0
			for i, c := range counts {
				counts[i] = total
				total += c
			}
			for i, c := range cats {
				ranks[counts[c]] = i
				counts[c]++
			}
			return ranks
		}
		entries := make([]rank64, len(values))
		for i, v := range values {
			entries[i] = rank64{key: uint64(category(keyOf(v), op.Buckets)), idx: i}
		}
		sorted := lsdSort64(entries)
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
		sorted := lsdSort128(entries)
		for i, e := range sorted {
			ranks[i] = e.idx
		}
		return ranks
	}
	entries := make([]rank64, len(values))
	for i, v := range values {
		entries[i] = rank64{key: keyOf(v).Lo, idx: i}
	}
	sorted := lsdSort64(entries)
	for i, e := range sorted {
		ranks[i] = e.idx
	}
	return ranks
}

func computeDigest[T any](values []T, appendRecord func([]byte, T) []byte) string {
	hash := fnv.New64a()
	const flushBytes = 64 << 10
	buffer := make([]byte, 0, flushBytes+256)
	for _, v := range values {
		buffer = appendRecord(buffer, v)
		if len(buffer) >= flushBytes {
			hash.Write(buffer)
			buffer = buffer[:0]
		}
	}
	if len(buffer) > 0 {
		hash.Write(buffer)
	}
	return fmt.Sprintf("%016x", hash.Sum64())
}

func assemble[T comparable, K any](c inputCase, req request, input *recordInput, r records[T, K]) (prepared, string) {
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
	var digestVal string
	if input != nil && input.err == nil {
		digestVal = input.digest()
	}
	// Reuse coordinator-exported independent reference ranks when supplied and verified,
	// otherwise compute the independent stable reference locally.
	var ranks []int
	if input != nil && input.ranks != nil && len(input.ranks) == len(r.values) {
		ranks = input.ranks
	} else {
		ranks = computeRanks(r.values, r.order, op, wideKey)
	}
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
			if digestVal != "" {
				return digestVal
			}
			return computeDigest(r.values, r.append)
		},
		decodedDigest: func() string {
			return computeDigest(r.values, r.append)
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
