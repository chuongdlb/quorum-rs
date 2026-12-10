#!/bin/bash
# bigall.sh ROUND : the four (impl, fs) combinations on copies of evmbig-gold2, steps g,g,k,g
B=$(cd "$(dirname "$0")" && pwd)
R=$1
for c in "go local" "rs local" "go cifs" "rs cifs"; do set -- $c
  echo "=== round $R: $1 $2"; $B/bigrun.sh r$R-$1-$2 $1 $2 evmbig-gold2 g,g,k,g 2>&1 | grep -vE "^    \+"
  docker volume rm -f evmbig-r$R-$1-$2 >/dev/null 2>&1
done
echo finished
