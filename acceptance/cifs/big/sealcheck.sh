#!/bin/bash
# sealcheck.sh IMPL(rs|go) OBSERVE_SECS : 4 validators (v2..v4 Go on gold2 copies, block period 1 s), v1 = IMPL on a gold2 copy WITHOUT bloombits index (1 CPU / 2 GB):
# does v1 keep sealing its turns on time while its index catch-up runs? Reports v1's index start/finish, v1-sealed blocks, blocks later than 2 s.
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); cd $D
IMPL=$1; OBS=${2:-200}; GO=quorumengineering/quorum:24.4; RSI="--user 0 -v $D/bin-bloom/geth:/usr/local/bin/geth:ro quorum-rs-evmcifs:80959f3"
export GENESIS=$B/genesis-live.json
now() { docker run --rm alpine:3.20 date -u +%Y-%m-%dT%H:%M:%SZ; }
for n in 1 2 3 4; do v=evml3-v$n; docker volume rm -f $v >/dev/null 2>&1; docker volume create $v >/dev/null
  docker run --rm -v evmbig-gold2:/g:ro -v $v:/d alpine:3.20 sh -c 'cp -a /g/. /d/'; done
docker run --rm -v evml3-v1:/d -v $D/bloomtool/bloomtool-linux:/bt:ro alpine:3.20 /bt drop /d
for n in 2 3 4; do ./net.sh start $n $GO evml3-v$n >/dev/null; done
until [ "$(python3 tools.py head 18546)" -ge 2000004 ]; do sleep 1; done
H0=$(python3 tools.py head 18546); T=$(now)
if [ $IMPL = go ]; then ./net.sh start 1 $GO evml3-v1 >/dev/null; else ./net.sh start 1 "$RSI" evml3-v1 >/dev/null; fi
python3 tools.py wait 18545 18546 200
echo "binary: $(python3 -c "
import sys;sys.path.insert(0,'.')
from rpc import rpc
print(rpc(18545,'web3_clientVersion')['result'])") started at net head $H0"
perl -e "select(undef,undef,undef,$OBS)"
docker logs -t evmc-v1 2>&1 | grep -E "Upgrading chain index|Finished upgrading" | cut -c1-120 | sed -n '1p;$p'
echo "v1 memory.peak $(( $(docker exec evmc-v1 cat /sys/fs/cgroup/memory.peak) / 1048576 )) MiB, anon $(( $(docker exec evmc-v1 awk '/^anon /{print $2}' /sys/fs/cgroup/memory.stat) / 1048576 )) MiB; sections stored: (after stop)"
python3 $B/evaluate3.py "sealcheck-$IMPL" $T $((H0+1))
for n in 1 2 3 4; do ./net.sh stop $n >/dev/null 2>&1; ./net.sh rm $n; done
docker run --rm -v evml3-v1:/d:ro -v $D/bloomtool/bloomtool-linux:/bt:ro alpine:3.20 /bt count /d
for n in 1 2 3 4; do docker volume rm -f evml3-v$n >/dev/null 2>&1; done
