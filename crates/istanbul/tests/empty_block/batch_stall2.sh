#!/bin/sh
# repeated round-0 stall runs (see batch_stall_linux.sh): `batch_stall2.sh go|mix1|rust|mut REPS`
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag load: $(cut -d' ' -f1-3 /proc/loadavg)"
  python3 eb.py run --tag $tag "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 3
}
S="--scenario down --period 2 --empty 6 --timeout 4 --blocks 10 --tx --tx-every 3 --tx-for 40 --stall 90"
i=1
while [ $i -le ${2:-5} ]; do
  case "$1" in
  go)   run lx-st-go-$i   $S --net go ;;
  mix1) run lx-st-mix1-$i $S --net mix1 ;;
  rust) run lx-st-rust-$i $S --net rust ;;
  mutrust) run lx-st-mutE-rust-$i $S --net rust --env QUORUM_MUTANT=E ;;
  mutmix1) run lx-st-mutE-mix1-$i $S --net mix1 --env QUORUM_MUTANT=E ;;
  esac
  i=$((i+1))
done
echo done-st-$1
