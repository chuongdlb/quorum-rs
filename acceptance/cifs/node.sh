#!/bin/sh
# the owner's pod script (helm goquorum-node statefulset + bin/geth/tests/owner_line.rs), $POD_IP from the pod
export PRIVATE_CONFIG=ignore
geth --datadir=/data/quorum init /etc/genesis/genesis.json
cp /keys/nodekey /data/quorum/geth/nodekey
cp /config/static-nodes.json /data/quorum/geth/static-nodes.json
mkdir -p /data/quorum/keystore/
cp /keys/accountKeystore /data/quorum/keystore/key;
rm /data/quorum/keystore/UTC-*;
UNLOCK_ADDR=$(cat /keys/accountAddress) ;
exec geth \
  --datadir /data/quorum \
  --nodiscover --ipcdisable \
  --allow-insecure-unlock \
  --nat extip:$POD_IP \
  --verbosity 3 \
  --istanbul.blockperiod 1 $NODE_EXTRA --mine --miner.threads 1 --miner.gasprice 0 --emitcheckpoints \
  --txpool.lifetime 0h10m0s \
  --syncmode full --nousb \
  --metrics --pprof --pprof.addr 0.0.0.0 --pprof.port 6060 \
  --networkid 1337 \
  --port 30303 \
  --http --http.addr 0.0.0.0 --http.port 8545 --http.corsdomain '*' --http.vhosts '*' --http.api admin,db,eth,debug,miner,net,shh,txpool,personal,web3,quorum,istanbul \
  --ws --ws.addr 0.0.0.0 --ws.port 8546 --ws.origins '*' --ws.api admin,db,eth,debug,miner,net,shh,txpool,personal,web3,quorum,istanbul
