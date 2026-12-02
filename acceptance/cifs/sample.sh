#!/bin/bash
# sample.sh CONTAINER PORT OUTCSV [SECONDS]  - memory (cgroup v2) and head every 2 s
c=$1; port=$2; out=$3; end=$(( $(date +%s) + ${4:-3600} ))
echo "t,head,mem_current,anon,file,peak" > $out
while [ $(date +%s) -lt $end ]; do
  docker inspect -f '{{.State.Running}}' $c 2>/dev/null | grep -q true || { sleep 1; continue; }
  s=$(docker exec $c sh -c 'cat /sys/fs/cgroup/memory.current; awk "/^anon /{a=\$2}/^file /{f=\$2}END{print a\" \"f}" /sys/fs/cgroup/memory.stat; cat /sys/fs/cgroup/memory.peak' 2>/dev/null | tr '\n' ' ')
  h=$(python3 -c "
import sys;sys.path.insert(0,'.')
from rpc import rpc
try: print(int(rpc($port,'eth_blockNumber',timeout=2)['result'],16))
except Exception: print(-1)")
  echo "$(date +%s),$h,$(echo $s | awk '{print $1","$2","$3","$4}')" >> $out
  sleep 2
done
