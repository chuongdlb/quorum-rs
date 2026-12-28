#!/bin/sh
# Rule 10 on every Go datadir archive: Rust opens/reads/re-executes (phases A,B,C inside one
# run), then for each stage Rust writes to a fresh copy and the Go geth reopens it.
# usage: rule10_matrix.sh BIN_DIR [ID...]   results: $OUT/summary.tsv (default scratch/evm/rule10)
BIN=${1:?bin dir containing datadir_check}; shift
IDS=${*:-"D2-qbft-full-snap D3-ibft D4-raft D5-private-pe D6-mps D7-qbft-archive D8-qbft-nosnap D9-qbft-unclean D9b-qbft-unclean-snap D10-keystore-txjournal D1-clique-freezer"}
SCRATCH=${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}
OUT=${OUT:-$SCRATCH/evm/rule10}
WORK=${WORK:-${TMPDIR:-/tmp}/quorum-rs-datadir-check-work}
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$OUT" "$WORK"
for id in $IDS; do
  "$BIN/datadir_check" --id "$id" --work "$WORK" --phases A,B,C --tag -ABC > "$OUT/$id.ABC.log" 2>&1; abc=$?
  res="$id\tABC=$abc"
  for st in C D E; do
    [ "$st" = E ] && [ "$id" != D10-keystore-txjournal ] && continue
    "$BIN/datadir_check" --id "$id" --work "$WORK" --phases A,$st --tag -$st > "$OUT/$id.$st.rust.log" 2>&1; r=$?
    python3 -I "$HERE/go_reopen.py" "$id" $st --work "$WORK" > "$OUT/$id.$st.go.json" 2>&1; g=$?
    res="$res\t$st=rust:$r,go:$g"
  done
  printf "$res\n" | tee -a "$OUT/summary.tsv"
done
