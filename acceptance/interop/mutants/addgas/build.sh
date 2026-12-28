#!/bin/sh
# Builds the broken-peer mutant geth into $OUT (default scratch/auditor/gobin-extra/geth-mutant-addgas).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
Q=${QUORUM_GO:-/Users/henry/source/quorum}
S=${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}
OUT=${OUT:-$S/gobin-extra/geth-mutant-addgas}
mkdir -p "$S" "$(dirname "$OUT")"
printf '{"Replace":{"%s/core/vm/zz_mutant.go":"%s/zz_mutant.go"}}' "$Q" "$HERE" > "$S/ov-mutant-addgas.json"
cd "$Q" && go build -overlay "$S/ov-mutant-addgas.json" -o "$OUT" ./cmd/geth
echo "$OUT"
