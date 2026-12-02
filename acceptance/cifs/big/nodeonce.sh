#!/bin/bash
# nodeonce.sh VOL IMPL(go|rs) [BIN] [MAXSECS] [MODE]: the owner's script on volume VOL itself (no copy) under 1 CPU / 2 GB. MODE wait (default): wait for
# "Finished upgrading chain index" (or MAXSECS), then graceful stop; MODE kill:SECS: SIGKILL after SECS seconds. Prints binary, time to the first/last
# index message, sections stored, memory.peak and max anon.
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); VOL=$1; IMPL=$2; BIN=${3:-$D/bin-rel/geth}; MAXS=${4:-300}; MODE=${5:-wait}
GO=quorumengineering/quorum:24.4; R=$B/runs/once-$$; mkdir -p $R; chmod 777 $R
if [ $IMPL = go ]; then pre=""; img=$GO; else pre="--user 0 -v $BIN:/usr/local/bin/geth:ro"; img=quorum-rs-evmcifs:80959f3; fi
docker rm -f evmonce >/dev/null 2>&1
docker run --rm --privileged alpine:3.20 sh -c 'sync; echo 3 > /proc/sys/vm/drop_caches'
docker run -d --name evmonce --network evmcifs --ip 172.30.0.21 --cpus 1 --memory 2g --memory-swap 2g $pre -e POD_IP=172.30.0.21 -p 127.0.0.1:18600:8545 \
  -v $D/cfg/v1:/keys:ro -v ${STATIC:-$B/static-empty.json}:/config/static-nodes.json:ro -v $D/genesis-prod.json:/etc/genesis/genesis.json:ro \
  -v $B/node-bench.sh:/node.sh:ro -v $B/sampler.sh:/bench/sampler.sh:ro -v $R:/out -v $VOL:/data/quorum --entrypoint sh $img /node.sh >/dev/null
T0=$(date +%s.%N)
until [ "$(python3 $D/tools.py head 18600)" -ge 0 ]; do sleep 0.3; done
echo "binary: $(python3 -c "
import sys;sys.path.insert(0,'$D')
from rpc import rpc
print(rpc(18600,'web3_clientVersion')['result'], 'head', int(rpc(18600,'eth_blockNumber')['result'],16))")  http up after $(python3 -c "import time;print('%.1f'%(time.time()-$T0))") s"
if [ "${MODE%%:*}" = kill ]; then perl -e "select(undef,undef,undef,${MODE#kill:})"; docker kill evmonce >/dev/null
else for i in $(seq 1 $MAXS); do docker logs evmonce 2>&1 | grep -q "Finished upgrading chain index" && break; [ "$(docker inspect evmonce --format '{{.State.Running}}')" = true ] || break; perl -e 'select(undef,undef,undef,1)'; done
  perl -e 'select(undef,undef,undef,3)'; fi
if [ "$(docker inspect evmonce --format '{{.State.Running}}')" = true ]; then
  echo "memory.peak $(( $(docker exec evmonce cat /sys/fs/cgroup/memory.peak) / 1048576 )) MiB, anon now $(( $(docker exec evmonce awk '/^anon /{print $2}' /sys/fs/cgroup/memory.stat) / 1048576 )) MiB"; fi
docker logs -t evmonce > $R/log.txt 2>&1
python3 - <<PY
import csv
rows=[l.strip().split(',') for l in open('$R/mem.csv')][1:]
rows=[(float(x[0]),int(x[1]),int(x[2]),int(x[4])) for x in rows if len(x)==5 and x[4].isdigit()]
print('sampler: max anon %d MiB, max cur %d MiB, peak %d MiB'%(max(r[2] for r in rows)>>20,max(r[1] for r in rows)>>20,max(r[3] for r in rows)>>20))
PY
grep -E "Run|Upgrading chain index|Finished upgrading|Section processing|Chain indexing|ERROR|CRIT" $R/log.txt | grep -v "Unavailable modules" | sed -n '1p;2p;$p' | cut -c1-170
grep -iE "reorg|chain split|Upgrading chain|Finished upgrading|Section processing" $R/log.txt | head -4 | cut -c1-170
docker stop -t 60 evmonce >/dev/null 2>&1; echo "exit=$(docker inspect evmonce --format '{{.State.ExitCode}}')"; docker rm evmonce >/dev/null 2>&1
echo "sections stored: $(docker run --rm -v $VOL:/d:ro -v $D/bloomtool/bloomtool-linux:/bt:ro alpine:3.20 /bt count /d)"
