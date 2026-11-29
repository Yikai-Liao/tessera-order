// SPDX-License-Identifier: BSD-2-Clause

package engine

type Serial uint8

const (
	Refine Serial = iota
	Indices
)

func Direct[K any](records []K, op Serial, rank int) []int {
	codec := BindKey[K]()
	return runSerial(records, extractor[K]{get: func(record *K) Uint128 { return codec.Encode(*record) }, direct: true, mask: codec.VaryingMask, bulk: codec.bulk}, op, rank)
}

func runSerial[T any](records []T, e extractor[T], op Serial, rank int) []int {
	switch op {
	case Indices:
		return argsort(records, e)
	default:
		refine(records, &e, rank, tileBytes)
	}
	return nil
}
