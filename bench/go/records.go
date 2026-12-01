// SPDX-License-Identifier: BSD-2-Clause

package main

import (
	"cmp"
	"encoding/binary"
	"fmt"
	"io"
	"math"
	"unsafe"

	"github.com/Yikai-Liao/tessera-order/go/tessera"
)

const (
	fnvOffset64 uint64 = 14695981039346656037
	fnvPrime64  uint64 = 1099511628211
)

func fnv64aWrite(h uint64, data []byte) uint64 {
	for _, b := range data {
		h ^= uint64(b)
		h *= fnvPrime64
	}
	return h
}

type word = tessera.Uint128

func floatOrder(raw uint64) uint64 {
	return raw ^ (uint64(int64(raw)>>63) | 1<<63)
}

func wordOrder(a, b word) int {
	if a.Hi != b.Hi {
		return cmp.Compare(a.Hi, b.Hi)
	}
	return cmp.Compare(a.Lo, b.Lo)
}

type row32 struct{ key, index uint32 }
type row64 struct {
	key   uint64
	index uint32
	_     uint32
}
type wide struct {
	key     uint64
	payload [120]byte
}
type owned struct {
	key     uint64
	payload string
	_       [8]byte
}

type records[T comparable, K any] struct {
	values []T
	key    func(*T) K
	order  func(T) word
	append func([]byte, T) []byte
	direct directCalls[T]
	owned  bool
}

// recordInput reads the canonical logical-record stream from the coordinator.
// One reusable byte buffer keeps transport independent of the measured batches,
// hashing the exact decoded bytes in one pass without re-serialization.
type recordInput struct {
	reader  io.Reader
	buffer  []byte
	hash    uint64
	started bool
	ranks   []int
	err     error
}

func (input *recordInput) read(size int) []byte {
	if input.err != nil {
		return nil
	}
	if size < 0 {
		input.err = fmt.Errorf("invalid record field length")
		return nil
	}
	if !input.started {
		input.hash = fnvOffset64
		input.started = true
	}
	if cap(input.buffer) < size {
		input.buffer = make([]byte, size)
	}
	data := input.buffer[:size]
	_, input.err = io.ReadFull(input.reader, data)
	if input.err == nil {
		input.hash = fnv64aWrite(input.hash, data)
	}
	return data
}

func (input *recordInput) digest() string {
	if !input.started {
		return fmt.Sprintf("%016x", fnvOffset64)
	}
	return fmt.Sprintf("%016x", input.hash)
}

func materialize[T any](c inputCase, input *recordInput, width int, convert func([]byte) T) []T {
	if input == nil {
		return nil
	}
	values := make([]T, c.Len)
	chunkLen := max(1, (1<<20)/width)
	for i := 0; i < len(values); {
		n := min(chunkLen, len(values)-i)
		raw := input.read(n * width)
		if input.err != nil {
			return nil
		}
		for j, off := 0, 0; j < n; j, off = j+1, off+width {
			values[i+j] = convert(raw[off : off+width])
		}
		i += n
	}
	return values
}

func materializeOwned(c inputCase, input *recordInput) []owned {
	if input == nil {
		return nil
	}
	u64 := binary.LittleEndian.Uint64
	values := make([]owned, c.Len)
	for i := range values {
		raw := input.read(16)
		if input.err != nil {
			return nil
		}
		key, size := u64(raw), u64(raw[8:])
		if size > uint64(^uint(0)>>1) {
			input.err = fmt.Errorf("invalid payload length")
			return nil
		}
		payload := input.read(int(size))
		if input.err != nil {
			return nil
		}
		values[i] = owned{key: key, payload: string(payload)}
	}
	return values
}

func prepare(c inputCase, req request, input *recordInput) (prepared, string) {
	u32 := binary.LittleEndian.Uint32
	u64 := binary.LittleEndian.Uint64
	f64 := func(raw []byte) float64 { return math.Float64frombits(u64(raw)) }
	append64 := binary.LittleEndian.AppendUint64
	order64 := func(value uint64) word { return word{Lo: value} }
	orderFloat := func(value float64) word { return word{Lo: floatOrder(math.Float64bits(value))} }
	switch c.Type {
	case "u32":
		return direct(c, req, input, materialize(c, input, 4, u32),
			func(v uint32) word { return order64(uint64(v)) }, func(b []byte, v uint32) []byte {
				return binary.LittleEndian.AppendUint32(b, v)
			})
	case "u64":
		return direct(c, req, input, materialize(c, input, 8, u64), order64, append64)
	case "u128":
		return direct(c, req, input, materialize(c, input, 16, decodeUint128),
			func(v word) word { return v }, func(b []byte, v word) []byte { return append64(append64(b, v.Lo), v.Hi) })
	case "f64":
		return direct(c, req, input, materialize(c, input, 8, f64), orderFloat,
			func(b []byte, v float64) []byte { return append64(b, math.Float64bits(v)) })
	case "reverse_u64":
		return direct(c, req, input, materialize(c, input, 8, func(raw []byte) tessera.ReverseKey[uint64] { return tessera.Reverse(u64(raw)) }),
			func(v tessera.ReverseKey[uint64]) word { return order64(^v.Value) },
			func(b []byte, v tessera.ReverseKey[uint64]) []byte { return append64(b, v.Value) })
	case "reverse_f64":
		return direct(c, req, input, materialize(c, input, 8, func(raw []byte) tessera.ReverseKey[float64] { return tessera.Reverse(f64(raw)) }),
			func(v tessera.ReverseKey[float64]) word { return order64(^orderFloat(v.Value).Lo) },
			func(b []byte, v tessera.ReverseKey[float64]) []byte { return append64(b, math.Float64bits(v.Value)) })
	case "row_u32":
		return keyedRecord(c, req, input, materialize(c, input, 8, decodeRow32),
			func(v *row32) uint32 { return v.key }, false, func(b []byte, v row32) []byte {
				return binary.LittleEndian.AppendUint32(binary.LittleEndian.AppendUint32(b, v.key), v.index)
			})
	case "row_u64":
		return keyedRecord(c, req, input, materialize(c, input, 12, func(raw []byte) row64 { return row64{key: u64(raw), index: u32(raw[8:])} }),
			func(v *row64) uint64 { return v.key }, false, func(b []byte, v row64) []byte {
				return binary.LittleEndian.AppendUint32(append64(b, v.key), v.index)
			})
	case "record128", "rec128_u64":
		return keyedRecord(c, req, input, materialize(c, input, 128, func(raw []byte) wide {
			value := wide{key: u64(raw)}
			copy(value.payload[:], raw[8:])
			return value
		}), func(v *wide) uint64 { return v.key }, false, func(b []byte, v wide) []byte {
			return append(append64(b, v.key), v.payload[:]...)
		})
	case "owned":
		return keyedRecord(c, req, input, materializeOwned(c, input),
			func(v *owned) uint64 { return v.key }, true, func(b []byte, v owned) []byte {
				return append(append64(append64(b, v.key), uint64(len(v.payload))), v.payload...)
			})
	default:
		return prepared{}, "unsupported record type"
	}
}

// The canonical wire layout stores the low word first, both little-endian.
func decodeUint128(raw []byte) word {
	return word{Lo: binary.LittleEndian.Uint64(raw), Hi: binary.LittleEndian.Uint64(raw[8:])}
}

// Canonical rows store the key before the source index, both little-endian.
func decodeRow32(raw []byte) row32 {
	return row32{key: binary.LittleEndian.Uint32(raw), index: binary.LittleEndian.Uint32(raw[4:])}
}

func direct[T comparable](c inputCase, req request, input *recordInput, values []T, order func(T) word, appendRecord func([]byte, T) []byte) (prepared, string) {
	return assemble(c, req, input, records[T, T]{values: values, order: order, append: appendRecord,
		direct: directCalls[T]{tessera.Sort[T], tessera.ParSort[T], tessera.Argsort[T], tessera.ParArgsort[T],
			func(v []T, i int) { tessera.SelectNth(v, i) }},
	})
}

func keyedRecord[T comparable, K uint32 | uint64](c inputCase, req request, input *recordInput, values []T, key func(*T) K, owned bool, enc func([]byte, T) []byte) (prepared, string) {
	return assemble(c, req, input, records[T, K]{
		values: values, key: key, owned: owned, append: enc,
		order: func(v T) word { return word{Lo: uint64(key(&v))} },
	})
}

func recordSize[T any]() int {
	var zero T
	return int(unsafe.Sizeof(zero))
}
