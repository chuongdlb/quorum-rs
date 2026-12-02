// Broken-peer mutant for the interop harness controls (CRITERIA §5.3): an otherwise unmodified
// Go oracle whose EVM charges 4 gas instead of 3 for ADD in the Istanbul instruction set (the
// fork every interop chain runs). Gas used, receipts and receipt roots of any block with a
// COUNTER/HEAVY call then differ from the real Go node, as an EVM bug in a candidate would.
// Added to core/vm with `go build -overlay` (see build.sh); the Go checkout is not modified.
package vm

func init() { istanbulInstructionSet[ADD].constantGas = 4 }
