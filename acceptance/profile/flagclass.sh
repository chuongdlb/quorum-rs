#!/bin/bash
# flagclass.sh RUST_IMAGE [GO_IMAGE] : repeated flags and the `=value` forms, Go against Rust (F-1),
# then the grammar per command and sub-command (F-3, second part of this file).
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

# F-3: the grammar per command and sub-command (urfave/cli v1: a flag is accepted after a command only
# when the command declares it, a flag before the command is global, the one after the command wins,
# an undeclared flag after it is `flag provided but not defined`, exit 1). Each case is a whole command
# line; the exit code and the first line that is not a log line (stderr, else the `Incorrect Usage` line
# of stdout) must be equal. The same cases with the files they need are bin/geth/tests/cli_matrix.py.
cmdcases=(
  "version"
  "version extra"
  "version --datadir /tmp/d"
  "version --nodiscover"
  "--nodiscover version"
  "dumpconfig --networkid 5"
  "--networkid 5 dumpconfig"
  "--networkid 5 dumpconfig --networkid 7"
  "dumpconfig --verbosity 3"
  "--verbosity 3 dumpconfig"
  "dumpconfig --no-such-flag"
  "--no-such-flag dumpconfig"
  "dumpconfig --networkid"
  "account list --datadir /tmp/d"
  "account list --datadir /tmp/d --keystore /tmp/k"
  "account list --lightkdf"
  "account list --password /tmp/pw"
  "account new --lightkdf --password /nonexistent"
  "account new --networkid 5"
  "account --datadir /tmp/d list"
  "account foo"
  "account"
  "account import --datadir /tmp/d"
  "account import /nonexistent"
  "init --datadir /tmp/d"
  "init --nodiscover /nonexistent.json"
  "init /nonexistent.json --datadir /tmp/d"
  "init /nonexistent.json --datadir /tmp/d extra --lightkdf"
  "removedb --datadir /tmp/d"
  "removedb --nodiscover"
  "removedb --datadir"
  "removedb extra"
  "export --datadir /tmp/d /tmp/o"
  "export --datadir /tmp/d --nodiscover /tmp/o"
  "export /tmp/o --datadir /tmp/d 1 3"
  "export --datadir /tmp/d /tmp/o -1 3"
  "import --datadir /tmp/d /tmp/none"
  "import --datadir /tmp/d --cache 256 /tmp/none"
  "import --datadir /tmp/d /tmp/none --cache 256"
  "import --lightkdf /tmp/none"
  "import --datadir /tmp/d --syncmode full --gcmode archive --txlookuplimit 0 /tmp/none"
  "import --metrics --metrics.expensive /tmp/none"
  "import --networkid 5 /tmp/none"
  "foo"
  "--datadir"
)
cfail=0
for c in "${cmdcases[@]}"; do
  for who in go rs; do
    img=$GO; [ $who = rs ] && img=$RS
    out=$(docker run --rm -i --entrypoint sh "$img" -c "geth $c </dev/null >/tmp/o.out 2>/tmp/o.err; echo "rc=\$?"; sed -E 's/\[[0-9|:.-]+\]/[T]/' /tmp/o.err | grep -vE '^(INFO|WARN|DEBUG|TRACE|ERROR) ' | head -1; grep -m1 'Incorrect Usage' /tmp/o.out")
    eval "rc_$who=\$(echo "\$out" | grep -o '^rc=[0-9]*' | head -1)"
    eval "ln_$who=\$(echo "\$out" | grep -v '^rc=' | tr '\n' '|' | cut -c1-120)"
  done
  ok=PASS
  [ "$rc_go" != "$rc_rs" ] && ok=FAIL
  [ "$ln_go" != "$ln_rs" ] && ok=FAIL
  [ $ok = FAIL ] && cfail=$((cfail + 1))
  echo "$ok [geth $c] go:$rc_go rs:$rc_rs"
  [ $ok = FAIL ] && { echo "     go: $ln_go"; echo "     rs: $ln_rs"; }
done
echo "command grammar failures: $cfail of ${#cmdcases[@]}"
exit $((fail + cfail > 0))
