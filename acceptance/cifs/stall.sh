#!/bin/bash
# stall.sh IMPL(go|rs) SECONDS  : pause the Samba container for SECONDS right after v4 sealed (v1 proposes next), unpause, watch v1 (on the CIFS share)
cd "$(cd "$(dirname "$0")" && pwd)"
IMPL=$1; X=$2; VOL=${VOL:-evmcifs-a}; GO=quorumengineering/quorum:24.4; RS=$(cat rs-args.txt)
now() { docker run --rm alpine:3.20 date -u +%Y-%m-%dT%H:%M:%SZ; }
cur=$(docker inspect evmc-v1 --format '{{.Config.Image}}' 2>/dev/null)
[ "$IMPL" = go ] && img=$GO || img=quorum-rs-evmcifs:80959f3
if [ "$cur" != "$img" ] || [ "$(docker inspect evmc-v1 --format '{{.State.Running}}' 2>/dev/null)" != true ]; then
  ./net.sh stop 1 >/dev/null 2>&1; ./net.sh rm 1
  [ "$IMPL" = go ] && ./net.sh start 1 $GO $VOL >/dev/null || ./net.sh start 1 "$RS" $VOL >/dev/null
  python3 tools.py wait 18545 18546 150
fi
perl -e 'select(undef,undef,undef,30)'
V4=0xf1a36915d27fd41e2d9d7c0eb40d0da5824dfb5a
python3 - <<PY
import sys,time; sys.path.insert(0,'.')
from tools import *
last=head(18546)
while True:
    h=head(18546)
    if h>last and (blk(18546,h) or {}).get('miner','').lower()=='$V4': break
    time.sleep(0.2)
PY
H0=$(python3 tools.py head 18546); T=$(now); S0=$(date +%s.%N 2>/dev/null || date +%s)
docker pause evmcifs-smb >/dev/null; echo "paused after block $H0 for ${X}s"
perl -e "select(undef,undef,undef,$X)"
docker unpause evmcifs-smb >/dev/null
python3 - <<PY
import sys,time; sys.path.insert(0,'.')
from tools import *
t0=time.time(); rej=None
while time.time()-t0<150:
    h1,h2=head(18545),head(18546)
    if rej is None and h1>=0 and h1>=h2-1 and time.time()-t0>0: rej=time.time()-t0; print('v1 head caught up with net at %.1fs after unpause (v1=%d net=%d)'%(rej,h1,h2))
    if rej is not None and time.time()-t0>rej+30: break
    time.sleep(1)
if rej is None: print('v1 NOT back in sync 150 s after unpause: v1=%d net=%d'%(head(18545),head(18546)))
PY
echo "v1 container: $(docker inspect evmc-v1 --format 'running={{.State.Running}} exit={{.State.ExitCode}} oom={{.State.OOMKilled}} restarts={{.RestartCount}}')"
docker logs --since $T evmc-v1 2>&1 | grep -iE "WARN|ERROR|CRIT|Fatal|panic|corrupt|fsync|I/O|input/output" | grep -v "permission-config\|Unclean shutdown\|Loaded local tx" | cut -c1-260 | head -12
python3 phase.py "stall-$IMPL-${X}s" $T $((H0+1)) 0
