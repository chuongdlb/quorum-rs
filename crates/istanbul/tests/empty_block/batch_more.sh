#!/bin/zsh
# more runs for the timing differential: Go proposer with Rust validators (mix3, mix4), and extra Rust-only / mixed runs
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
P=2; E=6
for spec in rust:r1 mix3:m3a mix3:m3b mix4:m4a rust:r3 mix1:m1c mix2:m2c; do
  net=${spec%%:*}; tag=timing-${P}-${E}-${spec##*:}
  [ -f $EBW/results/$tag.json ] && continue
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  for attempt in 1 2 3; do
    python3 eb.py run --tag $tag --net $net --period $P --empty $E > $EBW/$tag.out 2>&1 && break
    echo "$(date +%T) attempt $attempt of $tag did not give a clean run"
  done
  sleep 5
done
echo done
