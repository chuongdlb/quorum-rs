#!/bin/sh
# round-0 stall differential on Linux: the stopped validator is the proposer of the next block, one transaction every 3 s (< T = 4 s)
# for 40 s, then silence. Go-only, one Rust validator, Rust-only (HEAD image binary) and the mutant E build (Rust does not restart the
# round-change timer on a repeated request, QUORUM_MUTANT=E; RUST_GETH must point at the mutant build for those two).
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag load: $(cut -d' ' -f1-3 /proc/loadavg)"
  python3 eb.py run --tag $tag "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 3
}
S="--scenario down --period 2 --empty 6 --timeout 4 --blocks 10 --tx --tx-every 3 --tx-for 40 --stall 90"
case "$1" in
clean) for net in go mix1 rust; do run lx-stall-$net $S --net $net; done ;;
mut)   run lx-stall-rust-mutE $S --net rust --env QUORUM_MUTANT=E
       run lx-stall-mix1-mutE $S --net mix1 --env QUORUM_MUTANT=E
       run lx-stall-mix1-mutE-inert $S --net mix1 ;;
esac
echo done-stall-$1
