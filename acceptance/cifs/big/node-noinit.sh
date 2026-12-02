#!/bin/sh
# the owner's pod script (as node.sh) plus time marks; $BENCH_BP = block period
export PRIVATE_CONFIG=ignore
up() { cut -d' ' -f1 /proc/uptime; }
sh /bench/sampler.sh /out/mem.csv &
echo "init_start $(up)" >> /out/marks
# no geth init (variant: the node opens the database itself)
echo "init_end $(up)" >> /out/marks
cp /keys/nodekey /data/quorum/geth/nodekey
cp /config/static-nodes.json /data/quorum/geth/static-nodes.json
mkdir -p /data/quorum/keystore/
cp /keys/accountKeystore /data/quorum/keystore/key;
rm /data/quorum/keystore/UTC-*;
echo "exec $(up)" >> /out/marks
exec geth \
  --datadir /data/quorum \
  --nodiscover --ipcdisable \
  --allow-insecure-unlock \
  --nat extip:$POD_IP \
  --verbosity 3 \
  --istanbul.blockperiod ${BENCH_BP:-10} --mine --miner.threads 1 --miner.gasprice 0 --emitcheckpoints \
  --txpool.lifetime 0h10m0s \
  --syncmode full --nousb \
  --metrics --pprof --pprof.addr 0.0.0.0 --pprof.port 6060 \
  --networkid 1337 \
  --port 30303 \
  --http --http.addr 0.0.0.0 --http.port 8545 --http.corsdomain '*' --http.vhosts '*' --http.api admin,db,eth,debug,miner,net,shh,txpool,personal,web3,quorum,istanbul \
  --ws --ws.addr 0.0.0.0 --ws.port 8546 --ws.origins '*' --ws.api admin,db,eth,debug,miner,net,shh,txpool,personal,web3,quorum,istanbul
