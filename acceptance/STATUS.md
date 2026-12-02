# Acceptance status

One row per inventory item of `CRITERIA.md`. Columns:

- **Ported**: `no` / `partial` / `yes`. `partial (unverified)` means code for the unit exists in
  `crates/` but no acceptance check has been run on it by the auditor.
- **Check**: the CRITERIA.md check id that decides "works the same".
- **Evidence**: exact command, candidate commit, result file and outcome, filled in by the
  auditor only after re-running the command (CRITERIA 0.6). A row is `yes` only with evidence.

Audit 1 (2026-12-02, `AUDIT-1.md`) re-ran checks at quorum-rs commit `38f3ffc`; rows with evidence say so. Crate snapshot refreshed 2026-12-02 at quorum-rs commit `1b84412`: crates present are `common`, `rlp`,
`rlp-derive`, `crypto`, `params`, `types`, `ethdb`, `trie`, `vm`, `state`, `snapshot`, `core`
(state transition, genesis, private-state hooks; no blockchain/txpool), `consensus` (ethash),
`clique`, `rpc` (server/transports only), `p2p` (incl. discover, dnsdisc, enode/enr, nat,
permission), `private` (Tessera/Constellation clients), `accounts` (keystore, abi, usbwallet,
scwallet, external), `multitenancy`, `tests` (fixture runners); `bin/` holds `evm` and
`rlpdump`. There is no `geth` binary, so every C-COMPAT row and every node workload
(W3–W6) cannot run yet. Worker-reported results do not count (CRITERIA 0.6); only rows with an Evidence entry were re-run by the auditor.

## Function

### Fixtures and unit vectors

| Item | Ported | Check | Evidence |
|---|---|---|---|
| TestState (GeneralStateTests + Legacy, trie+snap; Go: 70,328 pass / 2 skip) | partial (unverified; `crates/tests`, `crates/state`, `crates/snapshot`) | F-FIX-1, F-FIX-2 | |
| TestBlockchain (Go: 3,404 / 5) | no | F-FIX-1 | FAIL: all 3,409 ids absent (auditor re-run at quorum-rs `38f3ffc`, AUDIT-1 §5: `fixtures --suite all`, `tools/compare_fixture_outcomes.py`) |
| TestTransaction (Go: 93 / 18) | yes (F-FIX-1) | F-FIX-1 | PASS: 93 pass + 18 skip identical to Go (auditor re-run at quorum-rs `38f3ffc`, AUDIT-1 §5: `fixtures --suite all`, `tools/compare_fixture_outcomes.py`) |
| TestVM (Go: 609 / 0) | yes (F-FIX-1) | F-FIX-1 | PASS: 609 identical (auditor re-run at quorum-rs `38f3ffc`, AUDIT-1 §5: `fixtures --suite all`, `tools/compare_fixture_outcomes.py`) |
| TestDifficulty (Go: 17,882 / 279) | yes (F-FIX-1) | F-FIX-1 | PASS: 17,882 pass + 279 skip identical (auditor re-run at quorum-rs `38f3ffc`, AUDIT-1 §5: `fixtures --suite all`, `tools/compare_fixture_outcomes.py`) |
| TestRLP (Go: 55) + TestMatcherWhitelist (26 / 2) | yes (F-FIX-1) | F-FIX-1 | PASS: 55 and 26 + 2 identical (auditor re-run at quorum-rs `38f3ffc`, AUDIT-1 §5: `fixtures --suite all`, `tools/compare_fixture_outcomes.py`) |
| Go unit vectors: common/* | partial (unverified) | F-UNIT | |
| Go unit vectors: rlp | partial (unverified) | F-UNIT | |
| Go unit vectors: crypto/* (secp256k1, ecies, blake2b, bn256, bls12381, signify) | partial (unverified) | F-UNIT | |
| Go unit vectors: params | partial (unverified) | F-UNIT | |
| Go unit vectors: core/types | partial (unverified) | F-UNIT | |
| Go unit vectors: ethdb, core/rawdb | partial (unverified) | F-UNIT | |
| Go unit vectors: trie | partial (unverified; incomplete crate) | F-UNIT | |
| Go unit vectors: core/vm, core/vm/runtime | partial (unverified) | F-UNIT | |
| Go unit vectors: core/state, core/state/snapshot, core (blockchain, txpool, genesis, state_processor), all other packages | partial (unverified; state, snapshot, genesis and state transition exist; blockchain/txpool do not) | F-UNIT | |

### Differential primitives

| Item | Ported | Check | Evidence |
|---|---|---|---|
| rlp | partial | F-DIFF-rlp | FAIL (AUDIT-1 W-1, D-1, probe `probes/rlp-typed`, 295,299 typed inputs from D4/D5/D6/D10 + mutations): a list whose last tx/receipt element has too few fields is silently truncated (Go rejects); 29,180 error texts differ |
| hexutil / JSON | partial (unverified) | F-DIFF-hex | |
| keccak, secp256k1, ecies, blake2b F, bn256, bls12-381, ripemd/sha256/modexp precompiles | partial (unverified) | F-DIFF-crypto | |
| tx/receipt/header/block/bloom encodings incl. Quorum private + PMT | partial | F-DIFF-types | FAIL (W-1, D-1). Real Go data: all 173,811 accepted inputs re-encode and hash identically; header/body/receipt/tx JSON of every block of D1–D10 identical (P-1). PMT not covered (no PMT in the corpus) |
| trie roots, proofs, stack trie, iterator | partial | F-DIFF-trie | partial PASS (AUDIT-1 P-3, `probes/trie-walk`): NodeIterator, LeafProof, Prove/VerifyProof (incl. absence) identical on the real state of D2, D4, D7 (head + blocks 1/50/120) and D10 (72,545 nodes); missing-node error identical. Stack trie and commit node sets not probed |
| state transition incl. private state / MPS / revert reason | partial (unverified; `crates/core`) | F-DIFF-state | |
| genesis (all fixture genesis files) | partial (unverified; `crates/core/genesis.rs`) | F-DIFF-genesis | |
| consensus seal/extra/proposer encodings | partial (unverified; istanbul/qbft extra in `crates/types`) | F-DIFF-consensus | |

### Command-line tools

| Item | Ported | Check | Evidence |
|---|---|---|---|
| geth: 44 command paths, 208 global flags | no | F-CLI-1, F-CLI-2, F-CLI-3 | |
| geth console / attach / js | no | F-CLI-4 | |
| evm: compile, disasm, run, statetest, transition (t8n) | partial | F-CLI-1, F-CLI-3 | not the full F-CLI check. Worker differentials re-run with real arguments at `38f3ffc` (AUDIT-1 V-1b): `bin/evm/cli_diff.sh` 83/83, `t8n_diff.sh` 129/129 identical to Go evm; precompile edge cases via `evm --json run` 231/231 identical (`probes/precompiles/run.py`). The scripts themselves pass with no arguments and always exit 0 (V-1) |
| clef: init, attest, setpw, delpw, newaccount, gendoc + account_* API + rules | no | F-CLI-1, F-CLI-3, F-CLI-4 | |
| abigen | no | F-CLI-1, F-CLI-3 | |
| puppeth | no | F-CLI-4 | |
| faucet | no | F-CLI-1 + scripted session | |
| devp2p (30 command paths) | no | F-CLI-1, F-CLI-3, F-P2P-2 | |
| p2psim + p2p/simulations REST | no | F-CLI-1 + scripted session | |
| checkpoint-admin | no | F-CLI-1 + local-chain session | |
| ethkey | no | F-CLI-1, F-CLI-3 | |
| rlpdump | partial (unverified; `bin/rlpdump`) | F-CLI-1, F-CLI-3 | |
| bootnode | no | F-CLI-1, F-CLI-3, F-P2P-2 | |
| abidump | no | F-CLI-1, F-CLI-3 | |
| mobile bindings (gomobile) | no | owner decision (CRITERIA §4) | |

### JSON-RPC (per namespace; F-RPC-1 surface + F-RPC-2 replay)

| Namespace (methods) | Ported | Check | Evidence |
|---|---|---|---|
| eth (65 + ethash 4) incl. Quorum privacy methods, subscriptions | no | F-RPC-1, F-RPC-2 | |
| net (3) | no | F-RPC-1, F-RPC-2 | |
| web3 (2) | no | F-RPC-1, F-RPC-2 | |
| debug (48) incl. tracers | no | F-RPC-1, F-RPC-2 | |
| admin (18 + plugin 1) | no | F-RPC-1, F-RPC-2 | |
| miner (6) | no | F-RPC-1, F-RPC-2 | |
| personal (15) | no | F-RPC-1, F-RPC-2 | |
| txpool (3) | no | F-RPC-1, F-RPC-2 | |
| istanbul (12) | no | F-RPC-1, F-RPC-2 | |
| clique (8) | no | F-RPC-1, F-RPC-2 | |
| raft (8) | no | F-RPC-1, F-RPC-2 | |
| quorumExtension (6) | no | F-RPC-1, F-QUORUM | |
| quorumPermission (25) | no | F-RPC-1, F-QUORUM | |
| qlight (3) + qlight proxy variants | no | F-RPC-1, F-QUORUM | |
| les (11), vflux (4), les-client eth (4) | no | F-RPC-1, F-P2P-3 | |
| consensus / catalyst (4) | no | F-RPC-1 | |
| plugin@account (2), plugin@helloworld (1) | no | not testable here (plugins) | |
| account (clef, 8) | no | F-RPC-1, F-CLI-4 | |
| rpc_modules | no | F-RPC-1 | |
| GraphQL | no | F-RPC-3 | |
| HTTP / WS / IPC transports, batch, CORS/vhosts | partial (unverified; `crates/rpc`) | F-RPC-2 | |

### Consensus, networking, storage

| Item | Ported | Check | Evidence |
|---|---|---|---|
| ethash | partial (unverified; `crates/consensus/ethash`) | F-CONS (ethash) | |
| clique | partial | F-CONS (clique), W4 | not F-CONS. `go_clique_datadir` re-run on D1 at `38f3ffc` (AUDIT-1 V-4): all 100,150 Go headers verified, the 98 rebuilt `clique-` snapshots byte-identical to Go's |
| IBFT | no | F-CONS (IBFT) | |
| QBFT incl. transitions, validator contract, block reward | no | F-CONS (QBFT) | |
| raft incl. membership, WAL/snapshot | no | F-CONS (raft) | |
| RLPx v5 + eth/65, eth/66 | partial (unverified; RLPx in `crates/p2p`, no eth protocol) | F-P2P-1, F-P2P-3 | |
| snap/1 | no | F-P2P-3 | |
| les/2,3,4 | no | F-P2P-3 | |
| istanbul/64,99,100 | no | F-P2P-3 | |
| qlight/65 | no | F-P2P-3 | |
| discovery v4 | partial (unverified; `crates/p2p/discover`) | F-P2P-2 | |
| discovery v5 | partial (unverified; `crates/p2p/discover`) | F-P2P-2 | |
| DNS discovery | partial (unverified; `crates/p2p/dnsdisc`) | F-P2P-4 | |
| NAT (none/extip; upnp/pmp) | partial (unverified; `crates/p2p/nat`) | extip only; upnp/pmp not testable here | |
| permissioned-nodes / disallowed-nodes enforcement | partial (unverified; `crates/p2p/permission.rs`) | F-QUORUM (permissioning) | |
| LevelDB schema (core/rawdb) | partial | F-DISK-1 | F-DISK-1 not runnable (no Rust geth). Read direction only: every key of D1–D10/D9b read and decoded identically to Go (AUDIT-1 P-1, `probes/rawdb-sweep`) |
| freezer / ancient | partial | F-DISK-1 (100k-block chain) | F-DISK-1 not runnable. Read direction only: all 100,150 canonical blocks of D1 (10,122 frozen) read identically to Go (P-1) |
| snapshot journal, trie cache | partial (unverified; `crates/snapshot`) | F-DISK-1 | |
| keystore v3 | partial (unverified; `crates/accounts/keystore`) | F-DISK-2 | |
| nodekey, static/trusted/permissioned/disallowed-nodes JSON | partial (unverified; `crates/p2p/datadir.rs`) | F-DISK-1 | |
| TOML config | no | F-DISK-3 | |
| raft WAL/snap + quorum-raft-state | no | F-CONS (raft) | |

### Quorum features and other subsystems

| Item | Ported | Check | Evidence |
|---|---|---|---|
| Private tx via Tessera HTTP + unix socket, Constellation, PRIVATE_CONFIG=ignore | partial (unverified; `crates/private`) | F-QUORUM (mock PTM) | |
| Privacy enhancements (PSV/PP) | no | F-QUORUM | |
| Privacy marker transactions | no | F-QUORUM | |
| Multiple private states, mpsdbupgrade | no | F-QUORUM | |
| Permissioning v1 / v2 | no | F-QUORUM | |
| Contract extension | no | F-QUORUM | |
| Plugins (gRPC) | no | not testable here | |
| Multitenancy / OAuth | partial (unverified; `crates/multitenancy`; not testable here) | not testable here | |
| qlight client/server | no | F-QUORUM, F-P2P-3 | |
| Revert reasons | no | F-QUORUM, F-RPC-2 | |
| transitions (IBFT->QBFT etc.), enableGasPriceBlock, maxCodeSizeConfig, isQuorum tx rules | partial (unverified; config parsing in `crates/params`) | F-QUORUM | |
| ethstats client | no | F-NODE (mock server) | |
| metrics / pprof | no | F-NODE | |
| txpool, miner, gas price oracle, downloader (full/fast/snap/light) | no | F-NODE, F-P2P-3 | |
| account backends: keystore, external signer; USB/smartcard | partial (unverified; `crates/accounts`; USB/smartcard not testable here) | F-NODE; USB/smartcard not testable here | |

## Backward compatibility with Go-produced data (CRITERIA §2; `compat/check.py`)

Harness controls (2026-12-02): Go oracle as candidate PASSES all 11 datadirs
(`compat/controls/go-oracle-as-candidate.summary.json`); `bench/stub` and
`compat/mutants/fresh-db` FAIL (`compat/controls/stub.summary.json`, `fresh-db.summary.json`;
`no-ptm-D5.json`: fails at node start). Rust: no `geth` binary yet, so every row is `no`.
Footprint harness controls: `bench/controls/bench-controls.json` (stub / stub-constant FAIL
W1, W2a, W2b on the digest; Go vs Go on W2a FAILS the 0.5 rule; node workloads W3–W6 not yet
run against a stub).

Read-side probes on fresh copies of all 11 archives (AUDIT-1 P-1/P-2/P-3, quorum-rs `38f3ffc`,
library level, not C-COMPAT):
- every LevelDB key and every canonical block (freezer included) is decoded identically to Go;
- the public and private states of D5 and the per-PSI states of D6 dump identically;
- trie walks and proofs are identical.

The rows stay `no` until a Rust `geth` passes `compat/check.py`.

| Datadir | Ported | Check | Evidence |
|---|---|---|---|
| D1-clique-freezer | no | C-COMPAT A–E | |
| D2-qbft-full-snap | no | C-COMPAT A–E | |
| D3-ibft | no | C-COMPAT A–E | |
| D4-raft | no | C-COMPAT A–E (needs approval for the 0.0.0.0 raft bind) | |
| D5-private-pe | no | C-COMPAT A–E | |
| D6-mps | no | C-COMPAT A–E | |
| D7-qbft-archive | no | C-COMPAT A–E | |
| D8-qbft-nosnap | no | C-COMPAT A–E | |
| D9-qbft-unclean | no | C-COMPAT A–E | |
| D9b-qbft-unclean-snap | no | C-COMPAT A–E | |
| D10-keystore-txjournal | no | C-COMPAT A–E | |

## Footprint (CRITERIA §3; decided only from interleaved runs, `bench/compare.py`)

| Workload | Candidate runs? | CPU verdict | RSS verdict | Evidence |
|---|---|---|---|---|
| W1 evm statetest (181 files) | no | | | |
| W2a evm run CPU loop | no | | | |
| W2b evm run 256 MiB memory | no | | | |
| W3-clique idle 120 s | no | | | |
| W3-ibft idle 120 s | no | | | |
| W3-qbft idle 120 s | no | | | |
| W3-raft idle 120 s | no | | | |
| W4 geth import 3,000 blocks / 12,003 txs | no | | | |
| W5 single QBFT node, 6,000 txs @ 50/s + reads | no | | | |
| W6-qbft 4 validators | no | | | |
| W6-raft 4 nodes | no | | | |
