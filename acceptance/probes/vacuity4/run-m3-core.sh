#!/bin/bash
S=/Users/henry/source/quorum-rs-toolchain/scratch/auditor
cd $S/r4-mut
export PATH=$HOME/.cargo/bin:$PATH CARGO_INCREMENTAL=0
IB=crates/istanbul/src/ibft_core/core.rs
cp $IB.orig $IB
python3 - <<'P'
p='crates/istanbul/src/ibft_core/core.rs'; s=open(p).read()
a='if self.config.get_2f_plus_1_enabled(&seq) || before_ceil_block {'
assert a in s; open(p,'w').write(s.replace(a,'if true || self.config.get_2f_plus_1_enabled(&seq) || before_ceil_block {'))
P
for t in core_lockstep_ibft core_realtime_ibft; do
echo "== M3-always-2F+1 $t $(date +%T)"
nice -n 5 cargo test -q -p quorum-istanbul --target-dir $S/target-r4mut --lib -- --exact tests::core_diff::$t --test-threads 1 2>&1 | grep -E "test result|panicked" | head -3
done
cp $IB.orig $IB
echo done
