#!/bin/bash
# f3audit.sh RUST_IMAGE [GO_IMAGE] : independent audit of F-3 (command grammar), judged by EFFECT, not
# only by exit code and message: each case runs in a fresh container of each image with a prepared
# datadir (/d, initialised from the genesis unless the case says otherwise), then prints the exit code
# and a digest of what is on disk afterwards (which datadir holds chaindata, keystore files, export
# file size, the DataDir / NetworkId that dumpconfig printed). A case passes when Go and Rust give
# the same exit code and the same digest. Cases chosen by the auditor, beyond the chain agent's
# cli_matrix.py: flags after positional arguments, single-dash flags, `=` forms, the same flag before
# and after the command, prompts answered and unanswered (node 2's live line runs removedb first).
RS=${1:?rust image}; GO=${2:-quorumengineering/quorum:24.4}
G=${GENESIS:?set GENESIS to a genesis.json}
# P: prepare (init /d from the genesis); N: none. Each entry: prep|stdin|command
cases=(
  "P|closed|removedb --datadir /d"
  "P|yes|removedb --datadir /d"
  "P|no|removedb --datadir /d"
  "P|yes|removedb --datadir=/d"
  "P|yes|removedb -datadir /d"
  "P|yes|--datadir /e removedb --datadir /d"
  "P|yes|--datadir /d removedb"
  "P|yes|removedb /d"
  "N|closed|init --datadir /d /g.json"
  "N|closed|init -datadir /d /g.json"
  "N|closed|init --datadir=/d /g.json"
  "N|closed|init /g.json --datadir /d"
  "N|closed|--datadir /e init --datadir /d /g.json"
  "N|closed|init --datadir /d --nodiscover /g.json"
  "N|closed|init"
  "N|closed|init --datadir /d /g.json /g.json"
  "P|closed|dumpconfig --datadir /d --networkid 5"
  "P|closed|--networkid 7 dumpconfig --networkid=5"
  "P|closed|dumpconfig -networkid 5"
  "P|closed|dumpconfig --networkid 5 extra"
  "P|closed|dumpconfig extra --networkid 5"
  "P|closed|account new --datadir /d --password /pw"
  "P|closed|account new --password /pw --datadir /d"
  "P|closed|account new --keystore /k --password /pw"
  "P|closed|--datadir /d account new --password /pw"
  "P|closed|account new --datadir /d"
  "P|closed|account list --datadir /d"
  "P|closed|account list --keystore /k"
  "P|closed|export --datadir /d /tmp/x.rlp"
  "P|closed|export --datadir /d /tmp/x.rlp 0 0"
  "P|closed|export /tmp/x.rlp --datadir /d"
  "P|closed|export --datadir /d"
  "P|closed|--datadir /d export /tmp/x.rlp"
  "P|closed|version --help"
)
digest='rc=$?; echo "rc=$rc"; for x in /d /e /root/.ethereum; do [ -d $x/geth/chaindata ] && echo "chaindata:$x:$(find $x/geth -type f | wc -l)"; done; for f in /extra /x; do [ -f $f ] && echo "file:$f:$(grep -c . $f)"; done; for k in /d/keystore /k /root/.ethereum/keystore; do n=$(ls $k 2>/dev/null | wc -l); [ $n -gt 0 ] && echo "keys:$k:$n"; done; [ -f /tmp/x.rlp ] && echo "export:$(wc -c </tmp/x.rlp)"; grep -E "^(DataDir|NetworkId) " /tmp/o.out | sort | tr "\n" " "; echo'
fail=0
for c in "${cases[@]}"; do
  prep=${c%%|*}; rest=${c#*|}; in=${rest%%|*}; cmd=${rest#*|}
  for who in go rs; do
    img=$GO; [ $who = rs ] && img=$RS
    pre=":"; [ $prep = P ] && pre="geth --datadir /d init /g.json >/dev/null 2>&1"
    case $in in closed) feed="</dev/null";; yes) feed="< /yes";; no) feed="< /no";; esac
    out=$(docker run --rm --platform linux/amd64 -e PRIVATE_CONFIG=ignore -v "$G":/g.json:ro --entrypoint sh "$img" -c \
      "printf 'y\ny\ny\n' >/yes; printf 'n\nn\nn\n' >/no; echo secret >/pw; $pre; geth $cmd $feed >/tmp/o.out 2>/tmp/o.err; $digest" 2>&1 | tr '\n' ' ')
    eval "o_$who=\$out"
  done
  ok=PASS; [ "$o_go" != "$o_rs" ] && { ok=FAIL; fail=$((fail + 1)); }
  echo "$ok [$in] geth $cmd"
  echo "     go: $o_go"
  [ $ok = FAIL ] && echo "     rs: $o_rs"
done
echo "F-3 effect audit failures: $fail of ${#cases[@]}"
exit $((fail > 0))
