#!/bin/bash
# mkimport.sh VOL IMPL RLP : copy gold2 to VOL (new) and import RLP with go|rs
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); VOL=$1; IMPL=$2; RLP=$3; SRC=${4:-evmbig-gold2}
docker volume rm -f $VOL >/dev/null 2>&1; docker volume create $VOL >/dev/null; docker run --rm -v $SRC:/g:ro -v $VOL:/d alpine:3.20 sh -c 'cp -a /g/. /d/'
if [ $IMPL = go ]; then docker run --rm --user 0 --entrypoint sh -v $VOL:/data/quorum -v $(dirname $RLP):/in:ro quorumengineering/quorum:24.4 -c "export PRIVATE_CONFIG=ignore; geth --datadir /data/quorum --nousb import /in/$(basename $RLP) 2>&1 | grep -E 'Import done|rror|Fatal' | tail -2"
else docker run --rm --user 0 --entrypoint sh -v $VOL:/data/quorum -v ${BIN:-$D/bin-rel/geth}:/usr/local/bin/geth:ro -v $(dirname $RLP):/in:ro quorum-rs-evmcifs:80959f3 -c "export PRIVATE_CONFIG=ignore; geth --datadir /data/quorum --nousb import /in/$(basename $RLP) 2>&1 | tail -1 | cut -c1-80"; fi
