#!/bin/sh
export PRIVATE_CONFIG=ignore
geth --datadir=/data/quorum init /etc/genesis/genesis.json
cp /keys/nodekey /data/quorum/geth/nodekey
exec geth --datadir /data/quorum --nodiscover --ipcdisable --nat extip:172.30.0.25 --verbosity 3 --syncmode full --nousb --networkid 1337 --port 30303 \
  --http --http.addr 0.0.0.0 --http.port 8545 --http.vhosts '*' --http.api eth,net,web3,admin
