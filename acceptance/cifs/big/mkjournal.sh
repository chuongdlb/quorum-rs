#!/bin/bash
# mkjournal.sh TAG COUNT : Go 24.4 node (owner's script) on a copy of gold2 syncs COUNT blocks (62 KB each) from the peer, then a graceful stop,
# leaving the LevelDB journal (chaindata/*.log) of everything written since the open. The volume evmbig-TAG is the result.
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); TAG=$1; CNT=$2
VOL=evmbig-$TAG; docker volume rm -f $VOL >/dev/null 2>&1; docker volume create $VOL >/dev/null
docker run --rm -v evmbig-gold2:/g:ro -v $VOL:/d alpine:3.20 sh -c 'cp -a /g/. /d/'
L=$B/runs/mk-$TAG; rm -rf $L; mkdir -p $L; chmod 777 $L
docker rm -f evmbig-mk >/dev/null 2>&1
docker run -d --name evmbig-mk --network evmcifs --ip 172.30.0.21 --cpus 1 --memory 2g -e POD_IP=172.30.0.21 -p 127.0.0.1:18600:8545 \
  -v $D/cfg/v1:/keys:ro -v $B/static-peer.json:/config/static-nodes.json:ro -v $D/genesis-prod.json:/etc/genesis/genesis.json:ro \
  -v $B/node-bench.sh:/node.sh:ro -v $B/sampler.sh:/bench/sampler.sh:ro -v $L:/out -v $VOL:/data/quorum --entrypoint sh quorumengineering/quorum:24.4 /node.sh >/dev/null
until [ "$(python3 $D/tools.py head 18600)" -ge $((2000000+CNT)) ]; do sleep 0.5; done
docker stop -t 120 evmbig-mk >/dev/null; echo "stopped at head >= $((2000000+CNT)), exit=$(docker inspect evmbig-mk --format '{{.State.ExitCode}}')"
docker rm evmbig-mk >/dev/null
docker run --rm -v $VOL:/d alpine:3.20 sh -c 'ls -la /d/geth/chaindata/*.log; du -sh /d/geth/chaindata'
