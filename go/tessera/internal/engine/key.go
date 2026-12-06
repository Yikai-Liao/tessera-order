// SPDX-License-Identifier: BSD-2-Clause

package engine

import (
	"fmt"
	"math"
	"unicode/utf8"
)

// Codec maps a key to unsigned order for sorting. Width counts effective bits;
// every encoded key uses Uint128, independently of the caller's key layout.
type Codec[K any] struct {
	Width       uint
	VaryingMask Uint128
	Encode      func(K) Uint128
	bulk        *directOps[K]
}

// Every codec produces the same encoded key. The engine is generic only in
// records; key widths are facts in masks, not another type hierarchy.
type extractor[T any] struct {
	get    func(*T) Uint128
	first  func([]T) int
	direct bool
	mask   Uint128
	bulk   *directOps[T]
}

func directExtractor[K any](codec Codec[K]) extractor[K] {
	return extractor[K]{
		get:    func(record *K) Uint128 { return codec.Encode(*record) },
		direct: true,
		mask:   codec.VaryingMask,
		bulk:   codec.bulk,
	}
}

func newCodec[K any](width uint, encode func(K) Uint128) Codec[K] {
	return Codec[K]{Width: width, VaryingMask: lowMask(width), Encode: encode}
}

var (
	uint8Codec   = integerCodec[uint8]()
	uint16Codec  = integerCodec[uint16]()
	uint32Codec  = integerCodec[uint32]()
	uint64Codec  = integerCodec[uint64]()
	uintCodec    = integerCodec[uint]()
	uintptrCodec = integerCodec[uintptr]()
	int8Codec    = integerCodec[int8]()
	int16Codec   = integerCodec[int16]()
	int32Codec   = integerCodec[int32]()
	int64Codec   = integerCodec[int64]()
	intCodec     = integerCodec[int]()
	float32Codec = newCodec(32,
		func(value float32) Uint128 { return floatBits(math.Float32bits(value)) })
	float64Codec = newCodec(64,
		func(value float64) Uint128 { return floatBits(math.Float64bits(value)) })
)

type sealedKey[K any] interface {
	radixCodec() Codec[K]
}

// BindKey checks the concrete key type before any record or callback access.
// The returned functions use the concrete key type without further dispatch.
func BindKey[K any]() Codec[K] {
	var zero K
	switch key := any(zero).(type) {
	case sealedKey[K]:
		return key.radixCodec()
	case uint8:
		return codecAs[K](uint8Codec)
	case uint16:
		return codecAs[K](uint16Codec)
	case uint32:
		return codecAs[K](uint32Codec)
	case uint64:
		return codecAs[K](uint64Codec)
	case uint:
		return codecAs[K](uintCodec)
	case uintptr:
		return codecAs[K](uintptrCodec)
	case int8:
		return codecAs[K](int8Codec)
	case int16:
		return codecAs[K](int16Codec)
	case int32:
		return codecAs[K](int32Codec)
	case int64:
		return codecAs[K](int64Codec)
	case int:
		return codecAs[K](intCodec)
	case float32:
		return codecAs[K](float32Codec)
	case float64:
		return codecAs[K](float64Codec)
	case bool:
		return codecAs[K](boolCodec())
	case [1]byte:
		return codecAs[K](byteArrayCodec[[1]byte]())
	case [2]byte:
		return codecAs[K](byteArrayCodec[[2]byte]())
	case [3]byte:
		return codecAs[K](byteArrayCodec[[3]byte]())
	case [4]byte:
		return codecAs[K](byteArrayCodec[[4]byte]())
	case [5]byte:
		return codecAs[K](byteArrayCodec[[5]byte]())
	case [6]byte:
		return codecAs[K](byteArrayCodec[[6]byte]())
	case [7]byte:
		return codecAs[K](byteArrayCodec[[7]byte]())
	case [8]byte:
		return codecAs[K](byteArrayCodec[[8]byte]())
	case [9]byte:
		return codecAs[K](byteArrayCodec[[9]byte]())
	case [10]byte:
		return codecAs[K](byteArrayCodec[[10]byte]())
	case [11]byte:
		return codecAs[K](byteArrayCodec[[11]byte]())
	case [12]byte:
		return codecAs[K](byteArrayCodec[[12]byte]())
	case [13]byte:
		return codecAs[K](byteArrayCodec[[13]byte]())
	case [14]byte:
		return codecAs[K](byteArrayCodec[[14]byte]())
	case [15]byte:
		return codecAs[K](byteArrayCodec[[15]byte]())
	case [16]byte:
		return codecAs[K](byteArrayCodec[[16]byte]())
	default:
		panic(fmt.Sprintf("tessera: unsupported key type %T", (*K)(nil)))
	}
}

// The matching switch arm proves K and T are the same concrete type.
func codecAs[K, T any](codec Codec[T]) Codec[K] {
	return any(codec).(Codec[K])
}

// Integer encodings share one rule: narrow the raw bits and flip the sign
// bit for signed types. Codecs are bound once, outside record access.
type integer interface {
	uint8 | uint16 | uint32 | uint64 | uint | uintptr | int8 | int16 | int32 | int64 | int
}

// One static integer encoding is shared by value callbacks and bulk counting.
// Signed encodings differ only in their sign bit; ordinary generic integer
// arithmetic lets the compiler specialize this leaf without another key axis.
func integerEncoding[K integer](value K) Uint128 {
	var zero K
	if ^zero >= zero {
		return Uint128{Lo: uint64(value)}
	}
	sign := uint64(1) << (recordBytes[K]()*8 - 1)
	return Uint128{Lo: uint64(value)&(sign|(sign-1)) ^ sign}
}

func integerCodec[K integer]() Codec[K] {
	codec := newCodec(uint(recordBytes[K]()*8), integerEncoding[K])
	codec.bulk = &directOps[K]{varying: integerVarying[K], count: integerWindow[K], classify: integerClassify[K]}
	return codec
}

func (Uint128) radixCodec() Codec[Uint128] {
	return newCodec(128, func(value Uint128) Uint128 { return value })
}

func (Int128) radixCodec() Codec[Int128] {
	const sign = uint64(1) << 63
	return newCodec(128, func(value Int128) Uint128 {
		return Uint128{Hi: uint64(value.Hi) ^ sign, Lo: value.Lo}
	})
}

func floatBits[U uint32 | uint64](raw U) Uint128 {
	sign := ^U(0) ^ (^U(0) >> 1)
	if raw&sign != 0 {
		return Uint128{Lo: uint64(^raw)}
	}
	return Uint128{Lo: uint64(raw ^ sign)}
}

func boolCodec() Codec[bool] {
	codec := newCodec(8, func(value bool) Uint128 {
		if value {
			return Uint128{Lo: 1}
		}
		return Uint128{}
	})
	codec.VaryingMask = Uint128{Lo: 1}
	return codec
}

type CharKey struct {
	value rune
}

func NewChar(value rune) CharKey {
	if !utf8.ValidRune(value) {
		panic("tessera: invalid Unicode scalar")
	}
	return CharKey{value}
}

func (CharKey) radixCodec() Codec[CharKey] {
	codec := newCodec(32, func(value CharKey) Uint128 {
		return Uint128{Lo: uint64(value.value)}
	})
	codec.VaryingMask = Uint128{Lo: 0x001f_ffff}
	return codec
}

type byteArray interface {
	[1]byte | [2]byte | [3]byte | [4]byte | [5]byte | [6]byte | [7]byte | [8]byte |
		[9]byte | [10]byte | [11]byte | [12]byte | [13]byte | [14]byte | [15]byte | [16]byte
}

// Fixed byte arrays use big-endian digits, with zeroes above the effective width.
func packArray[A byteArray](value A) Uint128 {
	var bits Uint128
	for i := 0; i < max(len(value)-8, 0); i++ {
		bits.Hi = bits.Hi<<8 | uint64(value[i])
	}
	for i := max(len(value)-8, 0); i < len(value); i++ {
		bits.Lo = bits.Lo<<8 | uint64(value[i])
	}
	return bits
}

func byteArrayCodec[K byteArray]() Codec[K] {
	var zero K
	return newCodec(uint(len(zero))*8, packArray[K])
}

type ReverseKey[K any] struct {
	Value K
}

func (ReverseKey[K]) radixCodec() Codec[ReverseKey[K]] {
	inner := BindKey[K]()
	reverseMask := lowMask(inner.Width)
	codec := newCodec(inner.Width, func(key ReverseKey[K]) Uint128 {
		return inner.Encode(key.Value).xor(reverseMask)
	})
	codec.VaryingMask = inner.VaryingMask
	return codec
}

type PairKey[A, B any] struct {
	First  A
	Second B
}

func (PairKey[A, B]) radixCodec() Codec[PairKey[A, B]] {
	first, second := BindKey[A](), BindKey[B]()
	width := first.Width + second.Width
	if width > 128 {
		panic("tessera: composite key exceeds 128 encoded bits")
	}
	codec := newCodec(width, func(key PairKey[A, B]) Uint128 {
		return first.Encode(key.First).lsh(second.Width).or(second.Encode(key.Second))
	})
	codec.VaryingMask = first.VaryingMask.lsh(second.Width).or(second.VaryingMask)
	return codec
}

// digit is one pass worth of bits starting at shift.
type digit struct {
	shift, width uint
}

func coveringDigit(varying Uint128) digit {
	low := trailingBits(varying)
	return digit{shift: low, width: uint(varying.bitLen()) - low}
}

func (d digit) mask() Uint128 {
	return lowMask(d.width).lsh(d.shift)
}

func (d digit) bucket(encoded Uint128) int {
	return int(encoded.rsh(d.shift).Lo & (uint64(1)<<d.width - 1))
}
