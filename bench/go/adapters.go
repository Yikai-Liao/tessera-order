// SPDX-License-Identifier: BSD-2-Clause

package main

import (
	"cmp"
	"math/bits"
	"slices"
	"sort"

	"github.com/Yikai-Liao/tessera-order/go/tessera"
	"github.com/klauspost/radsort"
	"github.com/zhangyunhao116/pdqsort"
)

type directCalls[T any] struct {
	sort, parSort       func([]T)
	argsort, parArgsort func([]T) []int
	selectNth           func([]T, int)
}

type comparison[T any] struct {
	values []T
	cmp    func(T, T) int
}

func (s comparison[T]) Len() int           { return len(s.values) }
func (s comparison[T]) Less(i, j int) bool { return s.cmp(s.values[i], s.values[j]) < 0 }
func (s comparison[T]) Swap(i, j int)      { s.values[i], s.values[j] = s.values[j], s.values[i] }

func indices(n int) []int {
	out := make([]int, n)
	for i := range out {
		out[i] = i
	}
	return out
}

func inPlace[T any](fn func([]T)) func([]T) []int {
	return func(v []T) []int { fn(v); return nil }
}

func category(key word, count int) int {
	divisor := uint64(count)
	_, rem := bits.Div64(key.Hi%divisor, key.Lo, divisor)
	return int(rem)
}

func partitionOffsets[T any](buckets int, key func(T) int, sortFn func([]T)) func([]T) []int {
	return func(v []T) []int {
		offsets := make([]int, buckets+1)
		sortFn(v)
		for _, value := range v {
			offsets[key(value)+1]++
		}
		for i := 1; i < len(offsets); i++ {
			offsets[i] += offsets[i-1]
		}
		return offsets
	}
}

func chooseTessera[T comparable, K any](op operation, parallel bool, r records[T, K]) (func([]T) []int, string) {
	direct := r.key == nil
	switch {
	case op.Kind == "sort" && direct && parallel:
		return inPlace(r.direct.parSort), "ParSort"
	case op.Kind == "sort" && direct:
		return inPlace(r.direct.sort), "Sort"
	case op.Kind == "sort" && parallel:
		return inPlace(func(v []T) { tessera.ParSortByKey(v, r.key) }), "ParSortByKey"
	case op.Kind == "sort":
		return inPlace(func(v []T) { tessera.SortByKey(v, r.key) }), "SortByKey"
	case op.Kind == "argsort" && direct && parallel:
		return r.direct.parArgsort, "ParArgsort"
	case op.Kind == "argsort" && direct:
		return r.direct.argsort, "Argsort"
	case op.Kind == "argsort" && parallel:
		return func(v []T) []int { return tessera.ParArgsortByKey(v, r.key) }, "ParArgsortByKey"
	case op.Kind == "argsort":
		return func(v []T) []int { return tessera.ArgsortByKey(v, r.key) }, "ArgsortByKey"
	case op.Kind == "select_nth" && direct:
		return inPlace(func(v []T) { r.direct.selectNth(v, op.Index) }), "SelectNth"
	case op.Kind == "select_nth":
		return inPlace(func(v []T) { tessera.SelectNthByKey(v, op.Index, r.key) }), "SelectNthByKey"
	case op.Kind == "partition-buckets":
		key := func(v T) int { return category(r.order(v), op.Buckets) }
		return partitionOffsets(op.Buckets, key, func(v []T) { sortCategories(v, key, op.Buckets) }),
			"SortByCachedKey on categories plus offsets"
	default:
		return nil, "unknown operation"
	}
}

func opponentSort[V any](values []V, impl string, rounds int, parallel bool, key func(V) uint64, cmpFn func(V, V) int) {
	switch impl {
	case "go-sort-stable":
		sort.Stable(comparison[V]{values, cmpFn})
	case "go-radsort":
		if parallel {
			var sorter radsort.ParallelSorter[V]
			sorter.SortKey(values, rounds, key)
		} else {
			radsort.SortKey(values, rounds, key)
		}
	default:
		slices.SortStableFunc(values, cmpFn)
	}
}

// chooseCall returns the same route for a capability probe and a prepared batch.
func chooseCall[T comparable, K any](c inputCase, req request, r records[T, K]) (func([]T) []int, string) {
	op, parallel := c.Operation, req.Parallel
	if parallel && op.Kind != "sort" && op.Kind != "argsort" {
		return nil, "operation has no parallel route"
	}
	if parallel && req.Implementation != "go-tessera" && req.Implementation != "go-radsort" {
		return nil, "implementation is serial"
	}
	if req.Implementation == "go-tessera" {
		return chooseTessera(op, parallel, r)
	}
	if req.Implementation == "go-slices-sort" || req.Implementation == "go-pdqsort" {
		if op.Kind != "sort" {
			return nil, "only direct sorting is supported"
		}
		var run func([]T)
		switch c.Type {
		case "u32":
			run = unsignedSort[T, uint32](req.Implementation)
		case "u64":
			run = unsignedSort[T, uint64](req.Implementation)
		default:
			return nil, "requires direct unsigned keys"
		}
		return inPlace(run), map[string]string{
			"go-slices-sort": "slices.Sort", "go-pdqsort": "pdqsort.Slice",
		}[req.Implementation]
	}
	if req.Implementation == "go-radsort" {
		if parallel && req.Threads > 8 {
			return nil, "radsort caps parallel execution at eight workers"
		}
		if c.Type == "u128" && op.Kind != "partition-buckets" {
			return nil, "radsort requires keys of at most 64 bits"
		}
	}
	route := "slices.SortStableFunc"
	switch req.Implementation {
	case "go-slices-stable":
	case "go-sort-stable":
		route = "sort.Stable"
	case "go-radsort":
		route = "radsort.SortKey"
		if parallel {
			route = "radsort.ParallelSorter.SortKey"
		}
	default:
		return nil, "unknown Go implementation"
	}
	order := func(a, b T) int { return wordOrder(r.order(a), r.order(b)) }
	radixRounds := 8
	if c.Type == "u32" || c.Type == "row_u32" {
		radixRounds = 4
	}
	switch op.Kind {
	case "argsort":
		return func(v []T) []int {
			out := indices(len(v))
			opponentSort(out, req.Implementation, radixRounds, parallel,
				func(i int) uint64 { return r.order(v[i]).Lo },
				func(a, b int) int { return order(v[a], v[b]) })
			return out
		}, route + " on indices"
	case "partition-buckets":
		key := func(v T) int { return category(r.order(v), op.Buckets) }
		return partitionOffsets(op.Buckets, key, func(v []T) {
			opponentSort(v, req.Implementation, categoryBytes(op.Buckets), false,
				func(x T) uint64 { return uint64(key(x)) },
				func(a, b T) int { return cmp.Compare(key(a), key(b)) })
		}), route + " on categories plus offsets"
	case "sort", "select_nth":
		run := func(v []T) {
			opponentSort(v, req.Implementation, radixRounds, parallel, func(x T) uint64 { return r.order(x).Lo }, order)
		}
		if req.Implementation == "go-radsort" && (c.Type == "u32" || c.Type == "u64") {
			run, route = radixUnsigned[T](c.Type, parallel)
		}
		if op.Kind == "select_nth" {
			route += " (full sort)"
		}
		return inPlace(run), route
	default:
		return nil, "unknown operation"
	}
}

func unsignedSort[T any, U uint32 | uint64](name string) func([]T) {
	if name == "go-slices-sort" {
		return func(v []T) { slices.Sort(any(v).([]U)) }
	}
	return func(v []T) { pdqsort.Slice(any(v).([]U)) }
}

func radixUnsigned[T any](ty string, parallel bool) (func([]T), string) {
	switch {
	case ty == "u32" && parallel:
		return func(v []T) { radsort.ParallelUint32s(any(v).([]uint32)) }, "radsort.ParallelUint32s"
	case ty == "u32":
		return func(v []T) { radsort.Uint32s(any(v).([]uint32)) }, "radsort.Uint32s"
	case parallel:
		return func(v []T) { radsort.ParallelUint64s(any(v).([]uint64)) }, "radsort.ParallelUint64s"
	default:
		return func(v []T) { radsort.Uint64s(any(v).([]uint64)) }, "radsort.Uint64s"
	}
}

func categoryBytes(count int) int {
	return max(1, (bits.Len(uint(count-1))+7)/8)
}

func sortCategories[T any](values []T, key func(T) int, count int) {
	switch {
	case count-1 <= 0xff:
		tessera.SortByCachedKey(values, func(v *T) uint8 { return uint8(key(*v)) })
	case count-1 <= 0xffff:
		tessera.SortByCachedKey(values, func(v *T) uint16 { return uint16(key(*v)) })
	case count-1 <= 0xffffffff:
		tessera.SortByCachedKey(values, func(v *T) uint32 { return uint32(key(*v)) })
	default:
		tessera.SortByCachedKey(values, func(v *T) uint { return uint(key(*v)) })
	}
}
