#!/bin/zsh
# production-shaped: network started, every node restarted once (stored snapshots loaded: string order everywhere), then validator 1
# stopped and returned on the same datadir as Go (control) and as Rust, at three moments; mutant F: Rust loads snapshots byte sorted.
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  python3 eb.py run --tag $tag --scenario down --period 2 --empty 6 --timeout 4 --blocks 26 --stall 120 --restart-all --victim-idx 1 --back-after 3 "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 5
}
for kind in g r; do
  for when in own rc other; do
    run ra-go-back$kind-$when --net go --back $kind --back-when $when --back-delay 3
  done
done
run ra-go-backr-own-mutF --net go --back r --back-when own --back-delay 3 --env QUORUM_MUTANT=F
echo done
