// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"runtime"
	"sync"
)

const (
	// The archived experiment did not reliably win at 512 KiB.
	minParallelBytes = 1 << 20
	// Nearby sizes showed no reliable win in the Rust root task experiment.
	minTaskBytes = 256 * 1024
)

func DirectParallel[K any](records []K, op Serial) []int {
	workers := runtime.GOMAXPROCS(0)
	if op != Indices && useSerial(len(records), recordBytes[K](), workers) {
		return Direct(records, op, AllRanks)
	}
	return runParallel(records, directExtractor(BindKey[K]()), op, workers)
}

func KeyedParallel[T, K any](records []T, key func(*T) K, op Serial) []int {
	workers := runtime.GOMAXPROCS(0)
	if op != Indices && useSerial(len(records), recordBytes[T](), workers) {
		return Keyed(records, key, op, AllRanks)
	}
	codec := BindKey[K]()
	return runParallel(records, extractor[T]{get: func(record *T) Uint128 { return codec.Encode(key(record)) }, mask: codec.VaryingMask}, op, workers)
}

func useSerial(length, recordLen, workers int) bool {
	return workers == 1 || length < 2 || recordLen == 0 || length < ceilDiv(minParallelBytes, recordLen)
}

func runParallel[T any](records []T, e extractor[T], op Serial, workers int) []int {
	if op == Indices {
		return argsortParallel(records, e, workers)
	}
	refineParallel(records, e, workers)
	return nil
}

// runTasks joins the entire phase before propagating a worker panic. A worker
// that leaves through runtime.Goexit has not finished its task, so the caller
// leaves the same way after the join, as singleflight does, rather than
// returning a partial result. The queue lock covers claims and cancellation
// and is released before user code.
func runTasks(workers, tasks int, run func(worker, task int)) {
	if min(workers, tasks) <= 1 {
		for task := range tasks {
			run(0, task)
		}
		return
	}

	var group sync.WaitGroup
	var queue sync.Mutex
	var panicValue any
	panicked, exited := false, false
	next := 0
	for worker := range min(workers, tasks) {
		group.Go(func() {
			finished, recovered := false, false
			var value any
			defer func() {
				if finished {
					return
				}
				queue.Lock()
				if recovered {
					if !panicked {
						panicValue = value
					}
					panicked = true
				} else {
					exited = true
				}
				queue.Unlock()
			}()
			// Recovery returns from this inner call even for panic(nil) with
			// GODEBUG=panicnil=1. Goexit runs defers but never reaches recovered.
			func() {
				defer func() {
					if !finished {
						value = recover()
					}
				}()
				for {
					queue.Lock()
					if next == tasks || panicked || exited {
						queue.Unlock()
						finished = true
						return
					}
					task := next
					next++
					queue.Unlock()
					run(worker, task)
				}
			}()
			recovered = true
		})
	}
	group.Wait()
	if panicked {
		panic(panicValue)
	}
	if exited {
		runtime.Goexit()
	}
}

func runSlices[T any](records []T, workers int, fn func(task int, shard []T, start int)) {
	if len(records) == 0 {
		return
	}
	chunk := ceilDiv(len(records), max(workers, 1))
	tasks := ceilDiv(len(records), chunk)
	runTasks(workers, tasks, func(_, task int) {
		start := task * chunk
		fn(task, records[start:min(start+chunk, len(records))], start)
	})
}

func ceilDiv(length, parts int) int {
	if length%parts == 0 {
		return length / parts
	}
	return length/parts + 1
}
