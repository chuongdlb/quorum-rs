#!/bin/bash
cd "$(cd "$(dirname "$0")" && pwd)"
GO=quorumengineering/quorum:24.4; RS=$(cat rs-args.txt); VOL=${VOL:-evmcifs-a}; W=${W:-70}; OUT=${OUT:-kills}
now() { docker run --rm alpine:3.20 date -u +%Y-%m-%dT%H:%M:%SZ; }
docker rm -f evmkeep >/dev/null 2>&1; docker run -d --name evmkeep -v $VOL:/data alpine:3.20 sleep 7200 >/dev/null
cur=rs
step() { # from to
  H0=$(python3 tools.py head 18546); T=$(now)
  docker kill evmc-v1 >/dev/null; docker logs evmc-v1 > logs/$OUT-$1-to-$2-killed.log 2>&1; echo "SIGKILL $1: exit=$(docker inspect evmc-v1 --format '{{.State.ExitCode}}')"; ./net.sh rm 1
  if [ $2 = go ]; then img=$GO; else img=$RS; fi
  ./net.sh start 1 "$img" $VOL >/dev/null
  python3 tools.py wait 18545 18546 150; perl -e "select(undef,undef,undef,$W)"
  python3 phase.py "kill-$1-start-$2" $T $((H0+1)) 0
  docker logs evmc-v1 2>&1 | grep -i "recover\|repair\|corrupt\|journal\|unclean\|Rewound\|missing" | head -4 | cut -c1-200
}
step rs rs; step rs go; step go go; step go rs
echo done
