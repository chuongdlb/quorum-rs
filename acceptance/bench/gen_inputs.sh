#!/bin/bash
# Regenerate the workload inputs with the Go reference (deterministic; verified against MANIFEST.sha256).
# The generator is compiled into the Go checkout through `go run -overlay`, which leaves the checkout untouched.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
SCRATCH=${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}
OUT=${1:-$SCRATCH/inputs/gen1}
GO_SRC=/Users/henry/source/quorum
export PATH=/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin:$PATH
export GOPATH=/Users/henry/source/quorum-rs-toolchain/gopath GOCACHE=${GOCACHE:-$SCRATCH/gocache} GOFLAGS=-mod=mod
OV=$(mktemp -d)/ov.json
echo "{\"Replace\":{\"$GO_SRC/cmd/zzauditorgen/main.go\":\"$HERE/gen/main.go\"}}" > "$OV"
(cd "$GO_SRC" && go run -overlay "$OV" ./cmd/zzauditorgen -out "$OUT" -w4blocks 3000 -w5txs 600)
# the 100,000-block clique chain of compat datadir D1 (clique checkpoints every 30,000 blocks)
(cd "$GO_SRC" && go run -overlay "$OV" ./cmd/zzauditorgen -out "$OUT" -chainonly -w4blocks 100000 -chainname chain-freezer.gen.rlp)
python3 "$HERE/gen_programs.py" "$HERE/inputs"
python3 "$HERE/gen_w1_mutated.py" "$OUT/w1-mutated" >/dev/null
# verify
cd "$HERE"
fail=0
while read -r h rel; do
  case "$h" in \#*|"") continue;; esac
  if [[ $rel == inputs/* ]]; then p="$HERE/$rel"; else p="$OUT/$rel"; fi
  if [[ $rel == */ ]]; then got=$(python3 "$HERE/gen_w1_mutated.py" --hash-only "$p"); else got=$(sha256sum "$p" | cut -d' ' -f1 2>/dev/null || shasum -a 256 "$p" | cut -d' ' -f1); fi
  if [[ $got != "$h" ]]; then echo "MISMATCH $rel"; fail=1; fi
done < "$HERE/inputs/MANIFEST.sha256"
[[ $fail == 0 ]] && echo "inputs OK: $OUT"
exit $fail
