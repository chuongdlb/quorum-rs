#!/bin/bash
# vacuity of 649f1f7's mixed scenarios: baseline, then one mutant at a time
S=/Users/henry/source/quorum-rs-toolchain/scratch/auditor
cd $S/r4-mut
export PATH=$HOME/.cargo/bin:$PATH CARGO_INCREMENTAL=0
T="net_contract_validators_mixed net_ceil2nby3_after_fork_stalls_mixed net_ceil2nby3_before_fork_progresses_mixed"
IB=crates/istanbul/src/ibft_core/core.rs; CF=crates/istanbul/src/config.rs
cp $IB $IB.orig; cp $CF $CF.orig
run() {
  name=$1
  for t in $T; do
    echo "== $name $t $(date +%T)"
    nice -n 5 cargo test -q -p quorum-istanbul --target-dir $S/target-r4mut --lib -- --exact tests::net_diff::$t --test-threads 1 2>&1 | grep -E "test result|panicked|assert|SKIPPED|error\[" | head -5
  done
}
run baseline
# M3: Rust always uses 2F+1 (ignores ceil2Nby3Block)
python3 - <<'P'
p='crates/istanbul/src/ibft_core/core.rs'; s=open(p).read()
a='if self.config.get_2f_plus_1_enabled(&seq) || before_ceil_block {'
assert a in s; open(p,'w').write(s.replace(a,'if true || self.config.get_2f_plus_1_enabled(&seq) || before_ceil_block {'))
P
run M3-always-2F+1
cp $IB.orig $IB
# M3b: Rust always uses ceil(2N/3)
python3 - <<'P'
p='crates/istanbul/src/ibft_core/core.rs'; s=open(p).read()
a='if self.config.get_2f_plus_1_enabled(&seq) || before_ceil_block {'
assert a in s; open(p,'w').write(s.replace(a,'if false && (self.config.get_2f_plus_1_enabled(&seq) || before_ceil_block) {'))
P
run M3b-always-ceil
cp $IB.orig $IB
# M4: the first validator contract address sticks (later transitions ignored)
python3 - <<'P'
p='crates/istanbul/src/config.rs'; s=open(p).read()
a='if t.validator_contract_address != Address::default() {'
assert a in s; open(p,'w').write(s.replace(a,'if t.validator_contract_address != Address::default() && new_config.validator_contract == Address::default() {',1))
P
run M4-first-contract-sticks
cp $CF.orig $CF
echo done
