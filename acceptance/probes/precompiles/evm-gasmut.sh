#!/bin/bash
# control mutant: the Go evm, but "--gas" runs report one extra byte on stdout
for a in "$@"; do [ "$a" = "--gas" ] && { /Users/henry/source/quorum-rs-toolchain/gobin/evm "$@"; rc=$?; echo -n x; exit $rc; }; done
exec /Users/henry/source/quorum-rs-toolchain/gobin/evm "$@"
