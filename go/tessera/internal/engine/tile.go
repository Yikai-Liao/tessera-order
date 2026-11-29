// SPDX-License-Identifier: BSD-2-Clause

package engine

type tileScratch[T any] struct {
	records []T
	ids     []uint16
}

func reserve[T any](storage []T, length int) []T {
	if cap(storage) < length {
		return make([]T, length)
	}
	return storage[:length]
}

// Histogram caches callback classifications. Scatter calls only sealed direct
// encoders, whose classifications cannot change between passes.
func countingPass[T any](source, destination []T, digit Digit, cursor, ids []uint16, e *extractor[T]) uint16 {
	clear(cursor)
	for i := range source {
		bucket := keyDigit(e.get(&source[i]), digit)
		if !e.direct {
			ids[i] = uint16(bucket)
		}
		cursor[bucket]++
	}
	largest := prefixSum(cursor)
	for i := range source {
		var bucket int
		if e.direct {
			bucket = keyDigit(e.get(&source[i]), digit)
		} else {
			bucket = int(ids[i])
		}
		slot := cursor[bucket]
		cursor[bucket]++
		destination[slot] = source[i]
	}
	return largest
}

// Run one pass per digit, last digit first. An odd number of passes
// leaves the result in scratch, so copy it back on normal completion.
func countingPasses[T any](scratch *tileScratch[T], records []T, digits []Digit, counts *[maxDigitBuckets]uint16, e *extractor[T]) uint16 {
	scratch.records = reserve(scratch.records, len(records))
	if !e.direct {
		scratch.ids = reserve(scratch.ids, len(records))
	}
	source, destination := records, scratch.records
	var largest uint16
	for i := len(digits) - 1; i >= 0; i-- {
		digit := digits[i]
		largest = countingPass(source, destination, digit, counts[:1<<digit.Width], scratch.ids, e)
		source, destination = destination, source
	}
	if len(digits)%2 != 0 {
		copy(records, source)
	}
	return largest
}

func sortTile[T any](scratch *tileScratch[T], records []T, varying Uint128, e *extractor[T]) {
	if len(records) < 2 || varying == (Uint128{}) {
		return
	}
	if len(records) <= insertionLimit[T]() {
		insertionLoop(records, maxInt, e)
		return
	}
	plan := planDigits(varying, tileDigitBits(len(records), recordBytes[T]()))
	digit := plan.digits[0]
	if !plan.msd && plan.passes == 1 && tryCountWindow(records, digit, e) {
		return
	}
	var counts [maxDigitBuckets]uint16
	largest := int(countingPasses(scratch, records, plan.digits[:plan.passes], &counts, e))
	if !plan.msd || largest <= 1 {
		return
	}
	// Whole-tile insertion has the same inversion count as separately
	// finishing insertion-sized buckets and skips the boundary walk.
	if largest <= insertionLimit[T]() {
		insertionLoop(records, maxInt, e)
		return
	}
	candidate := varying.andNot(digit.Mask())
	start := 0
	for _, end := range counts[:1<<digit.Width] {
		finishTileChild(scratch, records[start:int(end)], candidate, e)
		start = int(end)
	}
}

func finishTileChild[T any](scratch *tileScratch[T], records []T, candidate Uint128, e *extractor[T]) {
	if len(records) < 2 || candidate == (Uint128{}) {
		return
	}
	if len(records) <= insertionLimit[T]() {
		insertionLoop(records, maxInt, e)
		return
	}
	sortTile(scratch, records, scanVarying(records, candidate, e), e)
}

// When a complete digit covers every varying bit of deterministic self-keys,
// each bucket contains identical record values. Keep one representative and
// count the rest, avoiding record scratch, block movement and inverse codecs.
// Only complete-window callers may use this operation.
func tryCountWindow[T any](records []T, digit Digit, e *extractor[T]) bool {
	if !e.direct || digit.Width < 1 || digit.Width > 8 {
		return false
	}
	var counts [256]int
	representatives := make([]T, 1<<digit.Width)
	for i := range records {
		bucket := keyDigit(e.get(&records[i]), digit)
		if counts[bucket] == 0 {
			representatives[bucket] = records[i]
		}
		counts[bucket]++
	}
	start := 0
	for bucket, count := range counts[:1<<digit.Width] {
		for i := range records[start : start+count] {
			records[start+i] = representatives[bucket]
		}
		start += count
	}
	return true
}

// A counting pass bounds the total by the cursor limit.
func prefixSum(counts []uint16) uint16 {
	var offset, largest uint16
	for i, count := range counts {
		largest = max(largest, count)
		counts[i] = offset
		offset += count
	}
	return largest
}
