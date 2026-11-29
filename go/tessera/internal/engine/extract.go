// SPDX-License-Identifier: BSD-2-Clause

package engine

// Every codec produces the same encoded key. The engine is generic only in
// records; key widths are facts in masks, not another type hierarchy.
type extractor[T any] struct {
	get    func(*T) Uint128
	first  func([]T) int
	direct bool
	mask   Uint128
	bulk   *directOps[T]
}

func less(a, b Uint128) bool                { return a.Hi < b.Hi || a.Hi == b.Hi && a.Lo < b.Lo }
func keyDigit(key Uint128, digit Digit) int { return int(digit.Bucket(key)) }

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
