#!/bin/sh
# 10/60, the stopped validator returns 2 s after the block before its turn (restart-after-head 2 s): the node's 10 s sync tick imports that parent
# 12 s after its timestamp, Prepare then sets header.Time = now = parent+12 (engine.go:333-336), and the empty-block delay adds 50 s: parent+62.
# Go return (control) and Rust return, to see whether both give the late value. `batch_late.sh g|r|rep`
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag load: $(cut -d' ' -f1-3 /proc/loadavg)"
  python3 eb.py run --tag $tag "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 3
}
C="--scenario down --period 10 --empty 60 --timeout 0 --stall 400 --blocks 8 --back-when own --back-delay 2 --back-after 2 --restart-all --victim-idx 1"
for rep in 1 2; do
  for k in g r; do run lx-late-back$k-$rep $C --net go --back $k --flag "--istanbul.blockperiod 5"; done
done
echo done-late
