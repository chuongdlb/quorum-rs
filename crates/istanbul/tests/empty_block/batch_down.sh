#!/bin/zsh
# validator 3 down for 40 blocks (10 of its turns), short periods, request timeout 4:  without and with transactions
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
for spec in "go:nox:" "go:tx:--tx"; do
  net=${spec%%:*}; rest=${spec#*:}; kind=${rest%%:*}; flag=${rest#*:}
  tag=down-${net}-${kind}-2-6
  [ -f $EBW/results/$tag.json ] && continue
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  python3 eb.py run --tag $tag --net $net --scenario down --period 2 --empty 6 --timeout 4 --blocks 40 --stall 240 $flag > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 5
done
echo done
