#!/bin/bash
# Differential: Go evm t8n vs Rust evm t8n over cmd/evm/testdata. Usage: t8n_diff.sh GO RS TESTDATA
GO=$1; RS=$2; TD=$3; pass=0; fail=0
die() { echo "t8n_diff.sh: $*" >&2; exit 2; }
[ $# -eq 3 ] || die "usage: t8n_diff.sh GO_EVM RUST_EVM TESTDATA (got $# arguments)"
[ -x "$GO" ] || die "Go evm binary '$GO' is not executable"
[ -x "$RS" ] || die "Rust evm binary '$RS' is not executable"
[ -d "$TD" ] || die "TESTDATA directory '$TD' does not exist"
for d in 1 2 3 4 5 7 8; do
  for f in alloc.json txs.json env.json; do [ -s "$TD/$d/$f" ] || die "missing input $TD/$d/$f"; done
done
run1() { # bin dir args...
  local bin=$1 dir=$2; shift 2
  mkdir -p $dir && (cd $dir && $bin "$@" >stdout 2>stderr </dev/null; echo $? > rc)
  sed -i.bak -E 's/\[[0-9-]+\|[0-9:.]+\]/[T]/' $dir/stderr
  rm -f $dir/*.bak; find $dir -name '*.jsonl' -exec sed -i.bak -E 's/"time":[0-9]+/"time":T/' {} \; ; find $dir -name '*.bak' -delete
}
t() { name=$1; shift
  W=$(mktemp -d); run1 $GO $W/go "$@"; run1 $RS $W/rs "$@"
  if diff -r $W/go $W/rs >$W/d 2>&1; then pass=$((pass+1)); else fail=$((fail+1)); echo "DIFF $name: $*"; head -12 $W/d; fi
  rm -rf $W
}
for d in 1 2 3 4 5 7 8; do
  A="--input.alloc=$TD/$d/alloc.json --input.txs=$TD/$d/txs.json --input.env=$TD/$d/env.json"
  t d$d t8n $A
  t d${d}_stdout t8n $A --output.result=stdout --output.alloc=stdout --output.body=stdout
  t d${d}_stderr t8n $A --output.result=stderr --output.alloc= --output.body=body.rlp
  t d${d}_trace t8n $A --trace
  t d${d}_trace_min t8n $A --trace --trace.nomemory --trace.nostack --trace.noreturndata --output.basedir=out/sub
  t d${d}_reward t8n $A --state.reward=0x80
  t d${d}_reward0 t8n $A --state.reward=0
  t d${d}_berlin t8n $A --state.fork=Berlin
  t d${d}_istanbul t8n $A --state.fork=Istanbul --state.chainid=5
  t d${d}_byz t8n $A --state.fork=Byzantium --output.result=stdout
  t d${d}_frontier t8n $A --state.fork=Frontier --output.result=stdout
  t d${d}_homestead t8n $A --state.fork=Homestead --output.result=stdout
  t d${d}_eip t8n $A --state.fork=Frontier+1344 --output.result=stdout
  t d${d}_badfork t8n $A --state.fork=Nope
  t d${d}_badeip t8n $A --state.fork=Frontier+1346
  t d${d}_quiet t8n $A --verbosity=0
  t d${d}_aliasT transition $A --output.result=stdout
done
A="--input.alloc=$TD/1/alloc.json --input.txs=$TD/1/txs.json --input.env=$TD/1/env.json"
t missing_alloc t8n --input.alloc=nope.json --input.txs=$TD/1/txs.json --input.env=$TD/1/env.json
t missing_env t8n --input.alloc=$TD/1/alloc.json --input.txs=$TD/1/txs.json --input.env=nope.json
t missing_txs t8n --input.alloc=$TD/1/alloc.json --input.txs=nope.json --input.env=$TD/1/env.json
t badjson_alloc t8n --input.alloc=$TD/1/txs.json --input.txs=$TD/1/txs.json --input.env=$TD/1/env.json
t badjson_env t8n --input.alloc=$TD/1/alloc.json --input.txs=$TD/1/txs.json --input.env=$TD/1/alloc.json
t badjson_txs t8n --input.alloc=$TD/1/alloc.json --input.txs=$TD/1/alloc.json --input.env=$TD/1/env.json
t basedir_file t8n $A --output.basedir=/dev/null/x
t out_unwritable t8n $A --output.alloc=/nonexistent/dir/a.json
# stdin chaining
W=$(mktemp -d)
(cd $W; $GO t8n $A --output.alloc=stdout --output.result= 2>/dev/null > a.json; $GO t8n --input.alloc=stdin --input.env=$TD/1/env.json --input.txs=$TD/1/txs.json --output.result=stdout --output.alloc=stdout < a.json > go.out 2>go.err; echo $? > go.rc
 $RS t8n $A --output.alloc=stdout --output.result= 2>/dev/null > b.json; $RS t8n --input.alloc=stdin --input.env=$TD/1/env.json --input.txs=$TD/1/txs.json --output.result=stdout --output.alloc=stdout < b.json > rs.out 2>rs.err; echo $? > rs.rc)
[ -s $W/a.json ] && [ -s $W/b.json ] && [ "$(cat $W/go.rc)" = 0 ] && [ "$(cat $W/rs.rc)" = 0 ] || { fail=$((fail+1)); echo "FAIL chain: the first t8n step produced no output or a stdin run failed"; }
cmp $W/a.json $W/b.json && cmp $W/go.out $W/rs.out && cmp $W/go.rc $W/rs.rc && pass=$((pass+1)) || { fail=$((fail+1)); echo "DIFF chain"; diff $W/go.out $W/rs.out | head; }
# full stdin
python3 - $TD $W <<'PY'
import json,sys
td,w=sys.argv[1:3]
d={"alloc":json.load(open(td+"/1/alloc.json")),"env":json.load(open(td+"/1/env.json")),"txs":json.load(open(td+"/1/txs.json"))}
json.dump(d,open(w+"/all.json","w"))
PY
(cd $W; $GO t8n --input.alloc=stdin --input.env=stdin --input.txs=stdin --output.result=stdout --output.alloc=stdout < all.json > go2.out 2>go2.err; echo $? > go2.rc
 $RS t8n --input.alloc=stdin --input.env=stdin --input.txs=stdin --output.result=stdout --output.alloc=stdout < all.json > rs2.out 2>rs2.err; echo $? > rs2.rc)
[ "$(cat $W/go2.rc)" = 0 ] && [ "$(cat $W/rs2.rc)" = 0 ] || { fail=$((fail+1)); echo "FAIL stdin-all: a stdin run exited non-zero"; }
cmp $W/go2.out $W/rs2.out && cmp $W/go2.rc $W/rs2.rc && pass=$((pass+1)) || { fail=$((fail+1)); echo "DIFF stdin-all"; diff $W/go2.out $W/rs2.out | head; }
rm -rf $W
echo "pass=$pass fail=$fail"
[ $fail -eq 0 ] && [ $pass -gt 0 ] || exit 1
