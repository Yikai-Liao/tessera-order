// SPDX-License-Identifier: BSD-2-Clause

package main

import (
	"bufio"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"runtime"
	"runtime/debug"
	"time"
)

type operation struct {
	Kind    string `json:"kind"`
	Index   int    `json:"index"`
	Buckets int    `json:"bucket_count"`
}

type inputCase struct {
	Type      string    `json:"ty"`
	Len       int       `json:"len"`
	Operation operation `json:"operation"`
}

type request struct {
	Action         string    `json:"action"`
	Case           inputCase `json:"case"`
	ID             string    `json:"id"`
	Implementation string    `json:"implementation"`
	RecordBytes    int       `json:"record_bytes"`
	Threads        int       `json:"threads"`
	Parallel       bool      `json:"parallel"`
	Batch          int       `json:"batch"`
	InputFile      string    `json:"input_file,omitempty"`
	RanksFile      string    `json:"ranks_file,omitempty"`
}

type capability struct {
	ID      string `json:"id"`
	Route   string `json:"route,omitempty"`
	Decline string `json:"decline,omitempty"`
}

func main() {
	if err := serve(os.Stdin, os.Stdout); err != nil {
		json.NewEncoder(os.Stdout).Encode(map[string]string{"error": err.Error()})
		os.Exit(1)
	}
}

// One process lists capabilities or prepares one slot. Stdout is protocol data.
func serve(input io.Reader, output io.Writer) error {
	reader := bufio.NewReaderSize(input, 1<<20)
	write := json.NewEncoder(output).Encode
	var slot prepared
	for {
		line, err := reader.ReadBytes('\n')
		if err != nil {
			if err == io.EOF && len(line) == 0 {
				return nil
			}
			return err
		}
		var req request
		if err := json.Unmarshal(line, &req); err != nil {
			return err
		}
		switch req.Action {
		case "info":
			info, ok := debug.ReadBuildInfo()
			if !ok {
				return fmt.Errorf("missing Go build information")
			}
			if err := write(info); err != nil {
				return err
			}
		case "list":
			probe, route := prepare(req.Case, req, nil)
			entry := capability{ID: req.ID, Route: route}
			if probe.bytes == 0 {
				entry.Route, entry.Decline = "", route
			}
			if err := write(entry); err != nil {
				return err
			}
		case "prepare", "verify":
			if slot.run != nil || req.Threads != runtime.GOMAXPROCS(0) {
				return fmt.Errorf("unexpected prepare or GOMAXPROCS differs from the requested workers")
			}
			if req.Case.Len < 0 {
				return fmt.Errorf("negative record count")
			}
			source := recordInput{reader: reader}
			var fileReader *bufio.Reader
			var inputFile *os.File
			if req.InputFile != "" {
				var openErr error
				inputFile, openErr = os.Open(req.InputFile)
				if openErr != nil {
					return fmt.Errorf("open canonical input file: %w", openErr)
				}
				fileReader = bufio.NewReaderSize(inputFile, 1<<20)
				source.reader = fileReader
			}
			if req.RanksFile != "" && req.InputFile == "" {
				return fmt.Errorf("canonical ranks file requires canonical input file")
			}
			var ranksDigest string
			if req.RanksFile != "" {
				var ranksErr error
				source.ranks, ranksDigest, ranksErr = readRanksFile(req.RanksFile, req.Case.Len)
				if ranksErr != nil {
					if inputFile != nil {
						_ = inputFile.Close()
					}
					return ranksErr
				}
			}
			var route string
			slot, route = prepare(req.Case, req, &source)
			if inputFile != nil {
				var trailingErr error
				if source.err == nil && slot.run != nil {
					if _, err := fileReader.ReadByte(); err == nil {
						trailingErr = fmt.Errorf("canonical input file has unexpected trailing bytes")
					} else if err != io.EOF {
						trailingErr = fmt.Errorf("check canonical input file EOF: %w", err)
					}
				}
				closeErr := inputFile.Close()
				if source.err == nil && trailingErr != nil {
					return trailingErr
				}
				if source.err == nil && closeErr != nil {
					return closeErr
				}
			}
			if source.err != nil {
				return fmt.Errorf("read canonical records: %w", source.err)
			}
			if slot.run == nil || slot.bytes < 1 {
				return fmt.Errorf("%s: %s", req.ID, route)
			}
			result := map[string]any{"id": req.ID, "buffer_bytes": slot.bytes, "route": route}
			if req.Action == "verify" {
				if err := verifyPrepared(slot); err != nil {
					return err
				}
			}
			result["digest"] = slot.digest()
			if ranksDigest != "" {
				result["ranks_digest"] = ranksDigest
			}
			if err := write(result); err != nil {
				return err
			}
		case "restore", "run", "check":
			if slot.run == nil {
				return fmt.Errorf("%s requires a prepared case", req.Action)
			}
			switch req.Action {
			case "restore":
				if req.Batch < 1 {
					return fmt.Errorf("restore requires a positive count")
				}
				slot.restore(req.Batch)
			case "run":
				slot.run()
			case "check":
				if err := slot.check(); err != nil {
					return err
				}
			}
			if err := write(struct{}{}); err != nil {
				return err
			}

		case "batch":
			if slot.run == nil || req.Batch < 1 {
				return fmt.Errorf("batch requires a prepared case and positive count")
			}
			elapsed, err := measureBatch(slot, req.Batch)
			if err != nil {
				return err
			}
			if err := write(map[string]uint64{"elapsed_ns": elapsed, "sorts": uint64(req.Batch)}); err != nil {
				return err
			}
		default:
			return fmt.Errorf("unknown worker request %q", req.Action)
		}
	}
}

func measureBatch(slot prepared, count int) (uint64, error) {
	slot.restore(count)
	start := time.Now()
	slot.run()
	elapsed := time.Since(start)
	return uint64(max(1, elapsed.Nanoseconds())), slot.check()
}

func readRanksFile(path string, count int) ([]int, string, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, "", fmt.Errorf("open canonical ranks file: %w", err)
	}
	reader := bufio.NewReaderSize(file, 1<<20)
	ranks := make([]int, count)
	h := fnvOffset64
	const chunkLen = 1 << 18 // 1 MiB of little-endian uint32 indices
	buf := make([]byte, min(max(1, count), chunkLen)*4)
	for i := 0; i < count; {
		n := min(chunkLen, count-i)
		raw := buf[:n*4]
		if _, err := io.ReadFull(reader, raw); err != nil {
			_ = file.Close()
			return nil, "", fmt.Errorf("read canonical ranks file: %w", err)
		}
		h = fnv64aWrite(h, raw)
		for j, off := 0, 0; j < n; j, off = j+1, off+4 {
			idx := int(binary.LittleEndian.Uint32(raw[off:]))
			if idx < 0 || idx >= count {
				_ = file.Close()
				return nil, "", fmt.Errorf("canonical ranks index %d out of bounds for length %d", idx, count)
			}
			ranks[i+j] = idx
		}
		i += n
	}
	if _, err := reader.ReadByte(); err == nil {
		_ = file.Close()
		return nil, "", fmt.Errorf("canonical ranks file has unexpected trailing bytes")
	} else if err != io.EOF {
		_ = file.Close()
		return nil, "", fmt.Errorf("check canonical ranks file EOF: %w", err)
	}
	if err := file.Close(); err != nil {
		return nil, "", err
	}
	return ranks, fmt.Sprintf("%016x", h), nil
}

func verifyPrepared(slot prepared) error {
	slot.restore(1)
	slot.run()
	return slot.check()
}
