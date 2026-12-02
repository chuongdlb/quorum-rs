#!/bin/bash
# journalall.sh : first open of a datadir whose journal is 66 MB (jA) / 143 MB (jB), Go and Rust, 2 GiB and 1 GiB, local and CIFS
B=$(cd "$(dirname "$0")" && pwd)
for j in jA jB; do for fs in local cifs; do for impl in go rs; do for mem in 2g 1g; do
  echo "=== $j $fs $impl $mem"; MEM=$mem $B/bigrun.sh $j-$impl-$fs-$mem $impl $fs evmbig-$j g,g 2>&1 | grep -vE "^    \+"
  docker volume rm -f evmbig-$j-$impl-$fs-$mem >/dev/null 2>&1
done; done; done; done
echo finished
