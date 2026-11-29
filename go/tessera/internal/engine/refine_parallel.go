// SPDX-License-Identifier: BSD-2-Clause

package engine

func refineParallel[T any](records []T, e extractor[T], workers int) {
	if useSerial(len(records), recordBytes[T](), workers) {
		refine(records, &e, allRanks, tileBytes)
		return
	}
	refineParallelRoot(records, &e, workers)
}

// A consumer chooses admission from its source layout. This complete root
// operation retains the ordinary preparation, workspace and scheduling rules.
func refineParallelRoot[T any](records []T, e *extractor[T], workers int) {
	tileLen := tileCapacity[T](tileBytes)
	varying := prepare(records, e.mask, e, tileLen, true)
	if varying == (Uint128{}) {
		return
	}
	var scratch workspace[T]
	sortParallelRoot(records, varying, tileLen, &scratch, e, workers)
}

// Planning and finishing are shared with the serial engine. Parallelism owns
// only root shard movement and the scheduling of disjoint completed buckets.
func sortParallelRoot[T any](records []T, varying Uint128, tileLen int, scratch *workspace[T], e *extractor[T], workers int) {
	if len(records) < 4*tileLen {
		sortNode(records, varying, allRanks, tileLen, scratch, e)
		return
	}
	plan := planNode(records, varying, tileLen, e)
	if finishSparseOrder(records, varying, allRanks, plan, e) {
		return
	}
	if plan.boundary != 0 {
		executeNode(records, varying, allRanks, tileLen, scratch, e, plan)
		return
	}
	radix, classifier, candidate, finished := splitNode(plan, varying)
	if !plan.mode && candidate == (Uint128{}) && tryCountParallelWindow(records, plan.digit, e, workers) {
		return
	}
	recordLen := recordBytes[T]()
	shards := min(workers, max(1, min(len(records), maxInt/recordLen)*recordLen/minTaskBytes))
	finishers := make([]workspace[T], min(workers, 1<<radix))
	partitionParallel(records, radix, &scratch.block, classifier, e, shards, workers, func(worker, bucket int, band []T) {
		if bucket != finished {
			sortChild(band, candidate, allRanks, tileLen, &finishers[worker], e)
		}
	})
}

// Match Rust key::count_keys: summarize disjoint shards, join and reduce them,
// then fill disjoint final runs. No record is written during histogram tasks.
func tryCountParallelWindow[T any](records []T, digit Digit, e *extractor[T], workers int) bool {
	if !canCountWindow(digit, e) {
		return false
	}
	if len(records) == 0 {
		return true
	}
	chunk := ceilDiv(len(records), workers)
	shards := ceilDiv(len(records), chunk)
	partials := make([]keyCounts[T], shards)
	runTasks(workers, shards, func(_, task int) {
		start := task * chunk
		partials[task] = countKeyWindow(records[start:start+min(chunk, len(records)-start)], digit, e)
	})
	counts := partials[0]
	for i := 1; i < len(partials); i++ {
		counts.merge(&partials[i])
	}
	runs := counts.runs(records)
	runTasks(workers, len(runs.values), func(_, bucket int) { runs.fill(bucket) })
	return true
}
