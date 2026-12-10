#!/bin/bash
# Differential: Go evm vs Rust evm on CLI behaviour. Usage: cli_diff.sh GO_EVM RUST_EVM
GO=$1; RS=$2; pass=0; fail=0
die() { echo "cli_diff.sh: $*" >&2; exit 2; }
[ $# -eq 2 ] || die "usage: cli_diff.sh GO_EVM RUST_EVM (got $# arguments)"
[ -x "$GO" ] || die "Go evm binary '$GO' is not executable"
[ -x "$RS" ] || die "Rust evm binary '$RS' is not executable"
W=$(mktemp -d)
printf '6001600101\n' > $W/dis.hex
printf 'push 1\npush 2\nadd\njumpi @end\nend:\nstop\n' > $W/p.easm
printf 'push 1\nbogus +\n' > $W/bad.easm
printf '60' > $W/trunc.hex
printf '6000600055600160005260206000f3' > $W/code.hex
cat > $W/gen.json <<'J'
{"config":{"chainId":1,"homesteadBlock":0,"eip150Block":0,"eip155Block":0,"eip158Block":0,"byzantiumBlock":0,"constantinopleBlock":0,"petersburgBlock":0,"istanbulBlock":0},"alloc":{"0x00000000000000000000000000000000000000aa":{"balance":"0x10","code":"0x60016000f3","storage":{"0x01":"0x02"}}},"gasLimit":"0x1000000","difficulty":"0x1","timestamp":"0x5","number":"0x3"}
J
t() { # name, args...
  name=$1; shift
  (cd $W && $GO "$@" >go.out 2>go.err </dev/null; echo $? >go.rc; $RS "$@" >rs.out 2>rs.err </dev/null; echo $? >rs.rc)
  sed -i.bak -E 's/"time":[0-9]+/"time":T/' $W/go.out $W/rs.out
  ok=1
  for k in out err rc; do cmp -s $W/go.$k $W/rs.$k || { ok=0; echo "DIFF[$k] $name: $*"; diff <(head -c 600 $W/go.$k) <(head -c 600 $W/rs.$k) | head -8; }; done
  if [ $ok = 1 ]; then pass=$((pass+1)); else fail=$((fail+1)); fi
}
t noargs
t help --help
t h -h
t version --version
t v -v
t bogusflag --bogus
t needarg --code
t badgas --gas abc
t badbool --debug=maybe
t cmdbogus bogus
t helpcmd help run
t helpbogus help bogus
t helphelp help help
t helpt8n help t8n
t runhelp run --help
t runbogus run --bogus
t t8nbogus t8n --bogus
t compile_noarg compile
t compile_missing compile /nonexistent
t compile_dir compile .
t compile_ok compile p.easm
t compile_bad compile bad.easm
t disasm_noarg disasm
t disasm_file disasm dis.hex
t disasm_input --input 6001600101 disasm
t disasm_trunc disasm trunc.hex
t disasm_badhex --input 60zz disasm
t disasm_odd --input 600 disasm
t statetest_noarg statetest
t statetest_missing statetest /nonexistent
t run_code --code 6001600101 run
t run_ret --code 600160005260206000f3 run
t run_gas --code 600160005260206000f3 --gas 100 run
t run_oog --code 600160005260206000f3 --gas 5 run
t run_revert --code 60006000fd run
t run_invalid --code fe run
t run_badlen --code 600 run
t run_codefile --codefile code.hex run
t run_codefile_missing --codefile nope.hex run
t run_easm run p.easm
t run_easm_bad run bad.easm
t run_easm_missing run nope.easm
t run_dump --code 6000600055600160005260206000f3 --dump run
t run_dump_sender --sender 0x1111111111111111111111111111111111111111 --receiver 0x2222222222222222222222222222222222222222 --code 600160005500 --dump run
t run_debug --code 6000600055600160005260206000f3 --debug run
t run_debug_nomem --code 6000600055600160005260206000f3 --debug --nomemory --nostack --nostorage run
t run_json --code 6000600055600160005260206000f3 --json run
t run_json_nomem --code 6000600055600160005260206000f3 --json --nomemory --noreturndata run
t run_create --create --code 600160005360016000f3 run
t run_create_dump --create --code 600a600c600039600a6000f3600160005360016000f3 --dump run
t run_input --code 600035600052602060 00f3 --input 00000000000000000000000000000000000000000000000000000000000000ff run
t run_input2 --code 60003560005260206000f3 --input 00000000000000000000000000000000000000000000000000000000000000ff run
t run_price --price 5 --value 7 --code 3a60005234600152604060 00f3 run
t run_price2 --price 5 --value 7 --code 3a600052346001526040600 0f3 run
t run_negprice --price -5 --code 3a60005260206000f3 run
t run_badprice --price 0xzz --code 00 run
t run_prestate --prestate gen.json --receiver 0x00000000000000000000000000000000000000aa --dump run
t run_prestate_nocode --prestate gen.json --code 4360005243600152 --dump run
t run_prestate_missing --prestate nope.json run
t run_prestate_bad --prestate p.easm run
t run_inputfile --inputfile code.hex --code 60003560005260206000f3 run
t run_inputfile_missing --inputfile nope --code 00 run
t run_vmevm --vm.evm foo --code 00 run
t run_stdin --codefile - run
t transition_help transition --help
printf '{"a":1,}' > $W/j1.json; printf '{"a" 1}' > $W/j2.json; printf '[1,2' > $W/j3.json; printf 'nul' > $W/j4.json; printf '{"a":"\x"}' > $W/j5.json; printf '' > $W/j6.json; printf '1.' > $W/j7.json; printf '{} x' > $W/j8.json; printf '{"a":-}' > $W/j9.json
for k in 1 2 3 4 5 6 7 8 9; do t prestate_j$k --prestate j$k.json run; t statetest_j$k statetest j$k.json; done
echo "pass=$pass fail=$fail"
rm -rf $W
[ $fail -eq 0 ] && [ $pass -gt 0 ] || exit 1
