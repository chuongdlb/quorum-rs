#!/bin/bash
B=$(cd "$(dirname "$0")" && pwd)
for impl in go rs; do for mem in 1g 2g; do
  echo "=== noinit jB local $impl $mem"; NODESCRIPT=$B/node-noinit.sh MEM=$mem $B/bigrun.sh ni-$impl-$mem $impl local evmbig-jB g 2>&1 | grep -vE "^    \+"
  docker volume rm -f evmbig-ni-$impl-$mem >/dev/null 2>&1
done; done; echo finished
