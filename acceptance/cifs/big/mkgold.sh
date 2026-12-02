#!/bin/bash
# mkgold.sh PART1.rlp PART2.rlp BEHINDVOL GOLDVOL (the .rlp files in blockgen/out): `geth init` + `geth import` of part 1 with
# Go 24.4 into BEHINDVOL, copy of it to GOLDVOL, import of part 2 into GOLDVOL (GOLD = BEHIND + part 2)
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); O=$D/blockgen/out
P1=$1; P2=$2; BV=$3; GV=$4
for v in $BV $GV; do docker volume rm -f $v >/dev/null 2>&1; docker volume create $v >/dev/null; done
run() { docker run --rm --user 0 --entrypoint sh --cpus 2 -v $1:/data/quorum -v $D/genesis-prod.json:/g.json:ro -v $O:/in:ro quorumengineering/quorum:24.4 -c "export PRIVATE_CONFIG=ignore; $2"; }
t=$(date +%s)
run $BV "geth --datadir /data/quorum init /g.json 2>&1 | tail -1; geth --datadir /data/quorum --nousb import /in/$P1 2>&1 | grep -E 'Import done|Imported new chain segment|Fatal|rror' | tail -3; du -sh /data/quorum/geth/chaindata /data/quorum/geth/chaindata/ancient 2>/dev/null"
echo "part 1 ($P1) imported in $(( $(date +%s)-t )) s"
docker run --rm -v $BV:/g:ro -v $GV:/d alpine:3.20 sh -c 'cp -a /g/. /d/'
t=$(date +%s)
run $GV "geth --datadir /data/quorum --nousb import /in/$P2 2>&1 | grep -E 'Import done|Imported new chain segment|Fatal|rror' | tail -3; du -sh /data/quorum/geth/chaindata"
echo "part 2 ($P2) imported in $(( $(date +%s)-t )) s"
