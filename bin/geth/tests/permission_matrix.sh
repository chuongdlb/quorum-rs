#!/bin/bash
# permission_matrix.sh GOBIN RUSTBIN [WORKDIR]: the smart-contract permissioning scenario of
# permission_matrix.py for the four Go/Rust pairings (A, B), v2 model, one after the other.
# Expected: four lines `PERM-RESULT <A> <B> v2 PASS {...}` (12 checks each). Prints load1 before each run.
G=${1:?go geth}; R=${2:?rust geth}; W=${3:-$(mktemp -d)}
mkdir -p "$W"; cd "$(dirname "$0")"
for c in "go go" "rust rust" "go rust" "rust go"; do
  set -- $c; d=$W/run-$1-$2; rm -rf "$d"
  echo "load1 $(uptime | sed 's/.*load averages*: //')"
  python3 permission_matrix.py "$d" $1 $2 "$G" "$R" > "$W/out-$1-$2.txt" 2>&1
  grep PERM-RESULT "$W/out-$1-$2.txt"
done
echo "workdir $W"
