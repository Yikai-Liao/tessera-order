// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"os"
	"os/exec"
	"runtime"
	"slices"
	"sort"
	"sync/atomic"
	"testing"
	"time"
)

func TestParallelShardTail(t *testing.T) {
	type record struct{ key, id int }
	const n = 1349
	rows := make([]record, n)
	for i := range rows {
		rows[i] = record{(i*13 ^ i>>2) & 7, i}
	}
	want := slices.Clone(rows)
	slices.SortStableFunc(want, func(a, b record) int { return a.key - b.key })
	e := extractor[record]{get: func(r *record) Uint128 { return Uint128{Lo: uint64(r.key)} }}
	var scratch blockBuffers[record]
	part := make([]bool, 8)
	partitionParallel(rows, 3, &scratch, blockClassifier{digit: Digit{0, 3}}, &e, 4, 4, func(_, bucket int, band []record) {
		part[bucket] = true
		first := sort.Search(len(want), func(i int) bool { return want[i].key >= bucket })
		if cap(band) != len(band) || !slices.Equal(band, want[first:first+len(band)]) {
			t.Errorf("bucket %d published an incorrect stable band", bucket)
		}
	})
	if !slices.Equal(rows, want) || slices.Contains(part, false) {
		t.Fatal("shard completion changed the final order or skipped a bucket")
	}
}

// Invoke a parallel entry from an actual pool worker, independently of where
// the ordering engine places its key probes or how it divides its records.
func TestParallelWorkerReentry(t *testing.T) {
	previous := runtime.GOMAXPROCS(2)
	t.Cleanup(func() { runtime.GOMAXPROCS(previous) })
	var completed atomic.Int32
	runTasks(2, 2, func(_, _ int) {
		values := make([]uint64, minParallelBytes/8+1)
		for i := range values {
			values[i] = uint64(i) * 0x9e3779b97f4a7c15
		}
		DirectParallel(values, Refine)
		if !slices.IsSorted(values) {
			t.Error("worker reentry did not finish its nested sort")
		}
		completed.Add(1)
	})
	if completed.Load() != 2 {
		t.Fatal("worker reentry returned before joining every nested operation")
	}
}

func TestParallelWorkerPanicStopsClaimingAndJoins(t *testing.T) {
	before := runtime.NumGoroutine()
	started := make(chan struct{})
	panicking := make(chan struct{})
	var finished atomic.Bool
	first, second := new(int), new(int)
	got := func() (value any) {
		defer func() { value = recover() }()
		runTasks(2, 10, func(_, task int) {
			switch task {
			case 0:
				<-started
				close(panicking)
				panic(first)
			case 1:
				close(started)
				<-panicking
				finished.Store(true)
				panic(second)
			default:
				t.Error("claimed a task after both workers had panicked")
			}
		})
		return
	}()
	if (got != first && got != second) || !finished.Load() {
		t.Fatalf("caller recovered %v, joined=%v", got, finished.Load())
	}
	deadline := time.Now().Add(time.Second)
	for runtime.NumGoroutine() > before && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
	if now := runtime.NumGoroutine(); now > before {
		t.Fatalf("goroutines after call = %d, started with %d", now, before)
	}
}

// panic(nil) is distinguishable from Goexit even when the legacy runtime
// setting makes recover return nil for both.
func TestParallelWorkerNilPanic(t *testing.T) {
	if os.Getenv("TESSERA_TEST_PANICNIL") != "1" {
		command := exec.Command(os.Args[0], "-test.run=^TestParallelWorkerNilPanic$")
		command.Env = append(os.Environ(), "GODEBUG=panicnil=1", "TESSERA_TEST_PANICNIL=1")
		if output, err := command.CombinedOutput(); err != nil {
			t.Fatalf("legacy nil panic: %v\n%s", err, output)
		}
		return
	}
	done := make(chan bool)
	go func() {
		exited := true
		defer func() { done <- exited }()
		func() {
			defer func() {
				if value := recover(); value != nil {
					t.Errorf("nil panic became %v", value)
				}
			}()
			runTasks(2, 2, func(_, _ int) { panic(nil) })
			t.Error("runTasks returned after panic")
		}()
		exited = false
	}()
	if <-done {
		t.Fatal("nil panic became Goexit")
	}
}

func TestParallelWorkerGoexitExitsCaller(t *testing.T) {
	var returned atomic.Bool
	done := make(chan struct{})
	go func() {
		defer close(done)
		runTasks(2, 10, func(_, task int) {
			if task == 0 {
				runtime.Goexit()
			}
		})
		returned.Store(true)
	}()
	<-done
	if returned.Load() {
		t.Fatal("runTasks returned after a worker called runtime.Goexit")
	}
}

func TestParallelEntryGates(t *testing.T) {
	for _, probe := range []struct {
		name                       string
		length, recordLen, workers int
		fallback                   bool
	}{
		{"one worker", minParallelBytes, 1, 1, true},
		{"one record", 1, minParallelBytes, 4, true},
		{"zero-sized records", minParallelBytes, 0, 4, true},
		{"below byte budget", minParallelBytes - 1, 1, 4, true},
		{"at byte budget", minParallelBytes, 1, 4, false},
		{"index records below byte budget", minParallelBytes/8 - 1, 8, 4, true},
		{"index records at byte budget", minParallelBytes / 8, 8, 4, false},
	} {
		t.Run(probe.name, func(t *testing.T) {
			if got := useSerial(probe.length, probe.recordLen, probe.workers); got != probe.fallback {
				t.Fatalf("serial fallback = %v, want %v", got, probe.fallback)
			}
		})
	}
}
