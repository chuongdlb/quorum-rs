#!/bin/bash
# One-command footprint decision run (CRITERIA §3, owner criterion: candidate CPU and peak RSS at
# most 0.50 of Go). Builds nothing.
#
#   run_candidate.sh GO_BINDIR RUST_BINDIR [OUTDIR]
#
# GO_BINDIR and RUST_BINDIR hold `geth` and `evm` under their Go names. Every workload runs Go
# and Rust interleaved (run.py), RUNS each (default 5). run.py records per process user+sys CPU,
# peak RSS, wall time, exit code, the load average and the top CPU users before and after each
# run. compare.py then applies the decision rule: PASS iff max(rust) <= 0.50 * min(go) for CPU
# and peak RSS, functional digests equal, oracle spread within the noise gate, and runs started
# at 1-min load > 2.0 (or with another process above 50 % CPU) discarded, so a loaded machine
# gives INVALID, never PASS.
#
# Before starting, the script refuses to run when the 1-min load average is above LOAD_MAX
# (default 2.0) unless FORCE=1 (a forced run still gets no verdict from discarded runs).
#
# Workloads: WORKLOADS (default: what the Rust node can do at the time of writing,
# "W2a W2b W1 W4 W3-clique W3-ibft W3-qbft"). Add W5 and W6-qbft once sync and mining pass
# CRITERIA §5 (interop). Raft is not ported.
#
# Output: OUTDIR/<workload>.json (all runs), OUTDIR/verdicts.json (compare.py output) and
# OUTDIR/verdicts.md (one table: workload, metric, Go min/median, Rust max/median, ratio, verdict).
# The table also has an `instructions` row per workload: retired instructions from
# `/usr/bin/time -l`, summed over the run's processes. It is information only ("info (no
# verdict)"); the verdict stays on CPU seconds and peak RSS (CRITERIA §3.3 item 6).
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
GO=${1:?GO_BINDIR}
RUST=${2:?RUST_BINDIR}
OUT=${3:-/Users/henry/source/quorum-rs-toolchain/scratch/auditor/bench-candidate-$(date +%Y%m%d-%H%M%S)}
RUNS=${RUNS:-5}
LOAD_MAX=${LOAD_MAX:-2.0}
WORKLOADS=${WORKLOADS:-"W2a W2b W1 W4 W3-clique W3-ibft W3-qbft"}

for d in "$GO" "$RUST"; do
  for b in geth evm; do
    [ -x "$d/$b" ] || { echo "missing $d/$b" >&2; exit 2; }
  done
done
load1=$(sysctl -n vm.loadavg | awk '{print $2}')
if awk -v l="$load1" -v m="$LOAD_MAX" 'BEGIN{exit !(l>m)}' && [ "${FORCE:-0}" != 1 ]; then
  echo "REFUSED: 1-min load average $load1 > $LOAD_MAX; pause the other agents first (or FORCE=1 for an indicative run)" >&2
  exit 3
fi
mkdir -p "$OUT"
{
  echo "go=$GO $(shasum -a 256 "$GO/geth" | cut -c1-16) $(shasum -a 256 "$GO/evm" | cut -c1-16)"
  echo "rust=$RUST $(shasum -a 256 "$RUST/geth" | cut -c1-16) $(shasum -a 256 "$RUST/evm" | cut -c1-16)"
  echo "start $(date '+%F %T') load $(sysctl -n vm.loadavg)"
} | tee "$OUT/session.txt"
files=()
for w in $WORKLOADS; do
  echo "== $w $(date +%T) load $(sysctl -n vm.loadavg)"
  python3 "$HERE/run.py" --workload "$w" --bin go="$GO" --bin rust="$RUST" --oracle "$GO" --runs "$RUNS" --out "$OUT/$w.json"
  files+=("$OUT/$w.json")
done
echo "end $(date '+%F %T') load $(sysctl -n vm.loadavg)" | tee -a "$OUT/session.txt"
python3 "$HERE/compare.py" --oracle-label go --candidate-label rust "${files[@]}" > "$OUT/verdicts.json"
rc=$?
python3 "$HERE/verdict_table.py" "$OUT/verdicts.json" "${files[@]}" | tee "$OUT/verdicts.md"
exit $rc
