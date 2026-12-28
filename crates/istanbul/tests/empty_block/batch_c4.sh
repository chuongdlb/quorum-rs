#!/bin/sh
# Return at the round-change moment (production 10/60, restart-all), six samples per implementation of the returning node,
# split over three containers: `batch_c4.sh A|B|C` (A: g1 r1 g2 r2, B: g3 r3 g4 r4, C: g5 r5 g6 r6).
# load1 is printed per run (and stored in the result): discard runs above ~12.
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
# the host's load1 (the container's own /proc/loadavg does not show other processes of the host) is sampled every 15 s
# by a host-side loop into /bins/hostload.log ("epoch load1"); a run starts only when the last minute averages below 10,
# and its max and mean over the run are stored in $EBW/<tag>.load (runs with max above 12 are discarded afterwards)
HL=/bins/hostload.log
quiet() { tail -4 $HL | awk '{s+=$2; if ($2>m) m=$2} END {exit !(NR==4 && s/4<10 && m<12)}'; }
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  n=0; until quiet; do sleep 20; n=$((n+1)); [ $n -gt 540 ] && break; done
  t0=$(date +%s)
  echo "$(date +%T) $tag host load: $(tail -1 $HL | cut -d' ' -f2)  vm load: $(cut -d' ' -f1-3 /proc/loadavg)"
  python3 eb.py run --tag $tag "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  t1=$(date +%s)
  awk -v a=$t0 -v b=$t1 '$1>=a && $1<=b {s+=$2; n++; if ($2>m) m=$2} END {printf "max %.1f mean %.1f samples %d\n", m, s/n, n}' $HL | tee $EBW/$tag.load | sed "s/^/$tag host load during the run: /"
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
