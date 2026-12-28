#!/bin/sh
# production shape 10/60, default timeout, --istanbul.blockperiod 5, all nodes restarted once (string order everywhere), validator 1
# stopped: Go-only baseline, returns as Go (control) / Rust at three moments, one Rust among the remaining three.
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
run lx-c2-go-nox      $P --net go --blocks 8 --flag "$F"
run lx-c2-backg-own   $P --net go --blocks 8 --back g --back-when own --back-delay 20 --back-after 2 --flag "$F"
run lx-c2-backr-own   $P --net go --blocks 8 --back r --back-when own --back-delay 20 --back-after 2 --flag "$F"
run lx-c2-backr-rc    $P --net go --blocks 8 --back r --back-when rc --back-after 2 --flag "$F"
run lx-c2-backr-other $P --net go --blocks 8 --back r --back-when other --back-delay 20 --back-after 2 --flag "$F"
run lx-c2-mix1-nox    $P --net mix1 --blocks 8 --flag "$F"
echo done-c2
