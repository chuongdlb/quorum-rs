#!/bin/bash
# bigrun.sh TAG IMPL(go|rs) FS(local|cifs) SRCVOL SEQ [PEER]
#   Copies the golden datadir volume SRCVOL into a fresh volume (local, or CIFS with the production mount options on
#   the Samba share), then runs SEQ = list of steps separated by commas, each:
#     g = start, wait http, 60 s idle, graceful stop (docker stop -t 120)   k = same but SIGKILL
#     c = start with the peer (catch-up from PEER), wait until head >= peer head-1, 30 s, graceful stop
#   Per step: /out/mem.csv (100 ms cgroup samples), marks, events, logs -> big/runs/TAG/<n><step>/
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B)
TAG=$1; IMPL=$2; FS=$3; SRC=$4; SEQ=$5
GO=quorumengineering/quorum:24.4
VOL=evmbig-$TAG; R=$B/runs/$TAG; mkdir -p $R
now() { python3 -c 'import time;print(time.time())'; }
docker rm -f evmbig-$TAG >/dev/null 2>&1
if [ $FS = local ]; then
  docker volume create $VOL >/dev/null
else
  docker run --rm -v evmcifs-backing:/share alpine:3.20 mkdir -p /share/big-$TAG
  docker volume create --driver local --opt type=cifs --opt device=//172.30.0.2/share/big-$TAG \
    --opt o=addr=172.30.0.2,username=azure,password=azurepw,file_mode=0777,dir_mode=0777,actimeo=30,mfsymlinks,nosharesock $VOL >/dev/null
fi
t0=$(now)
docker run --rm --network evmcifs -v $SRC:/g:ro -v $VOL:/d alpine:3.20 sh -c 'cp -a /g/. /d/ && du -sh /d | cut -f1' 
echo "copied golden -> $VOL ($FS) in $(python3 -c "print(round($(now)-$t0,1))") s"
i=0
for step in ${SEQ//,/ }; do
  i=$((i+1)); L=$R/$i$step; rm -rf $L; mkdir -p $L; chmod 777 $L
  docker run --rm --privileged alpine:3.20 sh -c 'sync; echo 3 > /proc/sys/vm/drop_caches'
  static=$B/static-empty.json; [ $step = c ] && static=$B/static-peer.json
  if [ $IMPL = go ]; then pre=""; img=$GO; else pre=${RS_PRE-"--user 0 -v $D/bin-rel/geth:/usr/local/bin/geth:ro"}; img=${RS_IMG:-quorum-rs-evmcifs:80959f3}; fi   # RS_PRE="--user 0" RS_IMG=quorum-rs:<commit> runs a node image as it is
  ts=$(now)
  docker run -d --name evmbig-$TAG --network evmcifs --ip 172.30.0.21 --cpus 1 --memory ${MEM:-2g} --memory-swap ${MEM:-2g} $pre \
    -e POD_IP=172.30.0.21 -p 127.0.0.1:18600:8545 \
    -v $D/cfg/v1:/keys:ro -v $static:/config/static-nodes.json:ro -v $D/genesis-prod.json:/etc/genesis/genesis.json:ro \
    -v ${NODESCRIPT:-$B/node-bench.sh}:/node.sh:ro -v $B/sampler.sh:/bench/sampler.sh:ro -v $L:/out -v $VOL:/data/quorum \
    $DENV --entrypoint sh $img /node.sh >/dev/null
  th=""; hd=-1
  for s in $(seq 1 1800); do
    hd=$(python3 $D/tools.py head 18600)
    if [ "$step" = c ]; then
      ph=$(python3 $D/tools.py head 18601)
      [ "$hd" -ge 0 ] && [ "$ph" -ge 0 ] && [ "$hd" -ge $((ph-1)) ] && { th=$(now); break; }
    else
      [ "$hd" -ge 0 ] && { th=$(now); break; }
    fi
    docker inspect -f '{{.State.Running}}' evmbig-$TAG | grep -q true || { echo "step $i$step: container exited early"; break; }
    perl -e 'select(undef,undef,undef,0.2)'
  done
  echo "step $i$step: ready (head=$hd) after $(python3 -c "print(round($th-$ts,1) if '$th' else None)") s from docker run"
  [ -z "$th" ] && { th=$ts; echo "step $i$step: NOT READY: exit=$(docker inspect evmbig-$TAG --format '{{.State.ExitCode}} oom={{.State.OOMKilled}}')"; }
  python3 -c "
import sys;sys.path.insert(0,'$D')
from rpc import rpc
print(rpc(18600,'web3_clientVersion',timeout=5)['result'])" > $L/client 2>&1
  echo "step $i$step: binary $(cat $L/client)"
  perl -e "select(undef,undef,undef,12)"; $D/smapsum.sh evmbig-$TAG > $L/smaps-12s.txt 2>&1
  perl -e "select(undef,undef,undef,$([ $step = c ] && echo 18 || echo 48))"
  tstop=$(now)
  if [ $step = k ]; then docker kill evmbig-$TAG >/dev/null; else docker stop -t 120 evmbig-$TAG >/dev/null; fi
  echo "step $i$step: stop took $(python3 -c "print(round($(now)-$tstop,1))") s, exit=$(docker inspect evmbig-$TAG --format '{{.State.ExitCode}} oom={{.State.OOMKilled}}')"
  docker logs -t evmbig-$TAG > $L/log.txt 2>&1
  echo "$ts $th" > $L/host_times
  docker rm evmbig-$TAG >/dev/null
  python3 $B/bigsum.py $L | sed "s/^/  /"
done
