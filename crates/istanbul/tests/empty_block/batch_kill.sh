#!/bin/zsh
# kill the proposer of the next block 3 s into the empty-block delay (P=2, E=6, request timeout 4)
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
for spec in go:g:ka go:g:kb mix1:r:kc mix1:g:kd mix1:r:ke mix1:g:kf rust:r:kg rust:r:kh; do
  net=${spec%%:*}; rest=${spec#*:}; victim=${rest%%:*}; tag=kill-${net}-${victim}-${rest##*:}
  [ -f $EBW/results/$tag.json ] && continue
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  for attempt in 1 2 3; do
    python3 eb.py run --tag $tag --net $net --scenario kill --victim $victim --at 3.0 --timeout 4 > $EBW/$tag.out 2>&1 && break
    echo "$(date +%T) attempt $attempt of $tag did not give a clean run"
  done
  sleep 5
done
echo done
