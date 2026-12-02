// SPDX-License-Identifier: BSD-2-Clause

package engine

type Serial uint8

const (
	Refine Serial = iota
	Indices
)

// AllRanks requests every position. Movement completes every band,
// including those that do not contain a single requested rank.
const AllRanks = -1

func Direct[K any](records []K, op Serial, rank int) []int {
	return runSerial(records, directExtractor(BindKey[K]()), op, rank)
}

func runSerial[T any](records []T, e extractor[T], op Serial, rank int) []int {
	if op == Indices {
		return argsort(records, e)
	}
	refine(records, &e, rank)
	return nil
}

// Keyed operations bind a typed integer reader once. Its scan is Rust
// order::by_key: retain the previous key and call the user once per record.
// Other keys retain the ordinary encoded reader.
// Keep this binding separate from parallel entry: a possible goroutine path
// makes capturing callbacks escape even on ordered serial calls.
func Keyed[T, K any](records []T, key func(*T) K, op Serial, rank int) []int {
	codec := BindKey[K]()
	switch key := any(key).(type) {
	case func(*T) uint8:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) uint16:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) uint32:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) uint64:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) uint:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) uintptr:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) int8:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) int16:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) int32:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) int64:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	case func(*T) int:
		return keyedInteger(records, key, codec.VaryingMask, op, rank)
	}
	return runSerial(records, extractor[T]{get: func(record *T) Uint128 { return codec.Encode(key(record)) }, mask: codec.VaryingMask}, op, rank)
}

type keyedIntegerReader[T any, I integer] struct{ key func(*T) I }

func (r keyedIntegerReader[T, I]) encoded(record *T) Uint128 {
	return integerEncoding(r.key(record))
}

func (r keyedIntegerReader[T, I]) first(records []T) int {
	if len(records) == 0 {
		return -1
	}
	previous := r.key(&records[0])
	for i := 1; i < len(records); i++ {
		current := r.key(&records[i])
		if current < previous {
			return i - 1
		}
		previous = current
	}
	return -1
}

func keyedInteger[T any, I integer](records []T, key func(*T) I, mask Uint128, op Serial, rank int) []int {
	reader := keyedIntegerReader[T, I]{key}
	return runSerial(records, extractor[T]{get: reader.encoded, first: reader.first, mask: mask}, op, rank)
}

// Rust key::Direct/DirectKeys bind complete operations over native records.
// These Go bindings keep the same scan and histogram algorithms while moving
// indirect calls outside their loops. ByKey never receives these operations.
type directOps[T any] struct {
	varying  func([]T, Uint128) Uint128
	count    func([]T, digit) keyCounts[T]
	classify func([]T, digit, []uint16)
}

func integerVarying[K integer](records []K, candidate Uint128) Uint128 {
	return scanVariationBatches(records, candidate, func(chunk []K) variationSummary {
		union, intersection := chunk[0], chunk[0]
		for _, key := range chunk[1:] {
			union |= key
			intersection &= key
		}
		// Flipping a constant sign bit does not change union XOR intersection.
		return variationSummary{Uint128{Lo: uint64(union)}, Uint128{Lo: uint64(intersection)}}
	})
}

// This is Rust KeyCounts::count over Go integer records: bind shift and mask
// once, use the shared static encoding and update a bounded byte-indexed table.
func integerWindow[K integer](records []K, d digit) keyCounts[K] {
	counts := newKeyCounts[K](d.width)
	mask := uint64(1)<<d.width - 1
	shift := d.shift
	for i := range records {
		bucket := byte(integerEncoding(records[i]).Lo >> shift & mask)
		counts.add(bucket, &records[i])
	}
	return counts
}

// Prefill the classification IDs used by Rust tile::counting_pass. Keeping
// caller-owned cursor arrays out of this function-value boundary lets Go keep
// those tables on the stack; the shared histogram reads the compact IDs.
func integerClassify[K integer](records []K, d digit, ids []uint16) {
	mask := uint64(1)<<d.width - 1
	shift := d.shift
	for i, record := range records {
		ids[i] = uint16(integerEncoding(record).Lo >> shift & mask)
	}
}
