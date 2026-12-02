# Audit 4: candidate at 70119e5 with the protocol manager wired; peering probes

Auditor: opus-high, no subagents. Date: 2026-12-02.

**Candidate.** quorum-rs `70119e5`, HEAD at the start of the round. It contains `52a36d5` (protocol
manager wired into the node; istanbul etherbase is the node key) and `c06d74a`
(`Handler::set_accept_txs`).

- Built from `git archive 70119e5` into a fresh target dir, with `CARGO_INCREMENTAL=0`, release
  profile. The target dir was deleted after the binaries were copied out.
- Binaries: `scratch/auditor/rust-70119e5/{geth,evm}`. sha256 prefixes: geth `131419f29db3c85a`,
  evm `0ffa5b23d78cf5b4`.

**Second candidate.** `1de35da`, which contains the W-3 fix `b94ffd6`, was built the same way. The binaries are in `scratch/auditor/rust-1de35da/`. On it I re-judged I-QBFT-CONTRACT in both orientations, `valcontract` and `baddrop` (section F).

**Oracle.** `gobin/geth` (GoQuorum 24.4.1, go1.20.14).

The machine was loaded throughout (1-minute load average 18–55), so the footprint numbers
below are indicative only.

## Summary, ranked

| # | Kind | Finding | Owner |
|---|---|---|---|
| — | wrong result (wrong block, state or answer) | **None found.** Wherever Go and Rust were in the same network, they agreed on every block hash, state root, receipt and private state root at every compared height | |
| W-3 | **wrong behaviour** (sent as an interim message) | I-QBFT-CONTRACT with 2 Go + 2 Rust validators **stalls at block 20**, the transition to `validatorselectionmode: contract`. Go+Go passes the same row. The Rust validators log `BFT: invalid validator smart contract err=no contract caller` and `Block sealing failed err=no contract caller`. Cause: `bin/geth` never gives the istanbul config its `ContractCaller` (Go: `cfg.Istanbul.Client = ethclient.NewClient(client)`, `cmd/utils/flags.go:2273`). The net_diff scenario `net_contract_validators_mixed` injects its own `ChainCaller`, so it does not see this.<br>**Followers too (addendum, also sent at once):** a non-validator Rust follower stopped at 25 on a valid contract-mode chain (`valcontract` c2), where the Go referee followed to 70. A rejected valid block.<br>**Fixed in `b94ffd6` and verified at `1de35da` (section F):** I-QBFT-CONTRACT passes with Go A / Rust B (the swap fails, W-4), and `valcontract` passes for Rust (follower, restart, start at the transition block, CLI import, negative case) | `bin/geth` wiring (chain agent) |
| W-4 | **wrong behaviour** (sent as an interim message), found at `1de35da` | **I-QBFT-CONTRACT swapped (Rust A / Go B) stalls 9–10 minutes at block 1, in 2 of 2 runs.**<br>Run 1: 36 / 23 sealed per side, where 100 are needed; Go+Go gets 394 / 203.<br>Run 2: 4 / 4 sealed by the time the harness evaluated (head 9). After the stall, all four nodes went on to block 400 with no bad block.<br>**Trigger:** the Rust round-0 proposer (n1A) broadcasts its PRE-PREPARE before any peer is connected (rerun: PRE-PREPARE at 06.915, first peer at 06.925), so it reaches nobody. After 10 s only the proposer times out, and its ROUND-CHANGE(1) is alone, below the F+1 needed.<br>**Go in the same position** also loses round 0 in the Go+Go control, but differently. Go sends its first PRE-PREPARE in the same millisecond as its first peer connection, in 2 of 2 Go runs. It reaches one peer (n0A), so two validators are in Preprepared. Both time out at 10 s, together they make F+1 ROUND-CHANGEs, and round 1 starts.<br>**Target for the owner:** Go's start order, or at least one connected peer before the first proposal.<br>**Why it lasts:** the three other validators stay in AcceptRequest. They include the Rust n0A, which behaves like the Go nodes here. Each new proposal request, about every 3 s under load, restarts the round-change timer (Go `qbft/core/request.go:52`). Round 0 therefore never expires until the request stream pauses near the end of the load.<br>This is a start-up ordering difference, not a block-validity difference.<br>**Not new at `1de35da`.** A 120 s swap on `70119e5` (`scratch/auditor/r4-interop/qc-swap-70119e5-120`) shows the same order (round start 03.205, PRE-PREPARE 03.206, first peer 03.211). Only n1A times out at 10 s, and the others wait until the load ends.<br>**Why the I-QBFT and I-IBFT swaps passed:** both start in IBFT (I-QBFT uses `genesis-ibft2qbft4`). Go's IBFT request handler does not restart the round-change timer (`ibft/core` calls `newRoundChangeTimer` only from `core.go`), so a lost first PRE-PREPARE costs 10 s there. In this suite, only I-QBFT-CONTRACT runs QBFT from block 1 under load.<br>Fixed when: the swap passes at full length, twice | miner / QBFT start-up ordering in `bin/geth` (chain agent) |
| H-2 | behaviour differs from Go, open at `70119e5`; not re-judged at HEAD (a raft commit, `8f2406a`, has landed since) | `--raft` is still accepted and ignored (`warn_unported_flags`). D4 phase C cannot mint | `bin/geth` (chain agent) |
| M-4 | missing feature | `admin_importChain` / `admin_exportChain` (Go `eth/api.go`, eth service admin API) do not exist: `the method admin_importChain does not exist/is not available` | geth RPC wiring |
| M-5 | missing feature at `70119e5`, **equal to Go at `1de35da`** | At `70119e5`, `debug_getBadBlocks` returned `[]` after the Rust node rejected a block. At `1de35da` the bad-block drop probe gives Go 1 and Rust 1, and `valcontract` c1 gives 2 and 2. Go returns the rejected block in the same probes (bad-block drop: Go 1, Rust 0; validator contract: Go 1, Rust 0) | core / ethapi |
| M-3 | missing feature at `70119e5`; not re-judged at HEAD (`8f2406a`, raft, has landed since) | Raft not ported (unchanged) | raft owner |
| L-1 | difference, no consensus effect | I-PRIV fails only `ptm-request-multisets-equal`. The Rust node sends `GET /upcheck`, `/version` and `/version/api` to its PTM once per start; Go sends each twice. Every other PTM request, every block, receipt, private state and private state root is equal | private (PTM client start-up) |
| L-2 | surface difference | `dumpconfig` writes a subset of Go's TOML. Missing: `[Eth.Istanbul]`, `[Eth.Ethash]`, `[Eth.GPO]`, `Miner.AllowedFutureBlockTime`, `Recommit`, `RaftMode`, `EnableNodePermission` and others. A Go-dumped TOML loads without error | `bin/geth` config |
| V-6 | test weaker than it reads | In 649f1f7, `net_ceil2nby3_after_fork_stalls_mixed` passes with Rust's quorum forced to 2F+1 (mutant M3). The three survivors are Go, Rust, Go, so Go's own rule stalls the chain whatever Rust does. The rule itself is guarded elsewhere: `core_lockstep_ibft` fails under M3 | istanbul (test design note) |

**Fixed since audit 3 and verified at 70119e5:**

- **M-1.** Peering works:
  - `admin_nodeInfo.protocols` equals Go's on 10 of 11 datadirs;
  - Go keeps Rust peers in every interop row.
- **W-2.** Rust IBFT/QBFT validators started by the interop adapter seal blocks (I-QBFT, I-IBFT: 2 Go + 2 Rust, both sides seal). The W3-ibft and W3-qbft dry runs are in D.
- **M-2.** `debug_privateStateRoot` exists. I-PRIV and I-MPS compare it at every height for every party pair, and it is equal.

## A. Candidate runs

### A.1 Compat (`compat/run_all.py --candidate rust-70119e5 --jobs 2`)

**10 of 11 pass outright.** These are D1, D2, D3, D5, D6, D7, D8, D9, D9b and D10: every phase (A, B, B′, C, D, D reexec, E).

- **D4-raft fails** (at `70119e5`; compat was not re-run at `1de35da` or later). Phase B differs only on `raft_role`, `raft_leader` and `raft_cluster`, which do not exist. Phase C does not mint, so D does not see the same head. Phase E passes.
- This is the expected missing feature (M-3, H-2).
- Results: `compat/candidate/rust-70119e5/`.

### A.2 Interop (`interop/run.py`, adapter `interop/adapters/rust.py`, frozen harness `a77d6db779702db3`)

| Row | Sides | Result | Where it stops / note |
|---|---|---|---|
| I-SYNC-FULL | Go source → Rust syncer | **PASS** (37 s) | 3,001 heights: same hash, root and receipts; head state readable and equal |
| I-SYNC-FULL | Rust source → Go syncer | **PASS** (56 s) | as above, plus Go `snapshot verify-state` on the Go syncer |
| I-GUARD | mutant A, Rust B, Go referee | **PASS** (134 s) | Rust stops where the referee stops (block 3, same hash); mutant head 63 |
| I-CLIQUE | 2 Go + 2 Rust signers (+1 Go) | **PASS** (636 s) | |
| I-QBFT | 2 Go + 2 Rust validators | **PASS** (651 s) | |
| I-IBFT | 2 Go + 2 Rust validators | **PASS** (647 s) | |
| I-QBFT-CONTRACT | 2 Go + 2 Rust | **FAIL: W-3** | Blocks 0–20 are equal on all 4 nodes, then the network stalls at 20 (the contract transition): 10 blocks sealed per side, load not mined. Go+Go passes (649 s). **Wrong behaviour** (stall that Go+Go does not have) |
| I-PRIV | Go n0, Rust n1, Go non-party n2 | **FAIL: L-1 only** | All chain, receipt, private-state and private-state-root checks and the PMT check pass. Only `ptm-request-multisets-equal` fails (Go 38 requests, Rust 32; the difference is the start-up probes `/upcheck`, `/version`, `/version/api`, 4 vs 2 each) |
| I-MPS | as I-PRIV, MPS | **PASS** (61 s) | per-PSI roots equal at every height for 2 pairs |
| I-SYNC-SNAP | Rust source (snap/1 server) → Go `--syncmode snap` | **PASS** (113 s) | Rust serves snap/1. The Go snap syncer reaches 3,000 with the same hashes, roots and receipts, and Go `snapshot verify-state` passes |
| I-SYNC-SNAP | Go → Rust snap syncer | not implemented | Rust snap/fast syncer not ported (not run, as instructed) |
| I-RAFT | | not implemented | raft not ported |
| I-QLIGHT | | not implemented | qlight not ported |

Results: `interop/candidate/rust-70119e5/`. The failing workdirs are kept under
`scratch/auditor/r4-interop/`.

## B. Peering probes (`probes/peering/`)

Each probe was first run with Go as the candidate, as a control. Each expectation below held for the Go control before it was applied to Rust.

| Probe | Go control | Rust 70119e5 | Detail |
|---|---|---|---|
| Sync through a reorg (`peering.py reorg`) | PASS | **PASS** | See below |
| Bad-block peer drop (`peering.py baddrop`) | PASS | **PASS** (also at `1de35da`) | See below |
| Tx propagation both ways, incl. private tx and PMT (`txprop.py`) | PASS | **PASS** | See below |
| Handshake rejection, seen from Go (`peering.py handshake`) | PASS | **PASS** | See below (re-run with the candidate's head at 30) |
| QBFT validator contract, live sync (`peering.py valcontract`) | PASS | **FAIL at `70119e5`** (W-3 addendum); **PASS at `1de35da`** | See below and section F. The first verdict at `70119e5` ("PASS") was wrong: the control then only checked heights from the initial sync |
| Node permissioning (`peering.py permnodes`) | PASS | **PASS** | See below |
| snap/1 serving to a Go snap client | — | **PASS** | I-SYNC-SNAP Rust→Go above |
| Ethash (`ethash.py`, chain from `ethashgen`) | Go is the reference | **same as Go (full-faker parity)** | See below. Rust's real PoW verification is **not** exercised, because Go has none to compare against |

**Sync through a reorg.**
- Setup: the Go source holds forkgen chain a (30 blocks). Rust full-syncs to 30. The source then imports chain b (a heavier fork from 10, to 40) and seals one block on b, whose announcement starts the sync.
- Result: Rust follows to 42 with the source's hash, and its canonical hashes 1..42 equal the source's.

**Bad-block peer drop.**
- Setup: the ADD-gas mutant is the only signer. Fresh Rust and Go nodes each have only the mutant as peer.
- Rust stops where Go stops (block 2, same hash).
- Rust drops the peer, as its log shows: `Synchronisation failed, dropping peer peer=e8f7b676… err="retrieved hash chain is invalid: invalid gas used (remote: 19253280 local: 19251805)"`. That is Go's message and Go's reason.
- The static dialer reconnects 25 s later, the import fails again, and the peer is dropped again.
- Over the following 120 s neither node is connected to the mutant for a single 1 s poll.
- Rust's `debug_getBadBlocks` is empty where Go's has the block (M-5).

**Tx propagation both ways, including a private tx and a PMT.**
- Setup: node A seals live blocks and is then stopped. B full-syncs and so accepts txs. After that no one seals.
- Directions: Go A → Rust B and Rust A → Go B.
- What arrives on the other node, with equal from, to, nonce, input, v, r and s: a public transfer, a private tx (v = 0x25/0x26) and, with `--privacymarker.enable`, a PMT to `0x…7a`.
- Each tx has a fresh hash, so a reused nonce cannot count as an arrival.
- Side observation: Go's doSync accepts txs only when the synced head is less than a month old. A phase with an old chain turned out uninformative, because A sealed a fresh block on `miner_start`.

**Handshake rejection, seen from Go.** Go dials the Rust node.
- First run: the candidate's chain was loaded with `admin_importChain`, which Rust does not have (M-4). Rust therefore sat at height 0, and in the fork case its fork ID was computed at genesis.
- Re-run with the chain loaded by CLI `import` before start, asserting head 30 on the candidate for the control, network-id and fork cases. Go and Rust both pass, with the results below.
- Control: Go keeps the peer.
- Wrong network id: Go drops it with `network ID mismatch: 2027 (!= 2026)`.
- Wrong genesis: Go drops it with `genesis mismatch`.
- Petersburg/Istanbul moved to block 5: Go drops it with `fork ID rejected: local incompatible or needs update`.
- These are the same reasons Go gives to a Go peer.

**QBFT validator contract, live sync.**
- Setup: a QBFT chain sealed by Go node0 in header mode. The followers' config switches at block 5 to a contract.
- At `70119e5`:
  - with contract c1 returning `[node1]`: Rust stopped at Go's head (25), but because of `no contract caller`, not because of the contract;
  - with contract c2 returning `[node0]` (valid chain): Rust stopped at 25 while the Go referee followed to 70. This is the W-3 addendum.
- The probe was strengthened (results in section F).

**Node permissioning.**
- Setup: Rust runs with `--permissioned`.
- Go listed in `permissioned-nodes.json`: connected 24 of 25 s.
- Go not listed: connected 0 s.
- The same as Go.

**Ethash.**
- GoQuorum cannot run an ethash node: `Consensus not specified. Exiting!!`. Its engine for chains without clique or istanbul is `ethash.NewFullFaker()`, which checks no proof of work.
- The chain was therefore made by Go code (`ethashgen`: `GenerateChain` plus `ethash.Seal` in ModeNormal, full DAG). That took 2.5 min for 20 blocks.
- Rust `import` gives an export byte-equal to Go's: 21 blocks, same head and state root.
- With the last block's nonce changed by one bit:
  - Go imports it (full faker);
  - Rust imports it too, and its export again equals Go's.
- With `isQuorum` false, Go's own import rejects the Go-generated chain at block 1 on the state root (no reward in Go's import path). Rust rejects it at the same block, with the same local root.
- This is parity through `import` with Go's full faker. Rust's own ethash verification (cache, hashimoto) is not covered by this probe (see E).

## C. Code audit since bc30e6f, at 70119e5

**Miner (`probes/miner/pool_miner.py`, new battery `txgen2`).**

| Test | Result |
|---|---|
| Blocks that split under a 50M gas limit (`--miner.gaslimit 50000000`; five 20M burn txs, a 30M burn, price ordering, replacement) | Rust and Go both pack 12 / 2 / 2 txs with equal tx sequences, state roots and receipts roots. Go imports the Rust chain |
| Gas-price-enabled chain (`enableGasPriceBlock` 0), batteries 1 and 2 | Admission, error texts, pool and mined blocks equal. A replacement at the same price is rejected as underpriced on both sides; at +10 % it is accepted on both |
| Gas price disabled | Every priced tx is rejected with `Gas price not 0` on both sides |
| Journal reload | Covered by compat D10: the Go-written journal is read, its txs are mined in phase C, and Go reads the Rust-written journal in phase D. All pass |
| Permission hooks | Node permissioning matches Go (B). `--permissioned` contract permissioning (`permission-config.json`) is not ported. Rust does not log the missing-file warning that Go logs |

**`bin/geth` wiring against Go's `eth.New` / `RegisterEthService` / `CreateConsensusEngine` / `SetEthConfig`.**

| Override | Present in Rust? |
|---|---|
| Istanbul etherbase is the node key | yes (W-2 fixed) |
| `AllowedFutureBlockTime` | yes. Applied to clique and to the deprecated `config.istanbul` only, as Go does (Go's IBFT/QBFT branches do not set it) |
| `--istanbul.requesttimeout` / `--istanbul.blockperiod` | yes; then overridden by the genesis BFT config, as in Go |
| Transitions copied into the istanbul config | yes |
| Miner gas price → `TxPool.SetGasPrice` (skipped unless gas price is enabled) | yes. Go also sanitises a non-positive `Miner.GasPrice` to 1 gwei for the gas price oracle default; Rust has no equivalent. That only matters for `eth_gasPrice` with `--miner.gasprice 0`, which was not probed |
| Sync mode forced | Go 24.4.1 forces `full` only with privacy enabled or the qlight client (`cmd/utils/flags.go:2053-2058`; a grep of `downloader.FullSync` over `cmd`, `eth` and `consensus` finds no other force). Rust has the privacy case (`run.rs:86`). Go has no istanbul-specific force. Raft mode (no downloader loop, `acceptTxs` = 1) is moot until raft exists |
| Istanbul `ContractCaller` (`cfg.Istanbul.Client`) | **no: W-3** |
| `--emitcheckpoints` | parsed and ignored with a warning. It only toggles Go log checkpoint lines, so there is no protocol effect |
| `--raft` | ignored with a warning (H-2, open) |
| `admin_importChain` / `admin_exportChain` RPC | **no: M-4** |

**Vacuity of the 649f1f7 scenarios** (`probes/vacuity4/`, mutants on a copy of 70119e5).

| Mutant | contract_validators | ceil2nby3 after fork (stalls) | ceil2nby3 before fork (progresses) | Elsewhere |
|---|---|---|---|---|
| none (baseline) | pass | pass | pass | |
| M3: Rust IBFT quorum always 2F+1 | pass | **pass (V-6)** | pass | `core_lockstep_ibft` **fails** |
| M3b: always ceil(2N/3) | pass | pass | **fails** | |
| M4: first contract address sticks in `get_config` | pass | pass | pass | No-op: the snapshot path does not read it |
| M4b: first contract address sticks in `get_validator_contract_address` | **fails** | — | — | |

- The contract scenario detects a wrong contract transition.
- The after-fork stall scenario cannot detect a Rust node that keeps 2F+1, because a Go survivor stalls the chain in either case. The suggested fix is crashing the two Go nodes, so that the three survivors are Rust and the expectation still comes from the Go-only rule.

**837db94 (prefetch gating, sender-cacher pool), af6bfd9 and b705459 (fastcache, MemoryDb).** No observable difference was found.
- The D10/D2 replay probe was rebuilt at 70119e5.
- Rust re-executes all 3,000 and 163 blocks.
- C lines are equal (24,007 and 1,256). Every key class is equal except the snapshot journal, whose list order follows Go's map iteration (N-1 of AUDIT-2, unchanged).
- Go reads the Rust databases identically, Go `snapshot verify-state` passes, and Go's export of the Rust database equals the input chain byte for byte.
- I-SYNC-FULL in both directions and all 10 non-raft compat datadirs also pass at this HEAD.
- Results: `probes/replay/results/r4-70119e5-D10-D2.json`.

## D. Footprint

- **Retired instructions.** `run.py` now records per-run `instructions` (the sum over processes of `/usr/bin/time -l` "instructions retired"). `verdict_table.py` shows them as an information row.
- **Verdict.** It stays on CPU seconds and peak RSS. The owner decision is written into CRITERIA §3.3 item 6: instructions are load-stable but are not CPU time, because IPC differs between Go and Rust. Under load they are reported as indicative and are never a PASS.
- **W3 dry runs** (`70119e5`, RUNS=1, FORCE=1, load 15–55). Both start and seal, and the digests equal Go's (W-2 fixed).
  - W3-ibft: CPU 0.90 vs 0.86 s; RSS ratio 0.28; instructions ratio 0.65.
  - W3-qbft: CPU 1.08 vs 1.30 s; RSS ratio 0.26; instructions ratio 0.64.
- **W4 indicative** (`70119e5`, RUNS=3, FORCE=1, load 21–28; every run discarded as noise by the rule):
  - CPU: max/min 0.433 (Rust 4.5–5.0 s vs Go 11.5–22.0 s).
  - Peak RSS: 0.393 (140 MB vs 357–363 MB). This was 0.533 at `bc30e6f`.
  - Instructions: 0.482.
  - Digests equal.
  - Indicative PASS on both metrics, not a decision.
  - `bench/results-indicative/W4-3runs-rust-70119e5.json`.

## F. Re-judge of W-3 at `1de35da` (contains `b94ffd6`, the self `eth_call` client)

Candidate: `1de35da`, built like `70119e5` (fresh target dir, `CARGO_INCREMENTAL=0`, target deleted). Binaries `scratch/auditor/rust-1de35da/`, sha256 prefixes geth `dc483bccef9ffb85`, evm `62ae2a6f0c76baf8`.

| Check | Go control | Rust `1de35da` |
|---|---|---|
| I-QBFT-CONTRACT, Go A / Rust B | ctl PASS (649 s) | **PASS** (643 s) |
| I-QBFT-CONTRACT, Rust A / Go B | (Go A / Go B passes) | **FAIL, 2 of 2 runs**: a 9–10 minute stall at block 1 (W-4); after it, the blocks are equal on all nodes (run 1: 60 heights compared; run 2: 9); no bad block. `interop/candidate/rust-1de35da/I-QBFT-CONTRACT-rustA-goB-run{1,2}.json` |
| `valcontract` c1: contract excludes the sealer | stops at 25, on the sealer's chain, 2 bad blocks | **stops at 25 with the referee's hash, 2 bad-block reports** (log and `debug_getBadBlocks`) |
| `valcontract` c2: contract keeps the sealer; follows ≥ 20 blocks after the initial sync | 46 | **45** |
| c2: restart in contract mode, then follow | 45 more blocks | **46 more**, same hashes |
| c2: fresh node whose head at start-up is the transition block 5 (CLI-imported), then follow | to 160, 0 bad blocks | **to 161, 0 bad blocks**, same hashes |
| c2: CLI `import` of the whole contract-mode chain | export sha = Rust's | **equal to Go's** |

**Go's own stop point varies.** In one Go-as-candidate run, two Go followers of the same sealer stopped at 25 and 26: where Go stops depends on when its snapshot is rebuilt from the contract.
- The c1 rule is therefore: stop on the sealer's chain, within one block of the referee, with a bad-block report.
- In the final runs, Go and Rust both stopped at exactly 25.

**The start-up window of the fix.** `SelfClient` gets its backend after the engine is created, and a call before that is an error (`self_client_without_backend_is_an_error`).

Code reading of `Ethereum::new` at `1de35da`: between `create_consensus_engine` and `set_backend` it builds the BlockChain, the tx pool, the miner and the eth handler. The p2p server starts only after `Ethereum::new` returns, and the miner seals only after `StartMining`. So no peer block and no sealing reaches the engine inside the window.

Runtime evidence for the two risky shapes:

| Shape | Result |
|---|---|
| A node restarted while the chain is in contract mode | follows 46 more blocks |
| A node whose head at start-up is exactly the transition block | follows from 5 to 161 with no bad block |
| `geth import`, which builds the chain without the network | imports the contract-mode chain equal to Go |

One engine call does fall inside the window. `BlockChain::new` runs `let _ = bc.engine.verify_header(&*bc, &bc.current_header(), true)` (`crates/core/src/blockchain.rs:515`) to warm the snapshot. Go does the same and also ignores the result (`core/blockchain.go:376`).
- On a contract-mode head this call can meet the backend-less client, but its error is discarded. It cannot mark a block bad.
- Runtime evidence: no line matching `not available yet`, `contract caller`, `invalid validator smart contract` or `prepare header` appears in any `1de35da` candidate log. That covers `valcontract` c1, c2 with restart, `cand-at5` and `import-cand`, and n0A/n1A of both swapped interop runs.
- Restarting in contract mode and starting at the transition block both follow on, with no bad block.

No bad block was observed in the window, and no path found makes one. A future change that acts on a header verified inside `Ethereum::new` would reopen the question.

## E. Not done in this round

- Vacuity: only three of the six 649f1f7 scenarios were mutated (contract validators and the two ceil2Nby3 tests). `net_validator_vote_out_mixed`, `net_test_qbft_block_mixed` and `net_rust_datadir_read_by_go` were not.
- Ethash: Rust's real PoW verification. GoQuorum has no ethash verifier to compare it with: its engine is the full faker.

- Go → Rust snap sync, raft and qlight: not implemented, not run.
- `eth_gasPrice` with `--miner.gasprice 0` (the Go sanitiser): not probed.
- A full footprint decision run: the machine was never quiet.
