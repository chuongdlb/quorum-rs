#!/bin/bash
# usage: net.sh start N IMAGE DATAVOL [extra docker args...]   (N = 1..5)
#        net.sh stop N [signal]      net.sh rm N
D=/Users/henry/source/quorum-rs-toolchain/scratch/evm-cifs
cmd=$1; n=$2
case $cmd in
 start)
  img=$3; vol=$4; shift 4
  lim="--cpus 0.5"; [ "$n" = 1 ] && lim="--cpus 1 --memory 2g --memory-swap 2g"
  docker run -d --name evmc-v$n --network evmcifs --ip 172.30.0.$((10+n)) $lim \
   -e POD_IP=172.30.0.$((10+n)) -e VERBOSITY=${VERBOSITY:-3} \
   -p 127.0.0.1:$((18544+n)):8545 \
   -v $D/cfg/v$n:/keys:ro -v $D/cfg/static-nodes.json:/config/static-nodes.json:ro \
   -v ${GENESIS:-$D/genesis.json}:/etc/genesis/genesis.json:ro -v ${NODESH:-$D/node.sh}:/node.sh:ro \
   -v $vol:/data/quorum "$@" --entrypoint sh $img /node.sh ;;
 stop) docker stop -t ${3:-60} evmc-v$n >/dev/null ;;
 kill) docker kill evmc-v$n >/dev/null ;;
 rm) docker rm -f evmc-v$n >/dev/null ;;
esac
