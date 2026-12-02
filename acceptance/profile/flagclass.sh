#!/bin/bash
# flagclass.sh RUST_IMAGE [GO_IMAGE] : repeated flags and the `=value` forms, Go against Rust (F-1).
# Each case runs `geth <flags> dumpconfig` (no node is started) and compares the exit code and the
# config lines the flags set. Lifetime is not compared: the Rust dumpconfig omits the duration fields
# of [Eth.TxPool] (Locals, Rejournal, Lifetime; F-2), although --txpool.lifetime is applied. A case passes when both exit codes are equal and, when both succeed, the
# selected config lines are equal.
RS=${1:?rust image}; GO=${2:-quorumengineering/quorum:24.4}
cases=(
  "--allow-insecure-unlock --allow-insecure-unlock"
  "--mine --mine"
  "--nodiscover --nodiscover"
  "--nodiscover=false"
  "--mine=false"
  "--allow-insecure-unlock=false"
  "--networkid 5 --networkid 7"
  "--verbosity 3 --verbosity 4"
  "--http --http.port 8545 --http.port 8547"
  "--http.api eth --http.api admin,eth"
  "--txpool.lifetime 0h10m0s"
  "--txpool.lifetime 1h --txpool.lifetime 0h10m0s"
  "--miner.gasprice 0 --miner.gasprice 0"
  "--no-such-flag"
  "--networkid"
  "--networkid abc"
)
keys='NetworkId|NoDiscovery|InsecureUnlockAllowed|HTTPPort|HTTPModules|GasPrice|^\[Eth\.Miner\]|Etherbase|ListenAddr'
fail=0
for c in "${cases[@]}"; do
  for who in go rs; do
    img=$GO; [ $who = rs ] && img=$RS
    out=$(docker run --rm --entrypoint sh "$img" -c "geth --datadir /tmp/d $c dumpconfig 2>&1; echo \"rc=\$?\"")
    eval "rc_$who=\$(echo \"\$out\" | grep -o 'rc=[0-9]*' | tail -1)"
    eval "cfg_$who=\$(echo \"\$out\" | grep -E '$keys' | sort | tr -s ' ' | tr '\n' ';')"
    eval "err_$who=\$(echo \"\$out\" | grep -v '^rc=' | grep -iE 'error|fatal|incorrect|not defined|invalid' | head -1 | cut -c1-90)"
  done
  ok=PASS
  [ "$rc_go" != "$rc_rs" ] && ok=FAIL
  [ "$rc_go" = rc=0 ] && [ "$rc_rs" = rc=0 ] && [ "$cfg_go" != "$cfg_rs" ] && ok=FAIL
  [ $ok = FAIL ] && fail=$((fail + 1))
  echo "$ok [$c] go:$rc_go rs:$rc_rs"
  [ "$rc_go" = rc=0 ] || echo "     go err: $err_go"
  [ "$rc_rs" = rc=0 ] || echo "     rs err: $err_rs"
  [ "$cfg_go" != "$cfg_rs" ] && { echo "     go cfg: $cfg_go"; echo "     rs cfg: $cfg_rs"; }
done
echo "failures: $fail of ${#cases[@]}"
exit $((fail > 0))
