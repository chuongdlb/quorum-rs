#!/bin/bash
B=$(cd "$(dirname "$0")" && pwd)
for c in "rs 160m $B/node-noinit.sh" "go 160m $B/node-noinit.sh" "rs 160m $B/node-bench.sh" "go 160m $B/node-bench.sh"; do echo "##### $c"; $B/oomfollow.sh $c 2>&1 | grep -v "^INFO\|^WARN"; done; echo finished
