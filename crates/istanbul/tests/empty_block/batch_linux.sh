#!/bin/sh
# Linux-container runs (see linux/README in the commit message): `batch_linux.sh a|b-<net>|c|d` inside the container with
# EB_WORK, GO_GETH, RUST_GETH set. Results go to $EB_WORK/results.
cd "$(dirname "$0")"
EBW=${EB_WORK:-/work}
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag load: $(cut -d' ' -f1-3 /proc/loadavg)"
  python3 eb.py run --tag $tag "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 3
}
SHORT="--period 2 --empty 6 --timeout 4"
PROD="--period 10 --empty 60 --timeout 0"
case "$1" in
a)  # validator 1 stopped after all nodes restarted once, returns as Go (control) / Rust at three moments, two repetitions
  for rep in 1 2; do for kind in g r; do for when in own rc other; do
    run lx-a-back$kind-$when-$rep --scenario down $SHORT --net go --blocks 30 --stall 120 --restart-all --victim-idx 1 --back-after 3 --back $kind --back-when $when --back-delay 3
  done; done; done ;;
b-go)   run lx-b-go   --scenario idle $PROD --net go   --blocks 70 --flag "--istanbul.blockperiod 5" ;;
b-mix1) run lx-b-mix1 --scenario idle $PROD --net mix1 --blocks 70 --flag "--istanbul.blockperiod 5" ;;
b-rust) run lx-b-rust --scenario idle $PROD --net rust --blocks 70 --flag "--istanbul.blockperiod 5" ;;
d)  # round-0 stall: tx every 3 s for 40 s with the proposer's validator down, then silence
  for net in go mix1 rust; do
    run lx-stall-$net --scenario down $SHORT --net $net --blocks 10 --tx --tx-every 3 --tx-for 40 --stall 90
  done ;;
esac
echo done-$1
