#!/bin/zsh
# validator 3 down, short periods (P=2 E=6 T=4): recovery when the load stops, the validator coming back as Go / Rust in
# the middle of a round change, and a Rust validator among the three that remain
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  python3 eb.py run --tag $tag --scenario down --period 2 --empty 6 --timeout 4 "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 5
}
run down-go-txstop-2-6 --net go --blocks 14 --tx --tx-for 40 --stall 90
run down-go-backr-2-6 --net go --blocks 20 --back r --back-after 4 --stall 120
run down-go-backg-2-6 --net go --blocks 20 --back g --back-after 4 --stall 120
run down-mix1-nox-2-6 --net mix1 --blocks 30 --stall 120
run down-mix1-txstop-2-6 --net mix1 --blocks 14 --tx --tx-for 40 --stall 90
run down-mix2-backr-2-6 --net mix2 --blocks 20 --back r --back-after 4 --stall 120
echo done
