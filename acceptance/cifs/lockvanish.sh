#!/bin/bash
# lockvanish.sh IMPL(go|rs) [MAXSECS] : a client whose TCP connection to the SMB server is cut (no FIN, like a node that
# vanished) while its geth holds the datadir locks; the holder is then killed (a keeper keeps its mount, like kubelet).
# A second mount of the same share directory then tries to start geth every 15 s: how long is it refused?
cd "$(cd "$(dirname "$0")" && pwd)"
IMPL=$1; MAX=${2:-1500}; G=$PWD/genesis-prod.json
if [ $IMPL = go ]; then IMG=quorumengineering/quorum:24.4; PRE=""; else IMG=quorum-rs-evmcifs:80959f3; PRE="--user 0 -v $PWD/bin-head/geth:/usr/local/bin/geth:ro"; fi
[ -f bin-rel/geth ] && [ $IMPL = rs ] && PRE="--user 0 -v $PWD/bin-rel/geth:/usr/local/bin/geth:ro"
opts=addr=172.30.0.2,username=azure,password=azurepw,file_mode=0777,dir_mode=0777,actimeo=30,mfsymlinks,nosharesock
D=lv-$IMPL-$RANDOM
docker run --rm -v evmcifs-backing:/share alpine:3.20 mkdir -p /share/$D
for v in a b; do docker volume rm -f evmlv-$IMPL-$v >/dev/null 2>&1; docker volume create --driver local --opt type=cifs --opt device=//172.30.0.2/share/$D --opt o=$opts evmlv-$IMPL-$v >/dev/null; done
ports() { docker run --rm --net=host alpine:3.20 netstat -tn | awk '$5 ~ /172.30.0.2:445/ {split($4,a,":"); print a[2]}' | sort; }
docker rm -f evmlv-keep evmlv-hold >/dev/null 2>&1
docker run --rm $PRE -v evmlv-$IMPL-a:/data --user 0 --entrypoint sh -v $G:/g.json:ro $IMG -c "geth --datadir /data/q init /g.json >/dev/null 2>&1; ls /data/q/geth | head -3"
b=$(ports)
docker run -d --name evmlv-keep --user 0 --entrypoint sleep -v evmlv-$IMPL-a:/data alpine:3.20 3000 >/dev/null; sleep 2
docker run -d --name evmlv-hold --network evmcifs $PRE --user 0 -v evmlv-$IMPL-a:/data --entrypoint sh $IMG -c "exec geth --datadir /data/q --nodiscover --port 30311 --ipcdisable --verbosity 3" >/dev/null
for i in $(seq 1 30); do sleep 1; docker logs evmlv-hold 2>&1 | grep -q "Started P2P\|Fatal" && break; done
echo "holder: $(docker logs evmlv-hold 2>&1 | grep -E 'Fatal|Started P2P' | head -1 | cut -c1-90)"
a=$(ports); sport=$(comm -13 <(echo "$b") <(echo "$a") | head -1); echo "holder mount source port: $sport (before: $(echo $b | tr '\n' ' ') after: $(echo $a | tr '\n' ' '))"
contend() { docker run --rm --network evmcifs $PRE --user 0 -v evmlv-$IMPL-b:/data --entrypoint sh $IMG -c "timeout 12 geth --datadir /data/q --nodiscover --port 30312 --ipcdisable --verbosity 3 2>&1 | grep -E 'Fatal|Started P2P' | head -1 | cut -c1-120"; }
[ -n "$sport" ] || { echo "could not find the holder mount socket"; docker rm -f evmlv-keep evmlv-hold >/dev/null 2>&1; exit 1; }
echo "contender while holder alive and connected: $(contend)"
docker run --rm --net=host --privileged alpine:3.20 sh -c "apk add -q iptables >/dev/null 2>&1; iptables -I OUTPUT -p tcp --sport $sport -j DROP; iptables -I INPUT -p tcp --dport $sport -j DROP; iptables -S | grep $sport"
T0=$(date +%s); docker kill evmlv-hold >/dev/null; echo "connection cut and holder killed at $(date +%H:%M:%S)"
smbd() { docker exec evmcifs-smb smbstatus -L 2>/dev/null | grep -c "$D"; }
while [ $(( $(date +%s) - T0 )) -lt $MAX ]; do
  r=$(contend); el=$(( $(date +%s) - T0 ))
  echo "t+${el}s contender: ${r:-<no output>}   (smbstatus locked files under $D: $(smbd))"
  echo "$r" | grep -q "Started P2P" && { echo "second mount started geth after ${el}s"; break; }
  sleep 15
done
docker run --rm --net=host --privileged alpine:3.20 sh -c "apk add -q iptables >/dev/null 2>&1; iptables -D OUTPUT -p tcp --sport $sport -j DROP; iptables -D INPUT -p tcp --dport $sport -j DROP; iptables -S | grep -c $sport"
docker rm -f evmlv-keep evmlv-hold >/dev/null 2>&1
