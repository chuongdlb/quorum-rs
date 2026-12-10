#!/bin/bash
# logsrun.sh TAG IMPL FS SRCVOL [WAIT_INDEX_SECS] : start the owner's script on a copy of SRCVOL (1 CPU, 2 GB), wait until the node (Go: the bloombits
# upgrade) is done, run the eth_getLogs battery, report time to index / peak memory, stop. Volume evmbig-TAG is kept (rm it after).
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); TAG=$1; IMPL=$2; FS=$3; SRC=$4
GO=quorumengineering/quorum:24.4; VOL=evmbig-$TAG; R=$B/runs/$TAG; rm -rf $R; mkdir -p $R; chmod 777 $R
docker rm -f evmbig-$TAG >/dev/null 2>&1; docker volume rm -f $VOL >/dev/null 2>&1
if [ $FS = local ]; then docker volume create $VOL >/dev/null; else
  docker run --rm -v evmcifs-backing:/share alpine:3.20 mkdir -p /share/big-$TAG
  docker volume create --driver local --opt type=cifs --opt device=//172.30.0.2/share/big-$TAG --opt o=addr=172.30.0.2,username=azure,password=azurepw,file_mode=0777,dir_mode=0777,actimeo=30,mfsymlinks,nosharesock $VOL >/dev/null; fi
docker run --rm -v $SRC:/g:ro -v $VOL:/d alpine:3.20 sh -c 'cp -a /g/. /d/'
if [ $IMPL = go ]; then pre=""; img=$GO; else pre="--user 0 -v ${BIN:-$D/bin-rel/geth}:/usr/local/bin/geth:ro"; img=quorum-rs-evmcifs:80959f3; fi
docker run --rm --privileged alpine:3.20 sh -c 'sync; echo 3 > /proc/sys/vm/drop_caches'
docker run -d --name evmbig-$TAG --network evmcifs --ip 172.30.0.21 --cpus 1 --memory 2g --memory-swap 2g $pre -e POD_IP=172.30.0.21 -p 127.0.0.1:18600:8545 \
  -v $D/cfg/v1:/keys:ro -v $B/static-empty.json:/config/static-nodes.json:ro -v $D/genesis-prod.json:/etc/genesis/genesis.json:ro \
  -v $B/node-bench.sh:/node.sh:ro -v $B/sampler.sh:/bench/sampler.sh:ro -v $R:/out -v $VOL:/data/quorum --entrypoint sh $img /node.sh >/dev/null
until [ "$(python3 $D/tools.py head 18600)" -ge 0 ]; do sleep 0.3; done
echo "binary: $(python3 -c "
import sys;sys.path.insert(0,'$D')
from rpc import rpc
print(rpc(18600,'web3_clientVersion')['result'], 'head', int(rpc(18600,'eth_blockNumber')['result'],16))")"
if [ $IMPL = go ] && [ -z "$NOWAIT" ]; then
  for i in $(seq 1 600); do docker logs evmbig-$TAG 2>&1 | grep -q "Finished upgrading chain index" && break; perl -e 'select(undef,undef,undef,1)'; done
  docker logs -t evmbig-$TAG 2>&1 | grep -E "Upgrading chain index|Finished upgrading" | sed -n '1p;$p' | cut -c1-150
fi
echo "cgroup memory.peak before queries: $(( $(docker exec evmbig-$TAG cat /sys/fs/cgroup/memory.peak) / 1048576 )) MiB (anon now $(( $(docker exec evmbig-$TAG awk '/^anon /{print $2}' /sys/fs/cgroup/memory.stat) / 1048576 )) MiB)"
python3 $B/${BATTERY:-logq}.py 18600 evmbig-$TAG $R
python3 - <<PY
import json,csv
r=json.load(open('$R/results.json'))
rows=[l.strip().split(',') for l in open('$R/mem.csv')][1:]
rows=[(float(x[0]),int(x[1]),int(x[2])) for x in rows if len(x)==5 and x[4].isdigit()]
for k,v in r.items():
    s=[x for x in rows if v['u0']<=x[0]<=v['u1']+0.2]
    if s and v['seconds']>1: print('  %-28s window max anon %4d MiB, cur %4d MiB'%(k,max(x[2] for x in s)>>20,max(x[1] for x in s)>>20))
PY
echo "final memory.peak $(( $(docker exec evmbig-$TAG cat /sys/fs/cgroup/memory.peak) / 1048576 )) MiB; oom: $(docker exec evmbig-$TAG grep oom_kill /sys/fs/cgroup/memory.events)"
docker logs -t evmbig-$TAG > $R/log.txt 2>&1
docker stop -t 60 evmbig-$TAG >/dev/null; docker rm evmbig-$TAG >/dev/null
