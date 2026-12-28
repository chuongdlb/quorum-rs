#!/bin/zsh
# round-0 stall: the proposer's validator is down, a transaction arrives every 3 s (< T=4 s) for 40 s, then silence.
# Every request restarts the round-change timer in Go (qbft/core/request.go handleRequest): nobody may round-change while the
# requests keep coming, and all must do so T after they stop. Go-only, one Rust validator, Rust-only, and the mutant
# (Rust does not restart the timer on a repeated request: QUORUM_MUTANT=E in the private build).
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  python3 eb.py run --tag $tag --scenario down --period 2 --empty 6 --timeout 4 --blocks 10 --tx --tx-every 3 --tx-for 40 --stall 90 "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 5
}
run stall-go --net go
run stall-mix1 --net mix1
run stall-rust --net rust
run stall-rust-mutE --net rust --env QUORUM_MUTANT=E
run stall-mix1-mutE --net mix1 --env QUORUM_MUTANT=E
echo done
