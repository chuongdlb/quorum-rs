#!/bin/bash
# Record the Go reference footprint (5 runs per workload) into OUTDIR, one JSON per workload.
# Raft workloads use the loopback-patched oracle (see BASELINE.md) because raft/handler.go:630
# hard-codes a 0.0.0.0 listener.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
SCRATCH=${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}
OUT=${1:-$SCRATCH/baseline}
RUNS=${RUNS:-5}
GO=/Users/henry/source/quorum-rs-toolchain/gobin
GO_RAFTLO=/Users/henry/source/quorum-rs-toolchain/scratch/auditor/gobin-raftlo
mkdir -p "$OUT"
for w in W2a W2b W1 W4 W3-clique W3-ibft W3-qbft W5 W6-qbft; do
  python3 "$HERE/run.py" --workload $w --bin go=$GO --runs $RUNS --out "$OUT/$w.json"
done
for w in W3-raft W6-raft; do
  python3 "$HERE/run.py" --workload $w --bin go-raftlo=$GO_RAFTLO --runs $RUNS --out "$OUT/$w.json"
done
echo BASELINE-DONE
