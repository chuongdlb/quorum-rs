#!/bin/bash
# stall2.sh IMPL MODE SECONDS   MODE s: share paused, then SIGTERM (docker stop) while paused; MODE b: v1 stopped, share paused, v1 started, unpaused after SECONDS
cd "$(cd "$(dirname "$0")" && pwd)"
IMPL=$1; MODE=$2; X=$3; VOL=${VOL:-evmcifs-a}; GO=quorumengineering/quorum:24.4; RS=$(cat rs-args.txt)
now() { docker run --rm alpine:3.20 date -u +%Y-%m-%dT%H:%M:%SZ; }
start() { if [ $IMPL = go ]; then ./net.sh start 1 $GO $VOL >/dev/null; else ./net.sh start 1 "$RS" $VOL >/dev/null; fi; }
[ "$(docker inspect evmc-v1 --format '{{.State.Running}}' 2>/dev/null)" = true ] || start
cur=$(docker inspect evmc-v1 --format '{{.Config.Image}}')
if { [ $IMPL = go ] && [ "$cur" != $GO ]; } || { [ $IMPL = rs ] && [ "$cur" != quorum-rs-evmcifs:80959f3 ]; }; then ./net.sh stop 1 >/dev/null; ./net.sh rm 1; start; fi
python3 tools.py wait 18545 18546 150; perl -e 'select(undef,undef,undef,20)'
T=$(now); H0=$(python3 tools.py head 18546)
if [ $MODE = s ]; then
  docker pause evmcifs-smb >/dev/null; t0=$(date +%s)
  docker stop -t 150 evmc-v1 >/dev/null 2>&1 & sp=$!
  perl -e "select(undef,undef,undef,$X)"; docker unpause evmcifs-smb >/dev/null
  wait $sp; echo "docker stop returned $(( $(date +%s) - t0 )) s after the pause began (share paused ${X}s); exit=$(docker inspect evmc-v1 --format '{{.State.ExitCode}}')"
  docker logs --since $T evmc-v1 2>&1 | tail -4 | cut -c1-200
  ./net.sh rm 1; start
else
  ./net.sh stop 1 >/dev/null; ./net.sh rm 1
  # the container starts (mount ok), geth begins 6 s later (node-delay.sh): the share is paused in between, so init/open run into the stall
  NODESH=$PWD/node-delay.sh start; perl -e 'select(undef,undef,undef,1.5)'; docker pause evmcifs-smb >/dev/null; t0=$(date +%s)
  perl -e "select(undef,undef,undef,$X)"; docker unpause evmcifs-smb >/dev/null
  echo "geth started while the share was paused; share back after ${X}s"
fi
python3 tools.py wait 18545 18546 200; echo "(v1 synced ready $(( $(date +%s) - t0 )) s after the pause began)"
perl -e 'select(undef,undef,undef,60)'
docker logs --since $T evmc-v1 2>&1 | grep -iE "WARN|ERROR|CRIT|Fatal|panic|corrupt|input/output|Unclean|Rewind|Recover|journal" | grep -v "permission-config" | cut -c1-240 | head -8
python3 phase.py "stall2-$IMPL-$MODE-${X}s" $T $((H0+1)) 0
