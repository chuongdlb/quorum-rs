#!/bin/zsh
# Runs the timing scenario on every network of the differential, one multi-node run at a time, with a pause between runs.
# usage: batch_timing.sh [P E]   (default 2 6)
P=${1:-2}; E=${2:-6}
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
for spec in go:g1 go:g2 go:g3 go:g4 mix1:m1a mix1:m1b mix2:m2a mix2:m2b rust:r1 rust:r2; do
  net=${spec%%:*}; tag=timing-${P}-${E}-${spec##*:}
  [ -f $EBW/results/$tag.json ] && continue
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  for attempt in 1 2 3; do
    python3 eb.py run --tag $tag --net $net --period $P --empty $E > $EBW/$tag.out 2>&1 && break
    echo "$(date +%T) attempt $attempt of $tag did not give a clean run (exit $?)"
  done
  sleep 5
done
echo done
