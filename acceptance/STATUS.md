# Acceptance status

One row per inventory item of `CRITERIA.md`. Columns:

- **Ported**: `no` / `partial` / `yes`. `partial (unverified)` means code for the unit exists in
  `crates/` but no acceptance check has been run on it by the auditor.
- **Check**: the CRITERIA.md check id that decides "works the same".
- **Evidence**: exact command, candidate commit, result file and outcome, filled in by the
  auditor only after re-running the command (CRITERIA 0.6). A row is `yes` only with evidence.

Audit 1 (2026-12-02, `AUDIT-1.md`) re-ran checks at quorum-rs commit `38f3ffc`; audit 2 (2026-12-02, `AUDIT-2.md`) at `c7f2fd7` (core blockchain/txpool, consensus, clique, istanbul, eth, snapshot); rows with evidence say which. Crate snapshot refreshed 2026-12-02 at quorum-rs commit `1b84412`: crates present are `common`, `rlp`,
`rlp-derive`, `crypto`, `params`, `types`, `ethdb`, `trie`, `vm`, `state`, `snapshot`, `core`
(state transition, genesis, private-state hooks; no blockchain/txpool), `consensus` (ethash),
`clique`, `rpc` (server/transports only), `p2p` (incl. discover, dnsdisc, enode/enr, nat,
permission), `private` (Tessera/Constellation clients), `accounts` (keystore, abi, usbwallet,
scwallet, external), `multitenancy`, `tests` (fixture runners); `bin/` holds `evm` and
`rlpdump`. There is no `geth` binary, so every C-COMPAT row and every node workload
(W3–W6) cannot run yet. Worker-reported results do not count (CRITERIA 0.6); only rows with an Evidence entry were re-run by the auditor.

## Deploy readiness (owner's Kubernetes cluster; kept current by the auditor)

Asked for by the owner through the Lead on 2026-12-02. A **consensus** row is READY at a named
commit only when, on the Linux image built from a clean checkout of that commit with `--locked`
(`k8s/build-images.sh`):

1. **Compat**: `compat/check.py` passes, inside Linux containers, on that consensus's data directories.
2. **Interop**: the mixed Go/Rust interop row passes in both arrangements, run inside Linux containers (Linux Go reference binary against the Linux Rust image binary, `kbench-compat` runner).
3. **Findings**: no open wrong-behaviour finding touches the consensus.
4. **Mixed network**: the test-network manifests start a mixed network of that consensus locally and blocks are equal on all nodes. Here that is compose with the same images: driver `K-MIX-<engine>`, 2 Go + 2 Rust validators, both arrangements, with equal block hashes and functional digest on every node.
5. **Restart and rollback**:
   - a Rust node stopped and restarted keeps its data: compat phase C2, and the K-MIX restart of a Rust validator mid-run;
   - a Rust node takes over a Go node's volume: compat phases B/C;
   - a Go node takes over a Rust node's volume: compat phases D/E.

A **feature** row is READY when the feature is wired and its interop row passes (both arrangements where the row has two).

Columns 1–5 give the latest evidence. "mac" means run natively on macOS, which does not satisfy the Linux condition.

| row | data dirs / row | 1 compat (Linux) | 2 interop both ways (Linux) | 3 open findings | 4 mixed net | 5 restart/rollback | status |
|---|---|---|---|---|---|---|---|
| **Owner's network profile** (first to drive to READY) | owner genesis shape (QBFT from block 0, period 10 / empty 60, epoch 30000), 4 validators + 1 mining follower, his live start line (31 flags; node 2 runs `geth removedb` first), `quorumengineering/quorum:24.4`, limits 1 CPU / 2 GiB, topology 3-4-4-4-3 / `profile/rehearse.py stage1` | **stage 1 (validator-1 swap) PASS, 44/44 checks, 2026-12-03, run prof-s2** on `quorum-rs:0373415` (image sha256:146cc2bd…, built with the root `Dockerfile`; load1 1.8–10.8 at the checks). Covered: never-restarted and production state (all Go restarted once, string-order rotation); Go→Rust, Rust→Go after sealing, Go→Rust again, Rust→Go after following; every stop clean (exit 0, Go and Rust both start at the head they stopped at, no 'Head state missing'); Rust own turns 6/6 at round 0 = Go control; rotation identical to the control; block intervals equal to Go's for each kind, including the first own block after a catch-up (Go 61, Rust 61); Prometheus scrape every 15 s, 40/40 OK; four SIGKILLs rejoined (outage no worse than the Go kill control); removedb line same as Go; final agreement. Earlier FAILs (prof-s1) were check errors, re-judged offline (AUDIT-5 §G). Defects found on the way: F-3/F-5 (CLI, fixed), F-4 (image shell: SIGTERM never reached geth, fixed in the Dockerfile) <br>**Rolling replacement of all 5 nodes plus all-Rust operations PASS (raw 53/59, re-judged), 2026-12-04, run prof-roll; short-epoch stage not run** on the same image: production state; v1, node 2 (follower, removedb line as Go), v3, v4, v5 replaced one at a time. Every step passed clean stop/start, catch-up, peers, quorum margin while down, no wedge and agreement. All-Rust: string rotation, clean restart, SIGKILL rejoin, rollback of one node to Go on Rust data and back, scrape every 15 s, final agreement. Raw 53/59: 4 timestamp FAILs were check errors (Go itself lands txs blocks anywhere in [10, 60], e.g. 25 s in this run). The v4 lost turn (206, round 1) is Go behaviour: a stale 50 s empty-block timer, reproduced 2/2 on Go and 2/2 on Rust (prof-w4). The harness crash under foreign load was re-run. **W-4 cold starts (prof-w4, prof-w4go, quiet): Rust = Go**: mesh 36.5–37.6 s vs 36.3–36.7 s, first block 54.4–56.6 s vs 55.4–56.7 s; round>0 in the first 3 blocks Rust 0/3 reps, Go 1/3 (AUDIT-5 §H) | | W-4 fix 469b510 to re-judge | | | not yet READY: short-epoch stage and chart-line variant not run; no short-epoch/checkpoint crossing; one run per stage. Stage 1 runs on local Docker volumes; the CIFS row covers the mount |
| **Data directory on the owner's mount options (CIFS, no `nobrl`)** | production: inline CSI Azure Files, `file_mode=0777 dir_mode=0777 actimeo=30 mfsymlinks nosharesock`, no uid/gid, no `nobrl` / the EVM agent's Samba rig (SMB 3.1.1, `strict locking`, `posix locking`) | **fixed at ae9fc0a, audited 2026-12-02 (AUDIT-5 §D)**: the pre-fix image (25bea79) cannot `geth init` on the mount (`chaindata/LOCK: Permission denied`), Go 24.4 can; `quorum-rs:c2d8513` (contains ae9fc0a) inits and starts. Real release binaries, node on a datadir, a second node started on it: refused in all 8 cases (Go/Rust both ways, Rust/Rust, Go/Go; same mount and a second mount, verified as a separate superblock and SMB session) and started at once after SIGKILL of the holder. The LevelDB and freezer locks behind the node lock rest on the EVM agent's probes; its mutant fails on this mount for the stated reason (LevelDB `LOCK: Permission denied`, freezer unaffected) and passes with `nobrl` | | none open | | | storage side cleared; the node itself on a CIFS volume is covered by stage 1 only on local volumes |
| Clique | D1 / I-CLIQUE | PASS D1 at f6a92aa | mac PASS both at c9ce3cd; Linux pending | none known | pending | D1 C2/D/E PASS (Linux, f6a92aa) | not yet: Linux rows, K-MIX |
| IBFT | D3 / I-IBFT | pending | mac PASS both at c9ce3cd; Linux pending | none known | pending | pending | not yet |
| QBFT (block-header validators) | D2, D7, D8, D9, D9b / I-QBFT | pending | mac PASS both at 70119e5; Linux pending | W-4 class (QBFT from block 1, Rust as first proposers) open | pending | pending | not yet |
| QBFT, validators from contract | / I-QBFT-CONTRACT | n/a (no datadir) | W-4 open: swapped arrangement fails | W-4 | pending | pending | not ready: W-4 |
| QBFT from block 1, Rust as first proposers | / I-QBFT-B1 | | mac at ff2a4ac (before the W-4 fix): go A / rust B PASS earlier at c9ce3cd; rust A / go B **FAIL**: 13 blocks in 600 s, 6,000 txs in 10 blocks (load 17–50) | **W-4 open** for Rust-majority cold starts: 469b510 does not close it (storage agent, build 4f58a30: 2 of 5 all-Rust cold starts of a 5-node QBFT network lost the first proposal, static peers meshed only after a 30 s redial, block 1 after a round change at 95 s; 0 of 4 Go-only, 0 of 9 mixed). To judge with the chain agent's cold-start distributions and the auditor's I-QBFT-B1 swapped runs | | | not yet |
| Raft | D4 / I-RAFT | mac PASS D4 at ff2a4ac (raft wired at ae75a39); Linux pending | mac PASS both at ff2a4ac (22:06, load 15–41; ctl-I-RAFT PASS); Linux pending | none open from the auditor (the chain agent's I-RAFT failures did not reproduce at ff2a4ac) | n/a until a raft K-MIX exists | pending | not yet: Linux, mixed net |
| Private transactions (Tessera) | D5 / I-PRIV | PASS D5 at f6a92aa | mac PASS both at c9ce3cd (L-1 fixed) | none known | | | feature: Linux row pending |
| Multiple private states | D6 / I-MPS | PASS D6 at f6a92aa | mac PASS both at c9ce3cd | none known | | | feature: Linux row pending |
| Permissioning | / permission_matrix (v2) | | mac PASS all 4 pairings + Go-Go control at ad23d04 (12/12 each; tx enforcement, operation answers and peers after deactivation identical to the control: AUDIT-5 §I.1) | none known | | | feature PASS (v2, QBFT); not covered: v1, raft, file-only lists, restart with populated contracts |
| Contract extension | / ext_run (not in repo; copy in scratch/auditor/wire) | | mac PASS go-go, go-rust, rust-go, rust-rust at ad23d04 (8/8 each; AUDIT-5 §I.2) | none known; the committed geth test is registration only | | | feature PASS (create, extend, approve, share, recipient transacts); not covered: cancel, reject, MPS, PSV, PMT |
| qlight | / I-QLIGHT | | mac at ad23d04: Go server + Rust client PASS 11/11 (private state equal at every height), Go-Go control PASS; Rust server + Go client FAIL | **F-6**: `[Node.QP2P]` of the config file ignored (bin/geth/src/config.rs:1049, no QP2P), the server listens on :30305 on all interfaces (AUDIT-5 §I.3) | | | client PASS; server: F-6 in the config-file form, its function not judged (the flag form binds all interfaces); not covered: TLS, external token management, MPS |
| Snap sync (Rust as syncer) | / I-SYNC-SNAP | | mac PASS at ad23d04: Go→Rust syncer, Rust→Go syncer, Go→Go control; Rust syncer runs the snap/1 path (same cycle and account-task counts as Go) and Go `snapshot verify-state` passes on its datadir (AUDIT-5 §I.4) | none known (ff2a4ac refusal is gone) | | | PASS; not covered: resume after stop, several peers, pivot move, large state |
| Fast sync (Rust as syncer) | / I-SYNC-FAST | | mac PASS at ff2a4ac (96 s; Go/Go control 185 s); the c9ce3cd stall did not recur | none | | | feature: Linux row pending |

## Function

### Fixtures and unit vectors

| Item | Ported | Check | Evidence |
|---|---|---|---|
| TestState (GeneralStateTests + Legacy, trie+snap; Go: 70,328 pass / 2 skip) | partial | F-FIX-1, F-FIX-2 | F-FIX-1 FAIL: `/trie` 35,164 pass + 2 skip identical, `/snap` 35,164 reported skip (= FAIL per §1.1). F-FIX-2 PASS: 360 files compared, 13,590 (root, trace) pairs identical to Go, 21 files truncated at 200 MB on both sides, stub control fails (AUDIT-1 §5, `38f3ffc`) |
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
| Go unit vectors: core/state, core/state/snapshot, core (blockchain, txpool, genesis, state_processor), all other packages | partial | F-UNIT | At `c7f2fd7` (AUDIT-2 §1, §2): `cargo test` state 51, core 54, consensus 25, clique 9, istanbul 58, snapshot 59 pass, 0 ignored. eth: 2 pass, 2 FAIL because the external Go oracle `gobin/ethvec` was rebuilt after `c7f2fd7` (T-1). Not ported at `c7f2fd7`: 270 of 305 Go `core` tests (blockchain, sethead, repair, tx_pool, validator, processor, headerchain, mps) and 16 of 60 istanbul tests (U-1). Later commits port most of them; those commits are not audited |

### Differential primitives

| Item | Ported | Check | Evidence |
|---|---|---|---|
| rlp | partial | F-DIFF-rlp | At `4d5cc26`: no accept/reject disagreement with Go on the 295,299-input corpus apart from the 25 declared >256-bit cases, and the W-1 vectors agree (AUDIT-1 W-1 re-check). Still partial: F-DIFF-rlp is more than this corpus. At `38f3ffc`: FAIL (AUDIT-1 W-1, `probes/rlp-typed`, 295,299 typed inputs from D4/D5/D6/D10 + mutations): a list whose last element (tx, header, log, access tuple, stored receipt) has too few fields is silently truncated where Go rejects. Error wording differs (D-1), node level and not counted |
| hexutil / JSON | partial (unverified) | F-DIFF-hex | |
| keccak, secp256k1, ecies, blake2b F, bn256, bls12-381, ripemd/sha256/modexp precompiles | partial (unverified) | F-DIFF-crypto | |
| tx/receipt/header/block/bloom encodings incl. Quorum private + PMT | partial | F-DIFF-types | `38f3ffc` FAIL (W-1); W-1 fixed and re-checked at `4d5cc26`. Real Go data: all 173,811 accepted inputs re-encode and hash identically; header/body/receipt/tx JSON of every block of D1–D10 identical (P-1). PMT not covered (no PMT in the corpus) |
| trie roots, proofs, stack trie, iterator | partial | F-DIFF-trie | partial PASS (AUDIT-1 P-3, `probes/trie-walk`): NodeIterator, LeafProof, Prove/VerifyProof (incl. absence) identical on the real state of D2, D4, D7 (head + blocks 1/50/120) and D10 (72,545 nodes); missing-node error identical. Stack trie and commit node sets not probed |
| state transition incl. private state / MPS / revert reason | partial | F-DIFF-state | Real data (AUDIT-2 R-1, `c7f2fd7`): every block of D1–D10/D9b, re-executed through the Rust `BlockChain`, gives the same public trie nodes, receipts, blooms and gas as Go's re-import. The same holds for private roots and trie nodes (D5, with privacy enhancements) and per-PSI roots and receipts (D6, MPS). Revert reasons and PMT are not covered (no such txs in the corpus) |
| genesis (all fixture genesis files) | partial | F-DIFF-genesis | The genesis of all 11 datadirs and of the 10 interop genesis files is written with the same hash as Go (AUDIT-2 R-1, `GENESIS` line = Go `init`). The fixture genesis files themselves have not been checked |
| consensus seal/extra/proposer encodings | partial (unverified; istanbul/qbft extra in `crates/types`) | F-DIFF-consensus | |

### Command-line tools

Scope revision 2026-12-02 (CRITERIA §0): CLI surface, help, flags and the auxiliary tools are **node level: not a pass criterion**. The rows stay for the record; the marks in the Check column say what remains strict.

| Item | Ported | Check | Evidence |
|---|---|---|---|
| geth: 44 command paths, 208 global flags | no | F-CLI-1, F-CLI-2, F-CLI-3 (node level: not a pass criterion, except `init` genesis and `export` RLP) | |
| geth console / attach / js | no | F-CLI-4 (node level / out of scope: not a pass criterion) | |
| evm: compile, disasm, run, statetest, transition (t8n) | partial | F-CLI-1, F-CLI-3 (statetest/t8n protocol output strict via F-FIX-2; rest node level) | not the full F-CLI check. Worker differentials re-run with real arguments at `38f3ffc` (AUDIT-1 V-1b): `bin/evm/cli_diff.sh` 83/83, `t8n_diff.sh` 129/129 identical to Go evm; precompile edge cases via `evm --json run` 231/231 identical (`probes/precompiles/run.py`). The scripts themselves pass with no arguments and always exit 0 (V-1) |
| clef: init, attest, setpw, delpw, newaccount, gendoc + account_* API + rules | no | F-CLI-1, F-CLI-3, F-CLI-4 (node level / out of scope: not a pass criterion) | |
| abigen | no | F-CLI-1, F-CLI-3 (node level / out of scope: not a pass criterion) | |
| puppeth | no | F-CLI-4 (node level / out of scope: not a pass criterion) | |
| faucet | no | F-CLI-1 + scripted session (node level / out of scope: not a pass criterion) | |
| devp2p (30 command paths) | no | F-CLI-1, F-CLI-3, F-P2P-2 (node level / out of scope: not a pass criterion) | |
| p2psim + p2p/simulations REST | no | F-CLI-1 + scripted session (node level / out of scope: not a pass criterion) | |
| checkpoint-admin | no | F-CLI-1 + local-chain session (node level / out of scope: not a pass criterion) | |
| ethkey | no | F-CLI-1, F-CLI-3 (node level / out of scope: not a pass criterion) | |
| rlpdump | partial (unverified; `bin/rlpdump`) | F-CLI-1, F-CLI-3 (node level / out of scope: not a pass criterion) | |
| bootnode | no | F-CLI-1, F-CLI-3, F-P2P-2 (F-P2P-2 strict; CLI node level) | |
| abidump | no | F-CLI-1, F-CLI-3 (node level / out of scope: not a pass criterion) | |
| mobile bindings (gomobile) | no | owner decision (CRITERIA §4) (node level / out of scope: not a pass criterion) | |

### JSON-RPC (per namespace; F-RPC-1 surface + F-RPC-2 replay)

Scope revision 2026-12-02 (CRITERIA §1.5): error texts, arity messages, GraphQL, les and rarely used debug methods are node level. Method names and successful result shapes stay a criterion for every method the harness uses (C-COMPAT script, W5/W6, §5 interop, F-QUORUM).

| Namespace (methods) | Ported | Check | Evidence |
|---|---|---|---|
| eth (65 + ethash 4) incl. Quorum privacy methods, subscriptions | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| net (3) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| web3 (2) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| debug (48) incl. tracers | no | F-RPC-1, F-RPC-2 (node level except methods the harness uses) | |
| admin (18 + plugin 1) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| miner (6) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| personal (15) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| txpool (3) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| istanbul (12) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| clique (8) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| raft (8) | no | F-RPC-1, F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| quorumExtension (6) | no | F-RPC-1, F-QUORUM (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| quorumPermission (25) | no | F-RPC-1, F-QUORUM (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| qlight (3) + qlight proxy variants | no | F-RPC-1, F-QUORUM (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| les (11), vflux (4), les-client eth (4) | no | F-RPC-1, F-P2P-3 (out of scope / node level) | |
| consensus / catalyst (4) | no | F-RPC-1 (out of scope / node level) | |
| plugin@account (2), plugin@helloworld (1) | no | not testable here (plugins) (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| account (clef, 8) | no | F-RPC-1, F-CLI-4 (out of scope / node level) | |
| rpc_modules | no | F-RPC-1 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |
| GraphQL | no | F-RPC-3 (out of scope / node level) | |
| HTTP / WS / IPC transports, batch, CORS/vhosts | partial (unverified; `crates/rpc`) | F-RPC-2 (F-RPC-1 node level; names + success shapes for harness-used methods strict) | |

### Consensus, networking, storage

| Item | Ported | Check | Evidence |
|---|---|---|---|
| ethash | partial | F-CONS (ethash) | The full faker, as used by raft, replays D4 identically (AUDIT-2 R-1). PoW verification has not been checked on a real ethash chain. TestDifficulty passes (AUDIT-1) |
| clique | partial | F-CONS (clique), W4 | Not F-CONS, which needs a node. At `c7f2fd7` (AUDIT-2): D1 (100,150 blocks) and D10 are re-executed by the Rust `BlockChain` with the clique engine. A reorg, a side chain and SetHead (25, 7) give a database equal to Go's (R-4). Re-sealed blocks with a bad root, receipt root, bloom, gas or tx root are rejected at the same block as Go (R-3). At `38f3ffc` (AUDIT-1 V-4): all D1 headers verified, and the `clique-` snapshots are byte-identical to Go's |
| IBFT | partial | F-CONS (IBFT) | Not F-CONS, which needs a node. D3 is re-executed through the istanbul backend identically to Go (AUDIT-2 R-1, `c7f2fd7`). The core state machine is not probed (the worker's lockstep differential, ab4f3c0, is after `c7f2fd7`) |
| QBFT incl. transitions, validator contract, block reward | partial | F-CONS (QBFT) | Not F-CONS, which needs a node. These chains are re-executed identically to Go (AUDIT-2 R-1, R-5, `c7f2fd7`): D2, D7, D8, D9 and D9b; and a live Go 4-validator chain with a validator contract (148 blocks, 6,000 txs). Contract selection is not discriminated by import, because Go accepts with a wrong address too |
| raft incl. membership, WAL/snapshot | no | F-CONS (raft) | The block import of a raft chain (D4, ethash full faker) is identical to Go (AUDIT-2 R-1). The raft protocol is not ported at `c7f2fd7` |
| RLPx v5 + eth/65, eth/66 | partial | F-P2P-1, F-P2P-3 | At `c7f2fd7` the eth/65+66 messages exist. The Go byte-identity test fails there because its oracle binary has moved on (AUDIT-2 T-1). Live interop tests (71ab391, 1ca1660) come after `c7f2fd7` and are not audited. F-P2P-3 needs a node (§5 harness) |
| snap/1 | no | F-P2P-3 | Absent at `c7f2fd7` (AUDIT-2 §2). It lands in 251916d, which is not audited |
| les/2,3,4 | no | F-P2P-3 | |
| istanbul/64,99,100 | no | F-P2P-3 | |
| qlight/65 | no | F-P2P-3 | |
| discovery v4 | partial (unverified; `crates/p2p/discover`) | F-P2P-2 | |
| discovery v5 | partial (unverified; `crates/p2p/discover`) | F-P2P-2 | |
| DNS discovery | partial (unverified; `crates/p2p/dnsdisc`) | F-P2P-4 | |
| NAT (none/extip; upnp/pmp) | partial (unverified; `crates/p2p/nat`) | extip only; upnp/pmp not testable here | |
| permissioned-nodes / disallowed-nodes enforcement | partial (unverified; `crates/p2p/permission.rs`) | F-QUORUM (permissioning) | |
| LevelDB schema (core/rawdb) | partial | F-DISK-1 | Write direction, library level (AUDIT-2 R-1/R-4, `c7f2fd7`): each Go chain is re-executed by the Rust `BlockChain` into a fresh database. Every key class equals Go's own re-import, except list order inside two values (N-1). Go reads each Rust database identically, and Go `export` of it equals the input. At `c7f2fd7` the read sweep is still byte-identical to Go on all 11 datadirs (AUDIT-2 R-0). F-DISK-1 not runnable (no Rust geth at `c7f2fd7`). Read direction only: every key of D1–D10/D9b read identically to Go; typed classes (headers, bodies, receipts, TD, canonical/number/tx-lookup, private roots, snapshot accounts, config) decoded identically, the rest (code, preimages, snapshot slots, private blooms, bloombits, clique) compared by raw value hash (AUDIT-1 P-1, `probes/rawdb-sweep`) |
| freezer / ancient | partial | F-DISK-1 (100k-block chain) | F-DISK-1 not runnable. Write direction at `c7f2fd7` (AUDIT-2 R-1): the Rust `BlockChain` re-executes all 100,150 D1 blocks into a fresh database with a freezer. All 800,607 canonical C lines equal Go's re-import, Go reads the Rust freezer identically, and Go `export` equals the input. When each side stopped, Rust had moved 6,171 more blocks to the freezer than Go: a timing difference, since Go's freezer runs on a timer. Freezer files were not compared byte for byte. Read direction: all D1 blocks read identically to Go (P-1; again at `c7f2fd7`, R-0) |
| snapshot journal, trie cache | partial | F-DISK-1 | The Rust journal equals Go's once list order is ignored (N-1). Go loads it without regenerating (`Loaded snapshot journal`), and Go `snapshot verify-state` passes on every Rust-written database (AUDIT-2 R-2, `c7f2fd7`) |
| keystore v3 | partial (unverified; `crates/accounts/keystore`) | F-DISK-2 | |
| nodekey, static/trusted/permissioned/disallowed-nodes JSON | partial (unverified; `crates/p2p/datadir.rs`) | F-DISK-1 | |
| TOML config | no | F-DISK-3 | |
| raft WAL/snap + quorum-raft-state | no | F-CONS (raft) | |

### Quorum features and other subsystems

| Item | Ported | Check | Evidence |
|---|---|---|---|
| Private tx via Tessera HTTP + unix socket, Constellation, PRIVATE_CONFIG=ignore | partial (unverified; `crates/private`) | F-QUORUM (mock PTM) | |
| Privacy enhancements (PSV/PP) | partial | F-QUORUM | Not F-QUORUM, which needs a node. The Rust `BlockChain` re-executes a live Go chain with flag 0, 1 and 3 txs, as each party and as the non-party. Private roots, privacy-metadata roots, receipts and trie nodes are equal to Go's (AUDIT-2 R-6, `c7f2fd7`). D5 also replays identically (R-1) |
| Privacy marker transactions | partial | F-QUORUM | Not F-QUORUM, which needs a node. The 4 PMTs of a live Go chain are re-executed identically to Go by the parties and the non-party (AUDIT-2 R-6, `c7f2fd7`), provided `install_vm_fetcher()` is called (AUDIT-2 H-1). H-1 fixed in `b903142` (`set_p` installs the hook) and verified at `bc30e6f` by the same replay without the explicit call: all equal (AUDIT-3). Mining: the Rust node (`bc30e6f`, `--privacymarker.enable`) mines the same PMT/private txs as Go, byte-identical hashes and equal roots, and Go reads its chain with Go's private roots (AUDIT-3 B.2); `debug_privateStateRoot` exists since `70119e5` (M-2 fixed) and is equal Go↔Rust at every height in I-PRIV. A PMT propagates both ways between Go and Rust (AUDIT-4 B) |
| Multiple private states, mpsdbupgrade | partial | F-QUORUM | Not F-QUORUM, which needs a node. D6 (MPS) replays with the same per-PSI roots and receipts as Go; stored PSReceipts differ only in list order (AUDIT-2 R-1, N-1, `c7f2fd7`). mpsdbupgrade has not been checked |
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

Candidate runs (dated; candidate built by the auditor from `git archive`; AUDIT-3 A.1;
results in `compat/candidate/<build>/`):

| Date | Rust build | Datadirs passing | First failing check (all failing datadirs) | Kind |
|---|---|---|---|---|
| 2026-12-02 | `bc30e6f` | 0 / 11 | `admin_nodeInfo.protocols` = `[]` (Go: eth, snap[, istanbul]); the only differing answer in B, B′ and D on 10 datadirs, while C (Rust mines ≥10 blocks), D reexec and E pass | missing feature: no p2p subprotocols registered (eth/networking owner) |
| 2026-12-02 | `bc30e6f` | D4 raft | raft_* methods missing, no minting in C | missing feature: raft (raft owner); the node starts anyway with `--raft` ignored (AUDIT-3 H-2) |
| 2026-12-02 | `109ef9f` (HEAD) | 0 / 11 | unchanged: on the 10 non-raft datadirs the only differing answer is `admin_nodeInfo.protocols` in B, B′ and D; C, D reexec and E pass | missing feature: eth handler not wired into `bin/geth` |
| 2026-12-02 | `109ef9f` (HEAD), D4 re-run alone | D4 raft | as at `bc30e6f`: no minting in C, raft methods missing | raft not ported; H-2 unchanged |
| 2026-12-02 | `70119e5` (HEAD; protocol manager wired, `52a36d5`) | **10 / 11** | D1, D2, D3, D5, D6, D7, D8, D9, D9b and D10 pass every phase. D4 fails: in B `raft_role`, `raft_leader` and `raft_cluster` do not exist; C does not mint (AUDIT-4 A.1) | missing feature: raft (H-2 still open) |

| Datadir | Ported | Check | Evidence |
|---|---|---|---|
| D1-clique-freezer | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D2-qbft-full-snap | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D3-ibft | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D4-raft | no | C-COMPAT A–E (0.0.0.0 raft bind approved by the lead 2026-12-02 for oracle and candidate; the D4 archive built with `gobin-raftlo` stays as recorded) | `70119e5`: raft not ported (B: raft_* methods missing; C fails) |
| D5-private-pe | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D6-mps | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D7-qbft-archive | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D8-qbft-nosnap | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D9-qbft-unclean | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D9b-qbft-unclean-snap | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |
| D10-keystore-txjournal | yes (`70119e5`) | C-COMPAT A–E | `70119e5`: every phase passes (AUDIT-4 A.1; `compat/candidate/rust-70119e5/`) |

## Interoperability: Go and Rust nodes in one network (CRITERIA §5, added 2026-12-02)

Since `70119e5` the Rust `geth` peers with Go. Eight rows pass, I-QBFT-CONTRACT showed a wrong behaviour (W-3, fixed at `1de35da` for Go A / Rust B; the swap shows W-4), and I-PRIV fails one harness check (L-1). See the dated table below. Before that (`bc30e6f`), the node registered no p2p subprotocols. The
harness is written (`interop/run.py`, `interop/README.md`, CRITERIA §5.4). Go+Go controls:
I-CLIQUE, I-QBFT, I-RAFT, I-SYNC-FULL (both directions), I-QLIGHT and I-GUARD pass full-length.
I-IBFT, I-QBFT-CONTRACT, I-SYNC-SNAP, I-PRIV and I-MPS pass only 120 s smoke runs. Stub,
mutant and guard negatives fail on the intended check (`interop/controls/README.md`). No
candidate has been run: every row below stays "no".

Candidate runs (dated; adapter `interop/adapters/rust.py`; results in
`interop/candidate/<build>/`; AUDIT-3 A.2):

| Date | Rust build | Row | Stops at | Missing piece (owner) |
|---|---|---|---|---|
| 2026-12-02 | `bc30e6f` | I-CLIQUE | peering: Go drops Rust peers as `useless peer` (no subprotocols) | eth handler / protocol registration (eth/networking) |
| 2026-12-02 | `bc30e6f` | I-SYNC-FULL Go→Rust | Rust syncer at head 0 | same |
| 2026-12-02 | `bc30e6f` | I-SYNC-FULL Rust→Go | Rust source imports 3,000 blocks (PASS); Go syncer at 0 | same |
| 2026-12-02 | `bc30e6f` | I-GUARD (Rust candidate) | candidate head 0 ≠ referee 2 | same |
| 2026-12-02 | `bc30e6f` | I-QBFT, I-IBFT | peering | same |
| 2026-12-02 | `bc30e6f` | I-RAFT, I-QLIGHT, I-PRIV, I-MPS, I-SYNC-SNAP | not run | raft / qlight not ported; others need the eth handler first |
| 2026-12-02 | `109ef9f` (HEAD, after the eth protocol manager landed in `crates/eth`) | I-CLIQUE | peering, unchanged: `bin/geth` does not use `quorum-eth`, so the node still registers no subprotocols | wiring the eth handler into `bin/geth` (chain/eth agents); the other rows were stopped as they cannot differ |
| 2026-12-02 | `70119e5` | I-SYNC-FULL (both directions), I-GUARD, I-CLIQUE, I-QBFT, I-IBFT, I-MPS, I-SYNC-SNAP (Rust snap/1 server → Go snap syncer), all with Go A / Rust B | **PASS** | — |
| 2026-12-02 | `70119e5` | I-MPS, I-IBFT, I-QBFT, I-CLIQUE swapped (Rust A / Go B) | **PASS** (61 s, 628 s, 630 s, 637 s) | — |
| 2026-12-02 | `70119e5` | I-QBFT-CONTRACT (2 Go + 2 Rust) | **stalls at block 20**, the contract transition. Blocks 0–20 are equal on all nodes. **Wrong behaviour (AUDIT-4 W-3)**: Rust validators have no istanbul `ContractCaller` (`no contract caller`) | `bin/geth` wiring (chain agent) |
| 2026-12-02 | `1de35da` (contains `b94ffd6`) | I-QBFT-CONTRACT, Go A / Rust B | **PASS** (643 s); W-3 fixed | — |
| 2026-12-02 | `1de35da` | I-QBFT-CONTRACT, Rust A / Go B | **FAIL, 2 of 2 runs**: a 9–10 minute stall at block 1; the Rust proposer's first PRE-PREPARE goes out before it has a peer (AUDIT-4 W-4) | miner / QBFT start-up ordering in `bin/geth` |
| 2026-12-02 | `70119e5` | I-PRIV | FAIL on `ptm-request-multisets-equal` only: Rust probes `/upcheck`, `/version` and `/version/api` once per start, Go twice. All chain, private-state, private-root and PMT checks pass (AUDIT-4 L-1) | private (PTM client start-up) |
| 2026-12-02 | `70119e5` | I-SYNC-SNAP Go→Rust, I-RAFT, I-QLIGHT | not implemented (not run) | snap/fast syncer, raft, qlight |

| Check | Ported | Evidence |
|---|---|---|
| I-CLIQUE (2 Go + 2 Rust signers) | yes (`70119e5`; not re-run at `1de35da`) | passes with Go A / Rust B and with Rust A / Go B (§5.2) |
| I-IBFT (2 + 2 validators, round change) | yes (`70119e5`; not re-run at `1de35da`) | passes with Go A / Rust B and with Rust A / Go B (§5.2) |
| I-QBFT (2 + 2, IBFT→QBFT transition, validator contract) | partial | I-QBFT passes both ways (`70119e5`). I-QBFT-CONTRACT at `1de35da`: passes with Go A / Rust B (W-3 fixed); fails swapped, with a start-up stall at block 1 in 2 of 2 runs (W-4; also present at `70119e5`) |
| I-RAFT (2 Go + 1 Rust and 1 + 2, membership, leader kill) | no | |
| I-SYNC-FULL (Go from Rust, Rust from Go) | yes (`70119e5`) | AUDIT-4 A.2; also sync through a reorg, bad-block drop and handshake rejection (AUDIT-4 B) |
| I-SYNC-SNAP (snap/1 both ways) | yes (`ad23d04`) | both ways plus Go-Go control, AUDIT-5 §I.4 |
| I-PRIV (private txs Go↔Rust via mock PTM, PE, PMT, non-party) | no (L-1 only) | All state checks pass; the row fails on the PTM start-up probe count (AUDIT-4 L-1). Private tx and PMT propagation both ways: AUDIT-4 B |
| I-MPS (per-PSI roots across implementations) | yes (`70119e5`; not re-run at `1de35da`) | passes with Go A / Rust B and with Rust A / Go B (AUDIT-4 A.2) |
| I-QLIGHT (server/client both ways) | partial (`ad23d04`) | Go server → Rust client PASS; Rust server: F-6 (config-file QP2P ignored), function not judged, AUDIT-5 §I.3 |

## Footprint (CRITERIA §3; decided only from interleaved runs, `bench/compare.py`)

**Verdict: deferred by the owner (2026-12-02).** Owner's words: 'Blocking "CPU and memory at
most half of Go" -> we can relax this for now'. The criterion does not gate the goal at
present; its text and method are kept (CRITERIA §3). The owner also moved the measurement to an
AKS cluster ('For the load test wait until you deploy to Aks to test'); every number below is
macOS and indicative only. The container method prepared for the cluster (CRITERIA §3.5, `k8s/`)
is deferred with it.

Thresholds and workloads are unchanged by the 2026-12-02 scope revision. The Rust node may use different flags or config for the same workload; the flags used are recorded with each result (CRITERIA §3.2).

Decision run: `bench/run_candidate.sh GO_BINDIR RUST_BINDIR` on a quiet machine (refuses at 1-min load > 2.0). Its table also has a retired-instructions row (`/usr/bin/time -l`). That row is information only; the verdict stays on CPU and RSS (CRITERIA §3.3 item 6).

| Workload | Candidate runs? | CPU verdict | RSS verdict | Evidence |
|---|---|---|---|---|
| W1 evm statetest (181 files) | no | | | |
| W2a evm run CPU loop | no | | | |
| W2b evm run 256 MiB memory | no | | | |
| W3-clique idle 120 s | no | | | |
| W3-ibft idle 120 s | dry run only (`70119e5`, 1 run, load 15–55) | indicative: 0.90 s vs 0.86 s (ratio 1.05) | indicative: 0.279 | digest equal to Go's (W-2 fixed). Instructions 1.31e9 vs 2.01e9 (0.65, info). `bench/results-indicative/W3-*-1run-rust-70119e5.json` |
| W3-qbft idle 120 s | dry run only (`70119e5`, 1 run) | indicative: 1.08 s vs 1.30 s (0.83) | indicative: 0.256 | digest equal. Instructions 1.09e9 vs 1.71e9 (0.64, info) |
| W3-raft idle 120 s | no | | | |
| W4 geth import 3,000 blocks / 12,003 txs | indicative only (loaded machine) | `70119e5`: indicative 0.433 (Rust 4.5–5.0 s, Go 11.5–22.0 s; Go spread too large for a decision). `bc30e6f`: not judgeable | `70119e5`: indicative 0.393 (140 MB vs 357 MB). `bc30e6f`: 0.533 | Instructions `70119e5`: 0.482 (info). `bench/results-indicative/W4-3runs-rust-70119e5.json` (AUDIT-4 D); `W4-*-rust-bc30e6f.json` (AUDIT-3 C) |
| W5 single QBFT node, 6,000 txs @ 50/s + reads | no | | | |
| W6-qbft 4 validators | no | | | |
| W6-raft 4 nodes | no | | | |
