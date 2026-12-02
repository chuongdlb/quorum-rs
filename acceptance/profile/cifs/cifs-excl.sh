#!/bin/bash
# cifs-excl.sh ID HOLDER CONTENDER SAME   (HOLDER/CONTENDER: go | rs | rsold ; SAME 1 = same mount, 0 = second mount)
# Real geth binaries from the release images on the evm agent's Samba share (production mount options,
# no nobrl). The holder runs a node on a datadir; the contender starts a node on the same datadir
# (through the same or a second CIFS mount) and must be refused; then the holder is SIGKILLed
# (its mount stays, a keeper container holds it, like kubelet) and the contender must start at once.
ID=$1; H=$2; C=$3; SAME=$4
G=/Users/henry/source/quorum-rs-toolchain/scratch/auditor/prof-s1/in/genesis/genesis.json
img() { case $1 in go) echo quorumengineering/quorum:24.4;; rs) echo quorum-rs:c2d8513;; rsold) echo quorum-rs:25bea79;; esac; }
dd=/data/x-$H-$C-$SAME-$RANDOM
v1=$ID-a; v2=$ID-b; [ "$SAME" = 1 ] && v2=$v1
docker run -d --name $ID-keep --network evmcifs --user 0 -v $v1:/data --entrypoint sleep alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc 300 >/dev/null
# the datadir is initialised by the holder's own implementation (as the pod does)
docker run -d --name $ID-holder --network evmcifs --user 0 -v $G:/g.json:ro -v $v1:/data --entrypoint sh $(img $H) \
  -c "geth --datadir $dd init /g.json >/dev/null 2>&1; exec geth --datadir $dd --nodiscover --port 30311 --ipcdisable --verbosity 3" >/dev/null
for i in $(seq 1 20); do sleep 1; docker logs $ID-holder 2>&1 | grep -q "Started P2P\|Fatal" && break; done
hs=$(docker logs $ID-holder 2>&1 | grep -E "Fatal|Started P2P" | head -1 | cut -c1-90)
smb=$(docker exec evmcifs-smb smbstatus -b 2>/dev/null | grep -c "SMB3")
contend() { docker run --rm --network evmcifs --user 0 -v $v2:/data --entrypoint sh $(img $C) \
  -c "timeout 12 geth --datadir $dd --nodiscover --port 30312 --ipcdisable --verbosity 3 2>&1 | grep -E 'Fatal|Started P2P' | head -1 | cut -c1-110"; }
c1=$(contend)
docker kill $ID-holder >/dev/null; sleep 0.3
c2=$(contend)
ref=$(echo "$c1" | grep -q Fatal && echo REFUSED || echo "NOT-REFUSED")
re=$(echo "$c2" | grep -q "Started P2P" && echo REOPENED || echo "NOT-REOPENED")
echo "holder=$H contender=$C same-mount=$SAME smb-sessions-while-held=$smb | holder: [$hs] | while held: $ref [$c1] | after SIGKILL: $re [$c2]"
docker rm -f $ID-holder $ID-keep >/dev/null 2>&1
