#!/bin/bash
# attr.sh : anon memory of the Rust node (HEAD release) on the 2M-block datadir for flag variants (differential attribution)
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B)
docker volume rm -f evmattr >/dev/null 2>&1; docker volume create evmattr >/dev/null
docker run --rm -v evmbig-gold2:/g:ro -v evmattr:/d alpine:3.20 sh -c 'cp -a /g/. /d/'
BASE="--datadir /data/quorum --nodiscover --ipcdisable --allow-insecure-unlock --nat extip:172.30.0.23 --verbosity 3 --istanbul.blockperiod 10 --miner.threads 1 --miner.gasprice 0 --emitcheckpoints --txpool.lifetime 0h10m0s --syncmode full --nousb --networkid 1337 --port 30303"
MINE="--mine"; MET="--metrics --pprof --pprof.addr 0.0.0.0 --pprof.port 6060"
HTTP="--http --http.addr 0.0.0.0 --http.port 8545 --http.api admin,eth,debug,miner,net,txpool,personal,web3,istanbul --ws --ws.addr 0.0.0.0 --ws.port 8546 --ws.api admin,eth,debug,miner,net,txpool,personal,web3,istanbul"
run() { # name flags
  docker rm -f evmattr-c >/dev/null 2>&1
  docker run -d --name evmattr-c --network evmcifs --ip 172.30.0.23 --cpus 1 --memory 2g --user 0 -e MALLOC_ARENA_MAX= $3 \
    -v $D/bin-rel/geth:/usr/local/bin/geth:ro -v $D/cfg/v1:/keys:ro -v evmattr:/data/quorum --entrypoint sh quorum-rs-evmcifs:80959f3 -c "cp /keys/nodekey /data/quorum/geth/nodekey; exec geth $2" >/dev/null
  sleep 25
  s=$(docker exec evmattr-c sh -c 'grep -E "^(VmHWM|VmRSS|Threads)" /proc/1/status | tr -s " \t" " " | tr "\n" ";"; awk "/^anon /{a=\$2}/^file /{f=\$2}END{printf \"anon=%d MiB file=%d MiB\", a/1048576, f/1048576}" /sys/fs/cgroup/memory.stat; echo; awk "/^Anonymous:/{a+=\$2}END{print \"smaps Anonymous kB\", a}" /proc/1/smaps')
  echo "$1 => $s"
  docker exec evmattr-c sh -c 'awk "/^[0-9a-f]+-[0-9a-f]+ /{name=\$6; if(name==\"\")name=\"[anon]\"; addr=\$1} /^Anonymous:/{if(\$2>1024) printf \"      %7d kB anon  %s %s\\n\", \$2, addr, name}" /proc/1/smaps' | sort -rn | head -6
  docker rm -f evmattr-c >/dev/null
}
run baseline    "$BASE $MINE $MET $HTTP"
run baseline2   "$BASE $MINE $MET $HTTP"
run baseline3   "$BASE $MINE $MET $HTTP"
docker volume rm -f evmattr >/dev/null
