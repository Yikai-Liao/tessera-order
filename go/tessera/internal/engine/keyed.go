// SPDX-License-Identifier: BSD-2-Clause

package engine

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
