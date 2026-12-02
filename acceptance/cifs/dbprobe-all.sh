#!/bin/bash
cd "$(cd "$(dirname "$0")" && pwd)"
PD=${PD:-bin-fix}
for fl in ${FLAVORS:-prod local}; do for same in 1 0; do [ $fl = local ] && [ $same = 0 ] && continue
 for kind in leveldb freezer; do for p in rs:rs go:rs rs:go go:go; do
   ./dbprobe.sh $kind ${p%%:*} ${p##*:} $fl $same $PD p$RANDOM
 done; done; done; done
echo done
