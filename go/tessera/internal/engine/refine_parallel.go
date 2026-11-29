// SPDX-License-Identifier: BSD-2-Clause

package engine

func refineParallel[T any](records []T, e extractor[T], workers int) {
	if useSerial(len(records), recordBytes[T](), workers) {
		refine(records, &e, allRanks, tileBytes)
		return
	}
	tileLen := tileCapacity[T](tileBytes)
	varying := prepare(records, e.mask, &e, tileLen, true)
	if varying == (Uint128{}) {
		return
	}
	var scratch workspace[T]
	sortParallelRoot(records, varying, tileLen, &scratch, &e, workers)
}

// Planning and finishing are shared with the serial engine. Parallelism owns
// only root shard movement and the scheduling of disjoint completed buckets.
func sortParallelRoot[T any](records []T, varying Uint128, tileLen int, scratch *workspace[T], e *extractor[T], workers int) {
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
	if !plan.mode && candidate == (Uint128{}) && tryCountWindow(records, plan.digit, e) {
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
