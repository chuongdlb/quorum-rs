#!/bin/bash
# peer-up.sh VOL : the peer node (v5 key, 172.30.0.25, rpc 127.0.0.1:18601) on VOL with Go 24.4 (in place), no mining
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B)
docker rm -f evmbig-peer >/dev/null 2>&1
docker run -d --name evmbig-peer --network evmcifs --ip 172.30.0.25 --cpus 1 -p 127.0.0.1:18601:8545 -v $D/cfg/v5:/keys:ro -v $D/genesis-prod.json:/etc/genesis/genesis.json:ro \
  -v $B/peer.sh:/peer.sh:ro -v $1:/data/quorum --entrypoint sh quorumengineering/quorum:24.4 /peer.sh >/dev/null
until [ "$(python3 $D/tools.py head 18601)" -ge 0 ]; do sleep 0.5; done; echo "peer up, head $(python3 $D/tools.py head 18601)"
