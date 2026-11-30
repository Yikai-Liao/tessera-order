// SPDX-License-Identifier: BSD-2-Clause

package tessera

import "testing"

func TestOrderedKeyedReaderAllocations(t *testing.T) {
	type row struct{ key uint64 }
	records := make([]row, 65536)
	for i := range records {
		records[i].key = uint64(i)
	}
	allocs := testing.AllocsPerRun(10, func() {
		calls := 0
		SortByKey(records, func(value *row) uint64 {
			calls++
			return value.key
		})
		if calls == 0 {
			t.Fatal("key was not called")
		}
	})
	if allocs != 0 {
		t.Fatalf("ordered keyed sort allocated %v times", allocs)
	}
}
