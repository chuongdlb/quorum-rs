# Audit 3: first candidate runs of the Rust node, protocol-level probes

Auditor: opus-high, no subagents. Date: 2026-12-02.

**Candidate.** quorum-rs `bc30e6f`, built by the auditor from `git archive bc30e6f` into a fresh
target dir (`scratch/auditor/target-r3`, release profile).

- Binaries: `scratch/auditor/rust-bc30e6f/{geth,evm}`.
- sha256 prefixes: geth `2dbe75efca50e700`, evm `4026d7376f04c4cc`.

**Oracle.** `gobin/geth` (GoQuorum 24.4.1, go1.20.14).

The machine was heavily loaded throughout, with a 1-minute load average of 25–80.

## Summary, ranked

| # | Kind | Finding | Owner |
|---|---|---|---|
| — | wrong result (wrong block, state or answer) | **None found** | |
| W-2 | **wrong behaviour** (sent as an interim message) | On IBFT/QBFT, `geth --mine` with no `--miner.etherbase` and no keystore account exits with `Fatal: Failed to start mining: etherbase missing`. Go starts mining: `eth/backend.go:214-217` forces the etherbase to the node-key address for Istanbul, IBFT and QBFT configs, even when `--miner.etherbase` is given. Rust (`bin/geth/src/ethereum.rs`, at `bc30e6f` and at HEAD `109ef9f`) has no equivalent. Bench W3-ibft and W3-qbft cannot run for Rust. Compat C passes only because `check.py` gives an etherbase. Fixed when: W3-qbft starts and seals with the bench flags, and a unit test asserts that the etherbase equals the node-key address on istanbul configs | `bin/geth` (chain agent) |
| H-2 | **behaviour differs from Go** (a hazard, not a wrong result) | With `--raft`, the Rust node logs `Ignoring flags that are not supported …` and runs as a node that accepts transactions but never mints. On D4 it accepted 304 txs into the journal. Go runs raft. Reason for the class: nothing wrong is written, but an operator gets a silently non-functional node. It should refuse to start. Fixed when: `geth --raft` on D4 exits non-zero until raft is ported | `bin/geth` (chain agent) |
| M-1 | missing feature, blocks every interop row | The Rust node registers no p2p subprotocols. RLPx and the devp2p hello with Go succeed, then Go drops the peer with `useless peer` (both logs, `scratch/auditor/r3-p2pcheck`). `admin_nodeInfo.protocols` is `[]` where Go has `eth`, `snap` and, on IBFT/QBFT, `istanbul`. This is the only differing answer in compat phases B, B′ and D on 10 of 11 datadirs | eth / networking (eth handler, snap, istanbul protocol registration in `bin/geth`) |
| M-2 | missing feature | `debug_privateStateRoot` does not exist (`-32601`) | geth RPC wiring (chain agent) |
| M-3 | missing feature | Raft is not ported (D4 phase C cannot mint; no `raft_*` methods) | raft owner |
| V-5 | vacuous test, still open | `calc_difficulty_basic_tests` passes when the fixture is missing (AUDIT-2) | evm agent (as assigned) |
| F-1 | footprint, indicative only | W4 import: Rust peak RSS is 0.51–0.53 of Go's, so it fails 0.50 by a small margin. The CPU ratio cannot be judged on this machine (below) | storage agent (profiling) |

**H-1 (AUDIT-2) is fixed** by `b903142`, and the fix was verified independently:

- The replay probe was rebuilt at `bc30e6f` with its explicit `install_vm_fetcher()` call
  removed, so the hook comes only from `set_p` via `initialise_connection`.
- It replayed the I-PRIV PMT chain as n0, n1 and the non-party n2.
- All C lines are equal (266/266) and there are no K-class differences. Go reads the Rust
  databases identically. proot 23, extraroot 20, receipts 61, trienode 139/89.
- In round 2, the same replay without the hook diverged at block 45.
- Evidence: `scratch/auditor/r3-h1/results.json`.

## A. Candidate runs

### A.1 Compat (`compat/run_all.py --candidate rust-bc30e6f`)

Results: `compat/candidate/rust-bc30e6f/*.json`.

`check.py` reduces `admin_nodeInfo` to `id`, the enode pubkey, and the **sorted list of
protocol names**. It does not normalise the protocol list, so an empty list is a failure.

| Datadir | A (oracle) | B static | B′ no triecache | C extend ≥10 (Rust mines) | C2/D Go reads Rust's writes | D reexec same hash | E Go extends | Verdict | First failing check |
|---|---|---|---|---|---|---|---|---|---|
| D1 clique + freezer | = | nodeInfo only | nodeInfo only | ✓ 100150→100161 | nodeInfo only | ✓ | ✓ | FAIL | `admin_nodeInfo.protocols` [] vs [eth, snap] (M-1) |
| D2 qbft full+snap | = | nodeInfo only | nodeInfo only | ✓ 164→184 | nodeInfo only | ✓ | ✓ | FAIL | M-1 (expects eth, istanbul, snap) |
| D3 ibft | = | nodeInfo only | nodeInfo only | ✓ | nodeInfo only | ✓ | ✓ | FAIL | M-1 |
| D4 raft | = | raft_role/leader/cluster missing + M-1 | same | ✗ no minting | head 449 vs 450 (Go minted the journal txs) | ✓ | ✓ | FAIL | M-3 (not implemented), H-2 |
| D5 private + PE | = | nodeInfo only | nodeInfo only | ✓ incl. private calls | nodeInfo only | ✓ | ✓ | FAIL | M-1 |
| D6 MPS | = | nodeInfo only | nodeInfo only | ✓ incl. private calls | nodeInfo only | ✓ | ✓ | FAIL | M-1 |
| D7 qbft archive | = | nodeInfo only | nodeInfo only | ✓ | nodeInfo only | ✓ | ✓ | FAIL | M-1 |
| D8 qbft no snapshot | = | nodeInfo only | nodeInfo only | ✓ | nodeInfo only | ✓ | ✓ | FAIL | M-1 (expects eth, istanbul) |
| D9 unclean | = | nodeInfo only | nodeInfo only | ✓ | nodeInfo only | ✓ | ✓ | FAIL | M-1 |
| D9b unclean + snap | = | nodeInfo only | nodeInfo only | ✓ | nodeInfo only | ✓ | ✓ | FAIL | M-1 |
| D10 keystore + tx journal | = | nodeInfo only | nodeInfo only | ✓ journal txs mined | nodeInfo only | ✓ | ✓ | FAIL | M-1 |

"nodeInfo only" means the diff list has exactly one entry: `admin_nodeInfo`, protocols. The
diff limit is 10, so the list is complete.

On every datadir except D4, the Rust node does all of the following:

- answers the whole RPC script like Go, on its first open of the Go database (B), with
  `DatabaseVersion` unchanged, and again with the trie cache removed (B′);
- mines at least 10 blocks with all its transactions at status 1, on clique, IBFT and QBFT,
  including private transactions on D5 and D6 (C);
- leaves a database where Go's `snapshot traverse-state` passes, Go answers the script exactly
  as the Rust node did after its own restart (C2 vs D), and a Go re-import of the Rust-mined
  blocks gives the same hashes;
- is followed by Go, which extends the chain again (E).

### A.2 Interop rows, Rust as a candidate

The adapter is `interop/adapters/rust.py`, written by the auditor. It uses the Go flags
unchanged, and the Rust p2p listener honours `[Node.P2P] ListenAddr` (checked with `lsof`:
127.0.0.1 only).

The frozen harness `a77d6db7…` was used. Results are in `interop/candidate/rust-bc30e6f/`.

| Row | Started | Stops at | Missing piece (owner) |
|---|---|---|---|
| I-CLIQUE (Go A, Rust B) | 15:57 | `harness-step` peering: Rust n2B/n3B peer only with each other. Go drops them as useless peers | M-1 (eth handler) |
| I-SYNC-FULL Go → Rust | 16:01 | source imports 3,000 blocks; the Rust syncer stays at head 0 (stall 300 s) | M-1 + downloader wiring |
| I-SYNC-FULL Rust → Go | 16:06 | the **Rust source imports all 3,000 W4 blocks** (PASS `source-head>=3000`); the Go syncer stays at 0 | M-1 |
| I-GUARD (mutant A, Rust B) | 16:11 | guard live (referee 2, mutant 63); candidate head 0 ≠ referee 2 → FAIL `candidate-stops-where-go-stops` | M-1 |
| I-QBFT (Go A, Rust B) | 16:13 | peering, as I-CLIQUE | M-1 |
| I-IBFT (Go A, Rust B) | 16:15 | peering, as I-CLIQUE | M-1 |

These rows were not run: I-RAFT (M-3), I-QLIGHT (not ported), and I-PRIV, I-MPS and
I-SYNC-SNAP (each needs M-1 first). Each row is re-run when its owner commits M-1.

### A.3 Re-run at HEAD `109ef9f`

The re-run was made after the eth protocol manager landed in `crates/eth` (`20611a5`,
`732419d`, `e6e290f`). The binary was built from `git archive 109ef9f` into a fresh target
dir: geth `39eee6fe9759e6f8`, evm `b1b6e5dcc5ab5c43`.

**Compat:** identical outcome on the 10 non-raft datadirs. The only differing answer is
`admin_nodeInfo.protocols` in B, B′ and D; C, D reexec and E pass. Results are in
`compat/candidate/rust-109ef9f/`. D4's oracle phase A did not start in the parallel run: the
raft port is fixed per datadir, and another D4 check directory, not started by the auditor,
appeared in `datadirs/check` at the same time. D4 was re-run alone (see the STATUS table).

**I-CLIQUE:** stops at peering, unchanged. `bin/geth` at HEAD does not use `quorum-eth`, so the
node still registers no subprotocols. The other rows were stopped by PID, because they cannot
differ until that wiring lands.

**W-2:** reproduced at HEAD.

## B. Protocol-level probes

### B.1 Tx pool admission and miner ordering (`probes/miner/pool_miner.py`, `txgen/`)

**Setup.** There are two single-signer clique nodes, one per implementation, with the miner
stopped. Each gets the same 37 raw transactions, signed by Go code, in the same order.

**What the battery covers:**

- duplicate;
- replacement at equal price;
- gas price 1 (Quorum: `Gas price not 0`);
- intrinsic gas too low;
- gas above the block gas limit;
- 64 KiB + 1 data (oversized) and 60 KiB (accepted);
- a nonce gap;
- insufficient funds;
- unprotected (pre-EIP-155) over RPC;
- wrong chain id;
- contract creation;
- interleaved senders with an out-of-order nonce;
- a 45 M-gas transaction.

Then `miner_start`.

**Results:**

| Run | Admission (accept/reject and error text) | Pool content | Mined blocks (tx order, roots, receipts) | Go imports the chain |
|---|---|---|---|---|
| Go vs Go (control) | equal | equal | equal | both |
| Go vs Go, B's ordering txs shuffled (negative control) | equal | equal | **differ** (the probe sees order) | both |
| **Go vs Rust** | **equal, including every error text** | **equal** | **equal** (27 txs in one block, same order, same state and receipts roots, gas limit 700,000,000 on both) | both |

**Not covered:** all transactions fit in one block (Quorum's gas floor and ceiling are 700 M),
so splitting across blocks is not exercised. Gas-price-enabled chains, permission hooks
(`CheckAccountPermission`), private transaction size limits, and journal reload were not
probed.

### B.2 Private transactions and PMTs mined by each implementation (`probes/miner/pmt_probe.py`)

**Setup.**

- Genesis: single QBFT validator, privacy enhancements and privacy precompile from block 0,
  `--privacymarker.enable`, and a fresh mock PTM per node.
- Sequence:
  - private deploys with privacyFlag 0 and 1 (`privateFor` C);
  - a public transfer;
  - a private `set` on each contract.

**Go vs Go control:** everything equal. Go's re-import (archive) reads the same private
roots.

**Go vs Rust:**

- Every transaction hash is equal.
- The PTM request logs are equal line for line, full lines with bodies, once Go's three extra
  start-up requests (a second `/upcheck`, `/version`, `/version/api`) are dropped.
- Per block: tx lists, state roots and receipts roots are equal.
- Private and public receipt statuses are equal, and private slot 0 is equal (0x4d) for both
  contracts.
- Go imports the Rust-mined chain using the Rust node's PTM store, and gets the private roots
  that the Go-mined chain has at every block with transactions.
- The only failing comparison is the Rust node's own `debug_privateStateRoot`, which does not
  exist (M-2).

### B.3 Mixed Go/Rust IBFT/QBFT network test: vacuity check

The test is `crates/istanbul/src/tests/net_diff.rs`. The checks were run at `bc30e6f` in the
auditor's copy, and the source was restored afterwards (`diff` against the original is empty).

| Variant | `net_ibft_mixed` | `net_qbft_mixed` |
|---|---|---|
| unmutated | ok | ok (24.8 s for both) |
| M1: the Rust backend never posts its proposal (`seal` skips `RequestEvent`) | FAIL `no block authored by a Rust validator` | FAIL, same |
| M2: Rust validators drop every consensus message, so they only import blocks | FAIL `timeout waiting for height 8: heights [0,0,0,0]` (two Go validators of four cannot reach quorum) | FAIL, same |

The test is not vacuous for "Rust never proposes" or "blocks only copied from Go".

Scope note: its miner loop is harness code. It builds the header and calls `seal`; it does not
use `crates/miner`. So it shows the consensus engine interoperates, not the Rust miner.

### B.4 Validator selection through a contract: probe still uninformative

The transition in `genesis-qbft4contract.json` was moved to blocks 1, 5, 10 and 15 (the
chain was produced with 20), and the 148-block chain was replayed.

- Go `import` and the Rust replay both accept every block.
- On a Go node opened on the imported database, `istanbul_getValidators` returns 4, 4 and 3
  validators at blocks 5, 25 and 148. That is the same with the unmodified genesis
  (transition at 20) and with the transition moved to 1.
- So, on this chain, the configured transition block changes neither Go's acceptance nor its
  reported sets. This is an observation; the mechanism in Go was not traced.

A case where Go rejects was not constructed. Candidates:

- a single-validator genesis where the header validators and the contract's validators
  disagree about node 0;
- a live Go node verifying blocks it receives by sync (needs M-1).

Proposer order is not enforced by header verification; B.3 covers proposing
interoperability.

### B.5 Weak assertions in ported tests since `67afb6a` (sample)

The sampler is `probes/weaktests/compare_asserts.py`. It counts the checks in each Go test or
Go test helper, and in its same-name Rust port, then ranks the pairs by ratio.

**Coverage:**

- core: state_transition, tx_pool, blockchain, sethead and repair (256 pairs);
- miner: worker, miner;
- eth fetchers: tx, block.

**Read by hand:** the lowest-ranked consensus-relevant pairs:

- the state-validation empty/wrong-MR tests;
- `TestEIP155Transition`;
- `TestInvalidTransactions`;
- `testAdjustInterval`.

In each, the Rust port asserts the same outcomes. The checks sit in helpers (`assert_fails`,
`assert_err`, `check_errors`), or Go's extra `t.Fatal(err)` calls guard setup steps that Rust
`unwrap`s.

**Not ported:** `TestTransactionNegativeValue` has no Rust port, and none is possible: U256
and RLP cannot express a negative value.

**Result:** no weak assertion was found in the sample. Not every pair was read; the low
ranks in the block fetcher (`sequential_announcements` and others) were not read.

### B.6 Not probed in this round

These need the eth handler (M-1):

- eth handler, fetchers and downloader against Go: sync both ways, reorg during sync,
  bad-block peer drop;
- forkid and handshake rejection;
- tx propagation;
- snap/1 serving.

ethash PoW and rewards were not probed:

- `ethereum-tests` BlockchainTests are all `NoProof`. They check rewards, but not PoW.
- The real-PoW check is Go's mainnet-header vector in the ported ethash tests.
- A Go-made ethash chain needs a DAG (about 1 GB, several minutes); it was not built.

## C. Footprint

**Decision run.** `bench/run_candidate.sh GO_BINDIR RUST_BINDIR [OUTDIR]` (with
`bench/verdict_table.py`) builds nothing and interleaves Go and Rust, 5 runs each, over
W2a W2b W1 W4 W3-clique W3-ibft W3-qbft (`WORKLOADS` to change).

- `run.py` records user+sys CPU, peak RSS per process, and load and top processes before and
  after each run.
- `compare.py` applies the 0.50 rule. It discards runs started at 1-minute load > 2.0, and
  marks the session INVALID when Go's own spread exceeds the noise gate.
- The script refuses to start above `LOAD_MAX` (2.0) unless `FORCE=1`.
- Output: per-workload JSON, `verdicts.json`, and the table `verdicts.md`.
- Smoke-tested: it refused at load 40.7, and a forced run with `RUNS=1` of W2a and W4 produced
  the table.

**Dry run of every default workload against Rust `bc30e6f`.** One run each, through `run.py`;
W1 used 3 files and W3 used 40 s.

| Workload | Functional digest | Note |
|---|---|---|
| W1, W2a, W2b, W4, W3-clique | equal to Go | |
| W3-ibft, W3-qbft | **differs** | The Rust node exits at start (W-2). The decision run will report FAIL for these two until W-2 is fixed, which is the correct verdict |

**Indicative ratios, on a loaded machine (load 37–80), W4 import of 3,000 blocks.** Digests
were equal on every run: the export equals the input, and Go's dump of the Rust database is
identical.

| Session | Go CPU s | Rust CPU s | CPU ratio max(R)/min(G) | Go peak RSS | Rust peak RSS | RSS ratio |
|---|---|---|---|---|---|---|
| 3 runs | 13.28–13.53 | 12.75–15.67 | 1.18 | 360.5–362.9 MB | 174.0–184.4 MB | 0.511 |
| 5 runs | 13.49–22.77 (bimodal) | 7.41–8.30 | 0.615 (Go spread 1.69: INVALID) | 359.5–362.9 MB | 177.0–191.7 MB | **0.533** |

RSS is stable across sessions at about 0.51–0.53 of Go, just above the 0.50 threshold.
Rust's CPU moved between 7.4 and 15.7 s across the two sessions, so CPU cannot be judged on
this machine. W2a (1 run, forced): CPU 0.28, RSS 0.02.

## D. Leftover Go+Go controls

All of these ran on the frozen harness `a77d6db7`, in two lanes, on 2026-12-02 between 16:37
and 16:54:

| Control | Result | Runtime |
|---|---|---|
| ctl-I-IBFT | PASS | 651 s |
| ctl-I-QBFT-CONTRACT | PASS | 649 s |
| ctl-I-SYNC-SNAP | PASS | 110 s |
| ctl-I-PRIV | PASS | 64 s |
| ctl-I-MPS | PASS | 62 s |
| neg-mutant-I-SYNC-FULL-2 | FAIL (stall) | 315 s |

`interop/controls/README.md` lists 21 results, all as expected.

Still open: `ctl2-*` re-runs, on the frozen harness, of the positive controls that ran on
earlier harness versions.
