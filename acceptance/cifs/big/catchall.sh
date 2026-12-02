#!/bin/bash
B=$(cd "$(dirname "$0")" && pwd)
for r in 1 2; do for c in "go local" "rs local" "go cifs" "rs cifs"; do set -- $c
  echo "=== catch-up round $r: $1 $2"; $B/bigrun.sh c$r-$1-$2 $1 $2 evmbig-behind2 c 2>&1 | grep -vE "^    \+"; docker volume rm -f evmbig-c$r-$1-$2 >/dev/null 2>&1
done; done; echo finished
