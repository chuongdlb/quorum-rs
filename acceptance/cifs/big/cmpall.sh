#!/bin/bash
# cmpall.sh SRCVOL TAG : query battery on SRCVOL with the bloom-index Rust build (BIN), then with Go
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B)
SKIP=${SKIP:-whole_all} NOWAIT=1 BIN=$D/bin-bloom/geth $B/logsrun.sh $2-rs rs local $1 > $B/$2-rs.txt 2>&1
SKIP=${SKIP:-whole_all} NOWAIT=1 $B/logsrun.sh $2-go go local $1 > $B/$2-go.txt 2>&1
docker volume rm -f evmbig-$2-rs evmbig-$2-go >/dev/null 2>&1
echo finished
