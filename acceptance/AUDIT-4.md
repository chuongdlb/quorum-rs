# Audit 4: candidate at 70119e5 with the protocol manager wired; peering probes

Auditor: opus-high, no subagents. Date: 2026-12-02.

**Candidate.** quorum-rs `70119e5`, HEAD at the start of the round. It contains `52a36d5` (protocol
manager wired into the node; istanbul etherbase is the node key) and `c06d74a`
(`Handler::set_accept_txs`).

- Built from `git archive 70119e5` into a fresh target dir, with `CARGO_INCREMENTAL=0`, release
  profile. The target dir was deleted after the binaries were copied out.
- Binaries: `scratch/auditor/rust-70119e5/{geth,evm}`. sha256 prefixes: geth `131419f29db3c85a`,
  evm `0ffa5b23d78cf5b4`.

**Oracle.** `gobin/geth` (GoQuorum 24.4.1, go1.20.14).

The machine was loaded throughout (1-minute load average 18–55), so the footprint numbers
below are indicative only.

## Summary, ranked

| # | Kind | Finding | Owner |
|---|---|---|---|
| — | wrong result (wrong block, state or answer) | **None found.** Wherever Go and Rust were in the same network, they agreed on every block hash, state root, receipt and private state root at every compared height | |
| W-3 | **wrong behaviour** (sent as an interim message) | I-QBFT-CONTRACT with 2 Go + 2 Rust validators **stalls at block 20**, the transition to `validatorselectionmode: contract`. Go+Go passes the same row. The Rust validators log `BFT: invalid validator smart contract err=no contract caller` and `Block sealing failed err=no contract caller`. Cause: `bin/geth` never gives the istanbul config its `ContractCaller` (Go: `cfg.Istanbul.Client = ethclient.NewClient(client)`, `cmd/utils/flags.go:2273`). The net_diff scenario `net_contract_validators_mixed` injects its own `ChainCaller`, so it does not see this. Fixed when: I-QBFT-CONTRACT (Go A, Rust B) passes | `bin/geth` wiring (chain agent) |
| H-2 | behaviour differs from Go, still open | `--raft` is still accepted and ignored (`warn_unported_flags`). D4 phase C cannot mint | `bin/geth` (chain agent) |
| M-4 | missing feature | `admin_importChain` / `admin_exportChain` (Go `eth/api.go`, eth service admin API) do not exist: `the method admin_importChain does not exist/is not available` | geth RPC wiring |
| M-5 | missing feature (observable answer differs) | `debug_getBadBlocks` returns `[]` after the Rust node rejected a block. Go returns the rejected block in the same probes (bad-block drop: Go 1, Rust 0; validator contract: Go 1, Rust 0) | core / ethapi |
| M-3 | missing feature | Raft not ported (unchanged) | raft owner |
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

- **D4-raft fails.** Phase B differs only on `raft_role`, `raft_leader` and `raft_cluster`, which do not exist. Phase C does not mint, so D does not see the same head. Phase E passes.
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
| Bad-block peer drop (`peering.py baddrop`) | PASS | **PASS** | See below |
| Tx propagation both ways, incl. private tx and PMT (`txprop.py`) | PASS | **PASS** | See below |
| Handshake rejection, seen from Go (`peering.py handshake`) | PASS | **PASS** | See below |
| QBFT validator contract, live sync (`peering.py valcontract`) | PASS | **PASS** (the follower path) | See below. The *validator* path of contract mode is W-3 |
| Node permissioning (`peering.py permnodes`) | PASS | **PASS** | See below |
| snap/1 serving to a Go snap client | — | **PASS** | I-SYNC-SNAP Rust→Go above |
| Ethash (`ethash.py`, chain from `ethashgen`) | Go is the reference | **PASS** | See below |

**Sync through a reorg.**
- Setup: the Go source holds forkgen chain a (30 blocks). Rust full-syncs to 30. The source then imports chain b (a heavier fork from 10, to 40) and seals one block on b, whose announcement starts the sync.
- Result: Rust follows to 42 with the source's hash, and its canonical hashes 1..42 equal the source's.

**Bad-block peer drop.**
- Setup: the ADD-gas mutant is the only signer. Fresh Rust and Go nodes each have only the mutant as peer.
- Rust stops where Go stops (block 2, same hash).
- Over the following 120 s neither node is connected to the mutant for a single poll; Rust drops the peer as Go does.
- Rust's `debug_getBadBlocks` is empty where Go's has the block (M-5).

**Tx propagation both ways, including a private tx and a PMT.**
- Setup: node A seals live blocks and is then stopped. B full-syncs and so accepts txs. After that no one seals.
- Directions: Go A → Rust B and Rust A → Go B.
- What arrives on the other node, with equal from, to, nonce, input, v, r and s: a public transfer, a private tx (v = 0x25/0x26) and, with `--privacymarker.enable`, a PMT to `0x…7a`.
- Each tx has a fresh hash, so a reused nonce cannot count as an arrival.
- Side observation: Go's doSync accepts txs only when the synced head is less than a month old. A phase with an old chain turned out uninformative, because A sealed a fresh block on `miner_start`.

**Handshake rejection, seen from Go.** Go dials the Rust node.
- Control: Go keeps the peer.
- Wrong network id: Go drops it with `network ID mismatch: 2027 (!= 2026)`.
- Wrong genesis: Go drops it with `genesis mismatch`.
- Petersburg/Istanbul moved to block 5: Go drops it with `fork ID rejected: local incompatible or needs update`.
- These are the same reasons Go gives to a Go peer.

**QBFT validator contract, live sync.**
- Setup: a QBFT chain sealed by Go node0 in header mode. The followers' config switches at block 5 to a contract.
- With contract c1 returning `[node1]`: Rust stops at exactly Go's head and hash (25).
- With contract c2 returning `[node0]` (control): both follow the sealer.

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
| Sync mode forced | Go 24.4.1 forces `full` only with privacy enabled or the qlight client; Rust has the privacy case (`run.rs:86`). Go has no istanbul-specific force. Raft mode (no downloader loop, `acceptTxs` = 1) is moot until raft exists |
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
- **W3 dry runs.** See STATUS. RUNS=1, FORCE=1, on a loaded machine.

## E. Not done in this round

- Go → Rust snap sync, raft and qlight: not implemented, not run.
- `eth_gasPrice` with `--miner.gasprice 0` (the Go sanitiser): not probed.
- A full footprint decision run: the machine was never quiet.
