// Exports of the (unexported) freezer table implementation. freezer_table.go itself is
// copied verbatim from the Go repository by the Rust test harness (package renamed) and is
// not checked in.
package freezertable

import "github.com/ethereum/go-ethereum/metrics"

func NewCustom(path, name string, maxFile uint32, noCompression bool) (*freezerTable, error) {
	return newCustomTable(path, name, metrics.NilMeter{}, metrics.NilMeter{}, metrics.NilGauge{}, maxFile, noCompression)
}

func (t *freezerTable) Truncate(n uint64) error { return t.truncate(n) }
func (t *freezerTable) Items() uint64           { return t.items }
func (t *freezerTable) HeadBytes() uint32       { return t.headBytes }
