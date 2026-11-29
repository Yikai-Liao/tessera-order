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

// Classify once per pass for every key family. The scatter reuses those IDs,
// avoiding another callback through Go's encoded-key binding.
func countingPass[T any](source, destination []T, digit Digit, cursor, ids []uint16, e *extractor[T]) uint16 {
	clear(cursor)
	if e.bulk != nil {
		e.bulk.classify(source, digit, ids)
		for _, bucket := range ids[:len(source)] {
			cursor[bucket]++
		}
	} else {
		for i := range source {
			bucket := keyDigit(e.get(&source[i]), digit)
			ids[i] = uint16(bucket)
			cursor[bucket]++
		}
	}
	largest := prefixSum(cursor)
	for i := range source {
		bucket := int(ids[i])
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
	scratch.ids = reserve(scratch.ids, len(records))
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
func canCountWindow[T any](digit Digit, e *extractor[T]) bool {
	return e.direct && digit.Width >= 1 && digit.Width <= 8
}

func countKeyWindow[T any](records []T, digit Digit, e *extractor[T]) keyCounts[T] {
	if e.bulk != nil {
		return e.bulk.count(records, digit)
	}
	counts := newKeyCounts[T](digit.Width)
	for i := range records {
		counts.add(byte(keyDigit(e.get(&records[i]), digit)), &records[i])
	}
	return counts
}

func tryCountWindow[T any](records []T, digit Digit, e *extractor[T]) bool {
	if !canCountWindow(digit, e) {
		return false
	}
	counts := countKeyWindow(records, digit, e)
	runs := counts.runs(records)
	for bucket := range runs.values {
		runs.fill(bucket)
	}
	return true
}

// Like Rust key::KeyCounts, this summary owns the complete-window histogram
// and final runs. Go retains representatives instead of inverse encoders.
// Storage is allocated only after complete self-key admission.
type keyCounts[T any] struct {
	counts [256]int
	values []T
}

func newKeyCounts[T any](width uint) keyCounts[T] {
	return keyCounts[T]{values: make([]T, 1<<width)}
}

func (counts *keyCounts[T]) add(bucket byte, record *T) {
	if counts.counts[bucket] == 0 {
		counts.values[bucket] = *record
	}
	counts.counts[bucket]++
}

// Merge only disjoint shards of the same complete key window, as Rust
// KeyCounts::merge does. Any nonempty representative identifies that bucket.
func (counts *keyCounts[T]) merge(other *keyCounts[T]) {
	for bucket, count := range other.counts[:len(counts.values)] {
		if counts.counts[bucket] == 0 && count != 0 {
			counts.values[bucket] = other.values[bucket]
		}
		counts.counts[bucket] += count
	}
}

// This is the disjoint-run boundary of Rust KeyCounts::runs. Both schedulers
// consume the same final ranges and fill operation; only task placement differs.
type countedRuns[T any] struct {
	records, values []T
	ends            [257]int
}

func (counts *keyCounts[T]) runs(records []T) countedRuns[T] {
	runs := countedRuns[T]{records: records, values: counts.values}
	for bucket, count := range counts.counts[:len(counts.values)] {
		runs.ends[bucket+1] = runs.ends[bucket] + count
	}
	return runs
}

func (runs *countedRuns[T]) fill(bucket int) {
	run := runs.records[runs.ends[bucket]:runs.ends[bucket+1]]
	value := runs.values[bucket]
	for i := range run {
		run[i] = value
	}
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
