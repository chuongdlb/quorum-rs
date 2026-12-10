#!/bin/bash
# oomfollow.sh IMPL MEM SCRIPT : copy of evmbig-jB, start the node under MEM, report journal/tables before and after each start (OOM-killed or not), then open with Go.
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); IMPL=$1; MEM=$2; SC=$3
GO=quorumengineering/quorum:24.4; V=evmbig-of-$IMPL
[ -n "$KEEP" ] || docker volume rm -f $V >/dev/null 2>&1; docker volume create $V >/dev/null; docker run --rm -v evmbig-jB:/g:ro -v $V:/d alpine:3.20 sh -c 'cp -a /g/. /d/'
st() { docker run --rm -v $V:/d alpine:3.20 sh -c 'echo "  journal $(ls -l /d/geth/chaindata/*.log | awk "{print \$5}" | tr "\n" " ") bytes; tables $(ls /d/geth/chaindata | grep -c ldb); manifest $(ls /d/geth/chaindata | grep MANIFEST | tr "\n" " ")"'; }
if [ $IMPL = go ]; then pre=""; img=$GO; else pre="--user 0 -v $D/bin-rel/geth:/usr/local/bin/geth:ro"; img=quorum-rs-evmcifs:80959f3; fi
echo "before:"; st
for i in 1 2 3; do
  R=$B/runs/of-$IMPL-$i; rm -rf $R; mkdir -p $R; chmod 777 $R; docker rm -f of >/dev/null 2>&1
  docker run -d --name of --network evmcifs --ip 172.30.0.21 --cpus 1 --memory $MEM --memory-swap $MEM $pre -e POD_IP=172.30.0.21 -p 127.0.0.1:18600:8545 \
   -v $D/cfg/v1:/keys:ro -v $B/static-empty.json:/config/static-nodes.json:ro -v $D/genesis-prod.json:/etc/genesis/genesis.json:ro \
   -v $SC:/node.sh:ro -v $B/sampler.sh:/bench/sampler.sh:ro -v $R:/out -v $V:/data/quorum --entrypoint sh $img /node.sh >/dev/null
  t0=$(date +%s); ok=no
  for k in $(seq 1 120); do [ "$(python3 $D/tools.py head 18600 2>/dev/null)" -ge 0 ] 2>/dev/null && { ok=yes; break; }; [ "$(docker inspect of --format '{{.State.Running}}')" = false ] && break; perl -e 'select(undef,undef,undef,0.5)'; done
  echo "start $i: http_up=$ok after $(( $(date +%s)-t0 )) s; running=$(docker inspect of --format '{{.State.Running}} exit={{.State.ExitCode}} oom={{.State.OOMKilled}}'); peak $(docker run --rm alpine:3.20 true; awk -F, 'NR>1&&$5>m{m=$5}END{print int(m/1048576)}' $R/mem.csv) MiB  memory.peak"
  docker logs of 2>&1 | grep -iE "Fatal|panic|corrupt|error" | head -2 | cut -c1-160
  docker stop -t 60 of >/dev/null 2>&1; docker rm of >/dev/null 2>&1; st
  [ $ok = yes ] && break
done
echo "Go open of the same datadir:"; docker run --rm --entrypoint sh -v $V:/data/quorum -v $D/genesis-prod.json:/g.json:ro $GO -c 'export PRIVATE_CONFIG=ignore; geth --datadir /data/quorum --nousb init /g.json 2>&1 | grep -E "Successfully|Fatal|rror" | head -2 | cut -c1-140; geth --datadir /data/quorum --nousb --nodiscover --maxpeers 0 --exec "eth.blockNumber" console 2>&1 | tail -3 | cut -c1-120' 
[ -n "$KEEP" ] || docker volume rm -f $V >/dev/null
