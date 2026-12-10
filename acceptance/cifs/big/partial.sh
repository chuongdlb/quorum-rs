#!/bin/bash
# partial.sh: (b) catch-up interrupted by SIGKILL and continued by the other implementation, then re-opened
B=$(cd "$(dirname "$0")" && pwd); D=$(dirname $B); RS=$D/bin-bloom/geth
bt() { docker run --rm -v $1:/d:ro -v $D/bloomtool/bloomtool-linux:/bt:ro alpine:3.20 /bt $2 /d; }
echo "##### b1: Go killed 70 s into its catch-up, Rust continues, Go reopens"
$B/nodeonce.sh evmbig-up1 go "" 600 kill:70 2>&1 | grep -E "binary|sections stored|exit"
echo "-- Rust continues:"; $B/nodeonce.sh evmbig-up1 rs $RS 600 2>&1 | grep -E "binary|memory.peak|sampler|Upgrading|Finished|sections stored|exit"
bt evmbig-up1 dump > /tmp/up1.dump; diff /tmp/up1.dump /tmp/g26.dump >/dev/null && echo "up1 dump == Go reference: IDENTICAL" || echo "up1 DIFFERS"
echo "-- Go reopens:"; $B/nodeonce.sh evmbig-up1 go "" 15 2>&1 | grep -E "binary|Upgrading|Finished|sections stored|exit"
echo "##### b2: Rust killed 40 s into its catch-up, Go continues, Rust reopens"
$B/nodeonce.sh evmbig-up2 rs $RS 600 kill:40 2>&1 | grep -E "binary|sections stored|exit"
echo "-- Go continues:"; $B/nodeonce.sh evmbig-up2 go "" 600 2>&1 | grep -E "binary|memory.peak|sampler|Upgrading|Finished|sections stored|exit"
bt evmbig-up2 dump > /tmp/up2.dump; diff /tmp/up2.dump /tmp/g26.dump >/dev/null && echo "up2 dump == Go reference: IDENTICAL" || echo "up2 DIFFERS"
echo "-- Rust reopens:"; $B/nodeonce.sh evmbig-up2 rs $RS 15 2>&1 | grep -E "binary|Upgrading|Finished|sections stored|exit"
echo finished
