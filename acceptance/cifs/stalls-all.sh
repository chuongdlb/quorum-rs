#!/bin/bash
cd "$(cd "$(dirname "$0")" && pwd)"
for a in "rs 30" "rs 120" "go 10" "go 30" "go 120"; do set -- $a; ./stall.sh $1 $2 > stall-$1-$2.txt 2>&1; done
echo alldone > stalls-done.txt
