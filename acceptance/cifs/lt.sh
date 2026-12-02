#!/bin/sh
# lt.sh: init + run a node with no network on /data/quorum; $1 = extra geth flags
geth --datadir /data/quorum init /etc/genesis/genesis.json >/tmp/init.log 2>&1 || { echo INIT FAILED; tail -5 /tmp/init.log; exit 3; }
exec geth --datadir /data/quorum --nodiscover --ipcdisable --syncmode full --nousb --port 0 --maxpeers 0 --verbosity 3 $1
