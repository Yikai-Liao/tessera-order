// SPDX-License-Identifier: BSD-2-Clause

package main

import (
	"bytes"
	"cmp"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"hash/fnv"
	"math"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
)

// Literal records protect byte preservation, including payload and NaN bits.
// Structured-key oracles check field meaning independently of re-encoding.
func TestCanonicalRecordDecoding(t *testing.T) {
	wide := make([]byte, 128)
	for i := range wide {
		wide[i] = byte(i)
	}
	owned := binary.LittleEndian.AppendUint64(nil, 9)
	owned = binary.LittleEndian.AppendUint64(owned, 16)
	owned = append(owned, "0000000000000000"...)
	for _, tc := range []struct {
		ty    string
		width int
		data  []byte
	}{
		{"u32", 4, []byte{255, 254, 253, 252}},
		{"u64", 8, []byte{1, 2, 3, 4, 5, 6, 7, 8}},
		{"u128", 16, []byte{1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16}},
		{"f64", 8, binary.LittleEndian.AppendUint64(nil, 0x7ff8000000000001)},
		{"reverse_u64", 8, binary.LittleEndian.AppendUint64(nil, 0x800000000000000a)},
		{"reverse_f64", 8, binary.LittleEndian.AppendUint64(nil, 0x8000000000000000)},
		{"row_u32", 8, []byte{4, 3, 2, 1, 8, 7, 6, 5}},
		{"row_u64", 16, []byte{8, 7, 6, 5, 4, 3, 2, 1, 0, 0, 0, 0}},
		{"record128", 128, wide}, {"rec128_u64", 128, wide},
		{"owned", 32, owned},
	} {
		t.Run(tc.ty, func(t *testing.T) {
			if tc.ty == "u128" {
				decoded := decodeUint128(tc.data)
				if decoded.Hi != 0x100f0e0d0c0b0a09 || decoded.Lo != 0x0807060504030201 {
					t.Fatalf("decoded u128 words = %#v", decoded)
				}
			}
			if tc.ty == "row_u32" {
				if decoded := decodeRow32(tc.data); decoded != (row32{key: 0x01020304, index: 0x05060708}) {
					t.Fatalf("decoded row_u32 fields = %#v", decoded)
				}
			}
			source := recordInput{reader: bytes.NewReader(tc.data)}
			slot, route := prepare(inputCase{Type: tc.ty, Len: 1, Operation: operation{Kind: "sort"}},
				request{Implementation: "go-tessera", Threads: 1, RecordBytes: tc.width}, &source)
			if source.err != nil || slot.digest == nil || slot.decodedDigest == nil {
				t.Fatalf("%s: %v", route, source.err)
			}
			hash := fnv.New64a()
			hash.Write(tc.data)
			want := fmt.Sprintf("%016x", hash.Sum64())
			if got := slot.digest(); got != want {
				t.Fatalf("stream digest: got %s want %s", got, want)
			}
			if got := slot.decodedDigest(); got != want {
				t.Fatalf("decoded digest: got %s want %s", got, want)
			}
			if err := verifyPrepared(slot); err != nil {
				t.Fatal(err)
			}
		})
	}
}

func TestDeclines(t *testing.T) {
	for _, tc := range []struct {
		name, implementation, ty, op, reason string
		threads, width                       int
	}{
		{"parallel-operation", "go-tessera", "u64", "select_nth", "operation has no parallel route", 2, 8},
		{"serial-implementation", "go-sort-stable", "u64", "sort", "implementation is serial", 2, 8},
		{"direct-operation", "go-slices-sort", "u32", "argsort", "only direct sorting is supported", 1, 4},
		{"direct-type", "go-pdqsort", "f64", "sort", "requires direct unsigned keys", 1, 8},
		{"radix-workers", "go-radsort", "u64", "sort", "radsort caps parallel execution at eight workers", 9, 8},
		{"radix-width", "go-radsort", "u128", "sort", "radsort requires keys of at most 64 bits", 1, 16},
		{"record-width", "go-tessera", "u64", "sort", "record width differs from the catalog", 1, 4},
		{"unknown-type", "go-tessera", "invalid", "sort", "unsupported record type", 1, 8},
		{"unknown-implementation", "invalid", "u64", "sort", "unknown Go implementation", 1, 8},
		{"unknown-operation", "go-tessera", "u64", "invalid", "unknown operation", 1, 8},
	} {
		t.Run(tc.name, func(t *testing.T) {
			c := inputCase{Type: tc.ty, Operation: operation{Kind: tc.op}}
			req := request{Implementation: tc.implementation, Threads: tc.threads, Parallel: tc.threads > 1, RecordBytes: tc.width}
			p, reason := prepare(c, req, nil)
			if p.bytes != 0 || reason != tc.reason {
				t.Fatalf("got %d bytes and %q, expected decline %q", p.bytes, reason, tc.reason)
			}
		})
	}
}

func TestVerifyWithoutTiming(t *testing.T) {
	old := runtime.GOMAXPROCS(1)
	defer runtime.GOMAXPROCS(old)
	c := inputCase{Type: "row_u64", Len: 32, Operation: operation{Kind: "partition-buckets", Buckets: 17}}
	req := request{Case: c, ID: "go/partition-buckets/row_u64/d16/32/s1/17/serial",
		Implementation: "go-tessera", Threads: 1, RecordBytes: 16}
	var source, replies bytes.Buffer
	for _, action := range []string{"list", "verify"} {
		req.Action = action
		if err := json.NewEncoder(&source).Encode(req); err != nil {
			t.Fatal(err)
		}
		if action == "verify" {
			for i := 0; i < c.Len; i++ {
				source.Write(binary.LittleEndian.AppendUint64(nil, uint64(i%16)))
				source.Write(binary.LittleEndian.AppendUint32(nil, uint32(i)))
			}
		}
	}
	if err := serve(&source, &replies); err != nil {
		t.Fatal(err)
	}
	for _, line := range strings.Split(strings.TrimSpace(replies.String()), "\n") {
		if !strings.Contains(line, req.ID) || !strings.Contains(line, "SortByCachedKey") || strings.Contains(line, "elapsed_ns") {
			t.Errorf("unexpected verification reply: %s", line)
		}
	}
}

func TestVerifyGates(t *testing.T) {
	for _, tc := range []struct {
		name, input, want string
	}{
		{"wrong-workers", `{"action":"verify","threads":0}`, "GOMAXPROCS differs"},
		{"unprepared-batch", `{"action":"batch","batch":1}`, "batch requires"},
		{"unknown-action", `{"action":"other"}`, "unknown worker request"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			err := serve(strings.NewReader(tc.input+"\n"), &bytes.Buffer{})
			if err == nil || !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("got %v, expected %q", err, tc.want)
			}
		})
	}
}

func TestCanonicalStreamFraming(t *testing.T) {
	old := runtime.GOMAXPROCS(1)
	defer runtime.GOMAXPROCS(old)
	req := request{Action: "prepare", Case: inputCase{Type: "u64", Len: 1, Operation: operation{Kind: "sort"}},
		Implementation: "go-tessera", RecordBytes: 8, Threads: 1}
	for _, truncated := range []bool{false, true} {
		var source, replies bytes.Buffer
		json.NewEncoder(&source).Encode(req)
		data := binary.LittleEndian.AppendUint64(nil, 10) // Binary contains a JSON-line delimiter.
		if truncated {
			source.Write(data[:7])
		} else {
			source.Write(data)
			source.WriteString("{\"action\":\"batch\",\"batch\":1}\n")
		}
		err := serve(&source, &replies)
		if truncated {
			if err == nil || !strings.Contains(err.Error(), "canonical records") {
				t.Fatalf("accepted truncated input: %v", err)
			}
			continue
		}
		if err != nil {
			t.Fatal(err)
		}
		lines := strings.Split(strings.TrimSpace(replies.String()), "\n")
		if len(lines) != 2 || !strings.Contains(lines[0], "digest") || !strings.Contains(lines[1], "elapsed_ns") {
			t.Fatalf("unexpected framed replies %s", replies.String())
		}
	}
}

func TestArgsortVerifierRejectsSourceMutation(t *testing.T) {
	for _, mutate := range []bool{false, true} {
		values := []float64{math.Float64frombits(0x7ff8000000000001), math.Copysign(0, -1), 0}
		input := inputCase{Type: "f64", Len: len(values), Operation: operation{Kind: "argsort"}}
		slot, route := assemble(input, request{Implementation: "go-tessera", RecordBytes: 8}, nil, records[float64, float64]{
			values: values,
			order:  func(v float64) word { return word{Lo: floatOrder(math.Float64bits(v))} },
			direct: directCalls[float64]{argsort: func(source []float64) []int {
				if mutate {
					source[1] = 0
				}
				return []int{1, 2, 0}
			}},
		})
		if slot.run == nil {
			t.Fatal(route)
		}
		err := verifyPrepared(slot)
		if mutate && (err == nil || err.Error() != "argsort modified the source records") {
			t.Fatalf("correct indices with a modified source returned %v", err)
		}
		if !mutate && err != nil {
			t.Fatalf("unchanged source returned %v", err)
		}
	}
}

func TestVerifierRejectsDamage(t *testing.T) {
	original := []row32{{4, 0}, {4, 1}, {4, 2}, {6, 3}}
	ranks := []int{0, 1, 2, 3}
	keyOf := func(v row32) word { return word{Lo: uint64(v.key)} }
	same := func(a, b row32) bool { return a == b }
	for _, kind := range []string{"sort", "select_nth", "partition-buckets"} {
		for _, pair := range [][2]int{{0, 1}, {0, 2}, {0, 3}} {
			wrong := slices.Clone(original)
			wrong[pair[0]], wrong[pair[1]] = wrong[pair[1]], wrong[pair[0]]
			if err := checkRecords(wrong, original, ranks, operation{Kind: kind, Index: 1}, keyOf, false, same); err == nil {
				t.Errorf("%s accepted wrong membership/order at %v", kind, pair)
			}
		}
	}
	want := []uint64{0xfff8000000000001, 0xfff0000000000000, 1 << 63, 0, 0x7ff0000000000000, 0x7ff8000000000001}
	floats := make([]float64, len(want))
	for i, raw := range want {
		floats[len(want)-1-i] = math.Float64frombits(raw)
	}
	orderFloat := func(v float64) word { return word{Lo: floatOrder(math.Float64bits(v))} }
	call, _ := chooseCall(inputCase{Type: "f64", Operation: operation{Kind: "sort"}},
		request{Implementation: "go-radsort", Threads: 1}, records[float64, float64]{order: orderFloat})
	call(floats)
	for i, v := range floats {
		if math.Float64bits(v) != want[i] {
			t.Errorf("float rank %d: got %x, want %x", i, math.Float64bits(v), want[i])
		}
	}
}

func TestOneWorkerIsParallel(t *testing.T) {
	c := inputCase{Type: "u32", Operation: operation{Kind: "sort"}}
	req := request{Implementation: "go-tessera", Threads: 1, RecordBytes: 4}
	_, serial := prepare(c, req, nil)
	req.Parallel = true
	_, parallel := prepare(c, req, nil)
	if serial != "Sort" || parallel != "ParSort" {
		t.Fatalf("serial = %q, t1 = %q", serial, parallel)
	}
}

// The bucket contract reduces the full encoded key: 2^64 mod 17 is 1, which a
// low-word-only classifier would put in bucket 0.
func TestCategoryUsesTheFullKey(t *testing.T) {
	for _, tc := range []struct {
		key   word
		count int
		want  int
	}{
		{word{Hi: 1}, 17, 1},
		{word{}, 17, 0},
		{word{Hi: 1, Lo: 16}, 17, 0},
		{word{Hi: math.MaxUint64, Lo: math.MaxUint64}, 1000, 455},
	} {
		if got := category(tc.key, tc.count); got != tc.want {
			t.Errorf("category(%v, %d) = %d, want %d", tc.key, tc.count, got, tc.want)
		}
	}
}

// Independent arithmetic oracle: 2^64 mod 17 = 1. Checking literal order
// and offsets catches a classifier shared incorrectly by adapter and checker.
func TestWideBucketRoutes(t *testing.T) {
	for _, implementation := range []string{"go-tessera", "go-slices-stable", "go-sort-stable", "go-radsort"} {
		t.Run(implementation, func(t *testing.T) {
			values := []word{{Hi: 1}, {}, {Hi: 1}}
			call, route := chooseCall(inputCase{Type: "u128", Operation: operation{Kind: "partition-buckets", Buckets: 17}},
				request{Implementation: implementation, Threads: 1}, records[word, word]{order: func(v word) word { return v }})
			if call == nil {
				t.Fatal(route)
			}
			offsets := call(values)
			want := []int{0, 1, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3}
			if !slices.Equal(values, []word{{}, {Hi: 1}, {Hi: 1}}) || !slices.Equal(offsets, want) {
				t.Fatalf("got records %v and offsets %v", values, offsets)
			}
		})
	}
}

func TestParallelComputeRanksMatchesSequential(t *testing.T) {
	old := runtime.GOMAXPROCS(4)
	defer runtime.GOMAXPROCS(old)
	const n = 70000 // Crosses both 4-way parallel sort and multi-level merge paths.
	u64s := make([]uint64, n)
	var x uint64 = 0x123456789abcdef1
	for i := range u64s {
		x ^= x << 13
		x ^= x >> 7
		x ^= x << 17
		// Force frequent ties to exercise stable index tie-breaking across chunk boundaries.
		u64s[i] = x % 257
	}
	want64 := indices(n)
	slices.SortFunc(want64, func(a, b int) int {
		if sign := cmp.Compare(u64s[a], u64s[b]); sign != 0 {
			return sign
		}
		return cmp.Compare(a, b)
	})
	got64 := computeRanks(u64s, func(v uint64) word { return word{Lo: v} }, operation{Kind: "sort"}, false)
	if !slices.Equal(got64, want64) {
		t.Fatal("parallel 64-bit computeRanks differed from sequential reference")
	}

	u128s := make([]word, n)
	for i := range u128s {
		x ^= x << 13
		x ^= x >> 7
		x ^= x << 17
		u128s[i] = word{Hi: x % 17, Lo: (x >> 8) % 31}
	}
	want128 := indices(n)
	slices.SortFunc(want128, func(a, b int) int {
		if sign := wordOrder(u128s[a], u128s[b]); sign != 0 {
			return sign
		}
		return cmp.Compare(a, b)
	})
	got128 := computeRanks(u128s, func(v word) word { return v }, operation{Kind: "sort"}, true)
	if !slices.Equal(got128, want128) {
		t.Fatal("parallel 128-bit computeRanks differed from sequential reference")
	}

	const buckets = 17
	wantBucket := indices(n)
	slices.SortFunc(wantBucket, func(a, b int) int {
		if sign := cmp.Compare(category(u128s[a], buckets), category(u128s[b], buckets)); sign != 0 {
			return sign
		}
		return cmp.Compare(a, b)
	})
	gotBucket := computeRanks(u128s, func(v word) word { return v }, operation{Kind: "partition-buckets", Buckets: buckets}, true)
	if !slices.Equal(gotBucket, wantBucket) {
		t.Fatal("parallel bucket computeRanks differed from sequential reference")
	}
}

func TestCanonicalInputFileValidation(t *testing.T) {
	old := runtime.GOMAXPROCS(1)
	defer runtime.GOMAXPROCS(old)
	dir := t.TempDir()
	valid := filepath.Join(dir, "valid.bin")
	data := binary.LittleEndian.AppendUint64(nil, 42)
	data = binary.LittleEndian.AppendUint64(data, 7)
	if err := os.WriteFile(valid, data, 0o600); err != nil {
		t.Fatal(err)
	}
	trailing := filepath.Join(dir, "trailing.bin")
	if err := os.WriteFile(trailing, append(slices.Clone(data), 0xff), 0o600); err != nil {
		t.Fatal(err)
	}
	truncated := filepath.Join(dir, "truncated.bin")
	if err := os.WriteFile(truncated, data[:15], 0o600); err != nil {
		t.Fatal(err)
	}
	makeReq := func(path string) string {
		req := request{
			Action:         "prepare",
			Case:           inputCase{Type: "u64", Len: 2, Operation: operation{Kind: "sort"}},
			ID:             "go/sort/u64/random/2/s1/serial",
			Implementation: "go-tessera",
			RecordBytes:    8,
			Threads:        1,
			InputFile:      path,
		}
		var buf bytes.Buffer
		json.NewEncoder(&buf).Encode(req)
		buf.WriteString("{\"action\":\"batch\",\"batch\":1}\n")
		return buf.String()
	}
	var replies bytes.Buffer
	if err := serve(strings.NewReader(makeReq(valid)), &replies); err != nil {
		t.Fatalf("valid input_file failed: %v", err)
	}
	hash := fnv.New64a()
	hash.Write(data)
	if !strings.Contains(replies.String(), fmt.Sprintf("%016x", hash.Sum64())) {
		t.Fatalf("missing expected digest in %s", replies.String())
	}
	if err := serve(strings.NewReader(makeReq(trailing)), &bytes.Buffer{}); err == nil || !strings.Contains(err.Error(), "trailing bytes") {
		t.Fatalf("expected trailing-bytes error, got %v", err)
	}
	if err := serve(strings.NewReader(makeReq(truncated)), &bytes.Buffer{}); err == nil || !strings.Contains(err.Error(), "canonical records") {
		t.Fatalf("expected truncated error, got %v", err)
	}
}

func TestCanonicalRanksFileValidation(t *testing.T) {
	old := runtime.GOMAXPROCS(1)
	defer runtime.GOMAXPROCS(old)
	dir := t.TempDir()
	inputPath := filepath.Join(dir, "input.bin")
	data := binary.LittleEndian.AppendUint64(nil, 42)
	data = binary.LittleEndian.AppendUint64(data, 7)
	if err := os.WriteFile(inputPath, data, 0o600); err != nil {
		t.Fatal(err)
	}
	validRanks := filepath.Join(dir, "ranks.bin")
	ranksData := binary.LittleEndian.AppendUint32(nil, 1)
	ranksData = binary.LittleEndian.AppendUint32(ranksData, 0)
	if err := os.WriteFile(validRanks, ranksData, 0o600); err != nil {
		t.Fatal(err)
	}
	trailingRanks := filepath.Join(dir, "trailing-ranks.bin")
	if err := os.WriteFile(trailingRanks, append(slices.Clone(ranksData), 0x01), 0o600); err != nil {
		t.Fatal(err)
	}
	oobRanks := filepath.Join(dir, "oob-ranks.bin")
	oobData := binary.LittleEndian.AppendUint32(nil, 1)
	oobData = binary.LittleEndian.AppendUint32(oobData, 2)
	if err := os.WriteFile(oobRanks, oobData, 0o600); err != nil {
		t.Fatal(err)
	}
	makeReq := func(inPath, rPath string) string {
		req := request{
			Action:         "prepare",
			Case:           inputCase{Type: "u64", Len: 2, Operation: operation{Kind: "sort"}},
			ID:             "go/sort/u64/random/2/s1/serial",
			Implementation: "go-tessera",
			RecordBytes:    8,
			Threads:        1,
			InputFile:      inPath,
			RanksFile:      rPath,
		}
		var buf bytes.Buffer
		json.NewEncoder(&buf).Encode(req)
		buf.WriteString("{\"action\":\"batch\",\"batch\":1}\n")
		return buf.String()
	}
	var replies bytes.Buffer
	if err := serve(strings.NewReader(makeReq(inputPath, validRanks)), &replies); err != nil {
		t.Fatalf("valid ranks_file failed: %v", err)
	}
	rHash := fnv.New64a()
	rHash.Write(ranksData)
	if !strings.Contains(replies.String(), fmt.Sprintf(`"ranks_digest":"%016x"`, rHash.Sum64())) {
		t.Fatalf("missing expected ranks_digest in %s", replies.String())
	}
	if err := serve(strings.NewReader(makeReq("", validRanks)), &bytes.Buffer{}); err == nil || !strings.Contains(err.Error(), "requires canonical input file") {
		t.Fatalf("expected missing input_file error, got %v", err)
	}
	if err := serve(strings.NewReader(makeReq(inputPath, trailingRanks)), &bytes.Buffer{}); err == nil || !strings.Contains(err.Error(), "trailing bytes") {
		t.Fatalf("expected trailing-bytes ranks error, got %v", err)
	}
	if err := serve(strings.NewReader(makeReq(inputPath, oobRanks)), &bytes.Buffer{}); err == nil || !strings.Contains(err.Error(), "out of bounds") {
		t.Fatalf("expected out-of-bounds ranks error, got %v", err)
	}
}
