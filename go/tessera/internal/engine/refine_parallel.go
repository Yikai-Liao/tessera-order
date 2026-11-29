// SPDX-License-Identifier: BSD-2-Clause

package engine

func refineParallel[T any, V encoded](records []T, e extractor[T, V], workers int) {
	tileLen := tileCapacity[T](tileBytes)
	varying := prepare(records, e.mask, &e, tileLen, true)
	if varying == (Uint128{}) {
		return
	}
	var scratch workspace[T]
	if half, narrowed, ok := narrowRoot(varying, &e); ok {
		sortParallelRoot(records, narrowed, tileLen, &scratch, &half, workers)
		return
	}
	sortParallelRoot(records, varying, tileLen, &scratch, &e, workers)
}

// A parallel root consumes the same node plan once. Existing-run splits
// still finish through the serial executor.
func sortParallelRoot[T any, V encoded](records []T, varying Uint128, tileLen int, scratch *workspace[T], e *extractor[T, V], workers int) {
	if len(records) < 4*tileLen {
		sortNode(records, varying, allRanks, tileLen, scratch, e)
		return
	}
	plan := planNode(records, varying, tileLen, e)
	if plan.boundary != 0 {
		executeNode(records, varying, allRanks, tileLen, scratch, e, plan)
		return
	}
	radix, classifier, candidate, finished := splitNode(plan, varying)
	if !plan.mode && candidate == (Uint128{}) && countParallelWindow(records, plan.digit, e, workers) {
		return
	}
	// Rust uses a saturating byte product for the root task budget.
	recordLen := recordBytes[T]()
	shards := min(workers, max(1, min(len(records), maxInt/recordLen)*recordLen/minTaskBytes))
	deferLen := maxInt
	if shards > 1 && candidate != (Uint128{}) {
		deferLen = max(len(records)/shards, minParallelBytes/recordLen, 4*tileLen)
	}
	finishers := make([]workspace[T], min(workers, 1<<radix))
	ends := partitionParallel(records, radix, &scratch.block, classifier, e, shards, workers, func(worker, bucket int, band []T) {
		if candidate == (Uint128{}) || bucket == finished || len(band) > deferLen {
			return
		}
		varying := prepare(band, candidate, e, tileLen, false)
		capacity := parallelTileCapacity[T](len(band), varying, tileLen)
		sortNode(band, varying, allRanks, capacity, &finishers[worker], e)
	})
	// Parent movement and finishers have joined. Release their capacities before
	// descending into oversized buckets, keeping one active parallel root and
	// O(P√n) workspace instead of nesting root storage.
	*scratch = workspace[T]{}
	finishers = nil
	start := 0
	for bucket, end := range ends {
		band := records[start:end:end]
		start = end
		if len(band) > deferLen && bucket != finished {
			varying := prepare(band, candidate, e, tileLen, false)
			if varying != (Uint128{}) {
				sortParallelRoot(band, varying, tileLen, scratch, e, workers)
			}
		}
	}
}

// Enlarge flat-pass children within the byte and cursor budgets. Cap MSD
// children by the cursor-table admission heuristic before enlarging them.
func parallelTileCapacity[T any](length int, varying Uint128, ordinary int) int {
	if length <= tileCapacity[T](finishTileBytes) &&
		(length <= 2*maxDigitBuckets || varying == (Uint128{}) || !planDigits(varying, tileDigitBits(length, recordBytes[T]())).msd) {
		return max(ordinary, length)
	}
	return ordinary
}

func countParallelWindow[T any, V encoded](records []T, digit Digit, e *extractor[T, V], workers int) bool {
	if !canCountWindow(digit, e) {
		return false
	}
	chunk := ceilDiv(len(records), workers)
	shards := ceilDiv(len(records), chunk)
	local := make([][256]int, shards)
	runTasks(workers, shards, func(_, shard int) {
		start := shard * chunk
		histogramWindow(records[start:start+min(chunk, len(records)-start)], digit, e, &local[shard])
	})
	buckets := 1 << digit.Width
	counts := local[0]
	for i := 1; i < len(local); i++ {
		for bucket, count := range local[i][:buckets] {
			counts[bucket] += count
		}
	}

	window := reconstructWindow(records, digit, e, counts[:buckets])
	runTasks(workers, buckets, func(_, bucket int) { window.fill(bucket) })
	return true
}
