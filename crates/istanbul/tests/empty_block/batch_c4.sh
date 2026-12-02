#!/bin/sh
# Return at the round-change moment (production 10/60, restart-all), six samples per implementation of the returning node,
# split over three containers: `batch_c4.sh A|B|C` (A: g1 r1 g2 r2, B: g3 r3 g4 r4, C: g5 r5 g6 r6).
# load1 is printed per run (and stored in the result): discard runs above ~12.
cd "$(dirname "$0")"
EBW=${EB_WORK:-/work}
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag load: $(cut -d' ' -f1-3 /proc/loadavg)"
  python3 eb.py run --tag $tag "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 3
}
P="--scenario down --period 10 --empty 60 --timeout 0 --stall 400 --restart-all --victim-idx 1"
F="--istanbul.blockperiod 5"
rc() { run lx-c4-back$1-rc-$2 $P --net go --blocks 8 --back $1 --back-when rc --back-after 2 --flag "$F"; }
case "$1" in
A) rc g 1; rc r 1; rc g 2; rc r 2 ;;
B) rc g 3; rc r 3; rc g 4; rc r 4 ;;
C) rc g 5; rc r 5; rc g 6; rc r 6 ;;
esac
echo done-c4-$1
