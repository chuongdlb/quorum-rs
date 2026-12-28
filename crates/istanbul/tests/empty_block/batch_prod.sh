#!/bin/zsh
# production shape: blockperiodseconds 10, emptyblockperiodseconds 60, Go's default request timeout (10 s, genesis does not set it),
# --istanbul.blockperiod 5 on every start line, 4 validators + follower; validator 3 stopped, no transactions.
cd "$(dirname "$0")"
EBW=${EB_WORK:-${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}/eb}
mkdir -p "$EBW/results"
run() { tag=$1; shift
  [ -f $EBW/results/$tag.json ] && return
  echo "$(date +%T) $tag uptime: $(uptime | sed 's/.*load/load/')"
  python3 eb.py run --tag $tag --scenario down --period 10 --empty 60 --timeout 0 --flag "--istanbul.blockperiod 5" --stall 400 "$@" > $EBW/$tag.out 2>&1 || echo "FAILED $tag"
  sleep 5
}
run down-go-nox-10-60 --net go --blocks 8
run down-go-backg-own-10-60 --net go --blocks 7 --back g --back-when own --back-delay 20 --back-after 2
run down-go-backr-own-10-60 --net go --blocks 7 --back r --back-when own --back-delay 20 --back-after 2
run down-go-backr-rc-10-60 --net go --blocks 8 --back r --back-when rc --back-after 2
run down-go-backr-other-10-60 --net go --blocks 7 --back r --back-when other --back-delay 20 --back-after 2
run down-mix1-nox-10-60 --net mix1 --blocks 8
echo done
