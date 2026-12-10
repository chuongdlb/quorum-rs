#!/bin/bash
# reorg.sh: (d) a node on the indexed main chain (head 2,026,000) syncs a heavier side chain from a peer (fork at block 1,990,000, inside section 485,
# head 2,027,000): the indexer must roll back sections 485.. and re-index the new chain. Same with Rust (index build) and Go; the datadirs are compared.
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); RS=$D/bin-bloom/geth
bt() { docker run --rm -v $1:/d:ro -v $D/bloomtool/bloomtool-linux:/bt:ro alpine:3.20 /bt $2 /d; }
for impl in rs go; do
  V=evmbig-rg-$impl; docker volume rm -f $V >/dev/null 2>&1; docker volume create $V >/dev/null; docker run --rm -v evmbig-ra:/g:ro -v $V:/d alpine:3.20 sh -c 'cp -a /g/. /d/'
  echo "##### $impl: sections before: $(bt $V count)"
  $B/peer-up.sh evmbig-palt
  STATIC=$B/static-peer.json $B/nodeonce.sh $V $impl $RS 400 2>&1 | grep -E "binary|memory.peak|sampler|Upgrading|Finished|sections stored|exit|reorg"
  python3 - <<PY
import sys; sys.path.insert(0,'$D')
from tools import *
print('node head (after stop, from peer view): peer head', head(18601))
PY
  docker logs evmbig-peer 2>&1 | grep -iE "reorg" | head -2 | cut -c1-160
  docker rm -f evmbig-peer >/dev/null
  grep -iE "reorg|Chain split|Imported new chain segment.*number=2027000|Import" $B/runs/once-*/log.txt 2>/dev/null | tail -0
  bt $V dump > /tmp/rg-$impl.dump
done
diff /tmp/rg-rs.dump /tmp/rg-go.dump >/dev/null && echo "reorg datadirs (rust vs go): IDENTICAL dumps" || echo "reorg datadirs DIFFER"
grep -c "^section" /tmp/rg-rs.dump /tmp/rg-go.dump
echo finished
