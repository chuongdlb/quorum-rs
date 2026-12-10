"""Adapter for the Rust port's `geth` (quorum-rs `bin/geth`). Judge-side file, owned by the auditor.

The Rust binary takes geth's command line and reads the same TOML keys (`[Node.P2P] ListenAddr`
is honoured, so the p2p listener binds 127.0.0.1 as for Go: checked with `lsof` on the first
run, see AUDIT-3). The four functions are therefore those of `go.py`. Nothing is translated or
dropped: a Go flag that the Rust binary does not know (for example `--raft`, `--qlight.server`
at bc30e6f) makes the node exit at start and the row FAIL at its first step, which is the
correct result for a missing feature.

Usage: run.py --row I-CLIQUE --a go=GOBIN --b rust=RUSTBIN:adapters/rust.py
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from go import import_cmd, init_cmd, prepare, start_cmd  # noqa: E402,F401
