// SPDX-License-Identifier: BSD-2-Clause

package main

import (
	"bufio"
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
}

type capability struct {
	ID      string `json:"id"`
	Route   string `json:"route,omitempty"`
	Decline string `json:"decline,omitempty"`
}

func main() {
	if err := runWorker(); err != nil {
		json.NewEncoder(os.Stdout).Encode(map[string]string{"error": err.Error()})
		os.Exit(1)
	}
}

func runWorker() error {
	return serve(os.Stdin, os.Stdout)
}

// One process lists capabilities or prepares one slot. Stdout is protocol data.
func serve(input io.Reader, output io.Writer) error {
	reader := bufio.NewReader(input)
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
			var route string
			slot, route = prepare(req.Case, req, &source)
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

func verifyPrepared(slot prepared) error {
	slot.restore(1)
	slot.run()
	return slot.check()
}
