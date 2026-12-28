#!/bin/sh
# production-shape returns (see batch_c2.sh): Go control for the round-change and other-turn moments, and a second series
# `batch_c3.sh ctl|rep`
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag load: $(cut -d' ' -f1-3 /proc/loadavg)"
  python3 eb.py run --tag $tag "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 3
}
P="--scenario down --period 10 --empty 60 --timeout 0 --stall 400 --restart-all --victim-idx 1"
F="--istanbul.blockperiod 5"
case "$1" in
ctl)
run lx-c2-backg-rc    $P --net go --blocks 8 --back g --back-when rc --back-after 2 --flag "$F"
run lx-c2-backg-other $P --net go --blocks 8 --back g --back-when other --back-delay 20 --back-after 2 --flag "$F" ;;
rep)
run lx-c3-backg-rc    $P --net go --blocks 8 --back g --back-when rc --back-after 2 --flag "$F"
run lx-c3-backr-rc    $P --net go --blocks 8 --back r --back-when rc --back-after 2 --flag "$F"
run lx-c3-backg-own   $P --net go --blocks 8 --back g --back-when own --back-delay 20 --back-after 2 --flag "$F"
run lx-c3-backr-own   $P --net go --blocks 8 --back r --back-when own --back-delay 20 --back-after 2 --flag "$F" ;;
esac
echo done-c3-$1
