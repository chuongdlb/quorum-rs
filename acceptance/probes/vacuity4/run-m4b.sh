#!/bin/bash
S=/Users/henry/source/quorum-rs-toolchain/scratch/auditor
cd $S/r4-mut
export PATH=$HOME/.cargo/bin:$PATH CARGO_INCREMENTAL=0
CF=crates/istanbul/src/config.rs
cp $CF.orig $CF
python3 - <<'P'
p='crates/istanbul/src/config.rs'; s=open(p).read()
a='''        let mut addr = self.validator_contract;
        self.get_transition_value(Some(block_number), |t| {
            if t.validator_contract_address != Address::default() {'''
assert a in s
s=s.replace(a,'''        let mut addr = self.validator_contract;
        self.get_transition_value(Some(block_number), |t| {
            if t.validator_contract_address != Address::default() && addr == Address::default() {''')
open(p,'w').write(s)
P
echo "== M4b-first-contract-sticks(get_validator_contract_address) net_contract_validators_mixed $(date +%T)"
nice -n 5 cargo test -q -p quorum-istanbul --target-dir $S/target-r4mut --lib -- --exact tests::net_diff::net_contract_validators_mixed --test-threads 1 2>&1 | grep -E "test result|panicked|assert" | head -5
cp $CF.orig $CF
echo done
