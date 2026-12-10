# Audit 2: worker code at quorum-rs c7f2fd7 (range 38f3ffc..c7f2fd7)

Auditor: `auditor` (acceptance owner). No crate code was changed. Every added file is under
`acceptance/`.

- **Audited tree:** `git archive c7f2fd7`, extracted to `$S/r2-src`. It covers the 52 commits
  of 38f3ffc..c7f2fd7: core blockchain, validator, processor, headerchain, tx_pool, forkid;
  consensus; clique; istanbul engines, backend and IBFT/QBFT cores; eth/65+66; snapshot.
- **Build:** the fresh target dir `$S/target-r2`. A fresh target dir per exported tree avoids
  the AUDIT-1 stale-artifact hazard.
- **Not audited:** commits after c7f2fd7 (7618221..251916d at the time of writing). They
  include a `geth` binary, the ported blockchain/sethead/repair/tx_pool tests and snap/1.
- **Go spec:** `$Q` = `/Users/henry/source/quorum` at 5ffacc48, read only. Go helpers were
  built with `go build -overlay` into `$S/gobin-extra/`.

Shorthands: `$S` = `/Users/henry/source/quorum-rs-toolchain/scratch/auditor`, `$G` = Go
`geth` (`gobin/geth`), `$DD` = fresh extracts of `$S/datadirs/*.tar.gz` (never the archives).

## Summary (ranked: wrong result first)

None of the probes on real Go data found a wrong result. Every Go chain was re-executed block
by block through the Rust `BlockChain`, with the real engine, into a fresh database: all 11
datadirs, a 4-validator Go QBFT chain with a validator contract, a Go chain with privacy
marker transactions and privacy enhancements (replayed as both parties and as the
non-party), a reorg, a side chain, and two SetHeads. In each case the Rust database equals the one Go builds from the same blocks, key
class by key class, and Go reads it back identically.

| # | Severity | Crate | Finding |
|---|---|---|---|
| — | wrong result | — | **None found.** R-1 to R-5 below. |
| V-5 (AUDIT-1), still open | vacuous test | consensus | `calc_difficulty_basic_tests` (`crates/consensus/src/ethash/tests.rs:287-293`) still prints `skipping` and passes when `BasicTests/difficulty.json` cannot be read. This is the only fail-open path found in the test files of the six crates. Every other skip is the printed `QUORUM_NO_GO_ORACLE=1` opt-out (section 1) |
| T-1 | weak test (reproducibility) | eth | `tests/go_vectors.rs` (2 of 4 tests) **fails at c7f2fd7**. The test runs a Go oracle binary outside the repo (`gobin/ethvec`). That binary has since been rebuilt for the snap/1 work and now emits 10 `snap/*` messages, so at c7f2fd7 the counts differ (43 vs 33) and `snap/AccountRange` is unknown. The test fails loudly, so rule 11 is not broken, but the evidence cannot be reproduced at a fixed commit. |
| U-1 | missing tests at c7f2fd7 (F-UNIT) | core, istanbul | At c7f2fd7, 270 of the 305 Go `core` tests have no same-named Rust test, among them all of `blockchain_test`, `blockchain_sethead_test`, `blockchain_repair_test`, `blockchain_snapshot_test`, `tx_pool_test`, `block_validator_test`, `headerchain_test`, `state_processor_test` and `core/mps`. Istanbul `TestVoting`, `TestSaveAndLoad`, `TestJustify*`, the handler tests and the `TestSeal*` tests are also missing. Commits after c7f2fd7 port most of these (67afb6a, d4ab8e5, ae3e612, b736e5f); they are not audited here. R-1 to R-5 cover import, reorg, side chain and SetHead independently. |
| H-1 | hazard, undeclared (no wrong result in a shipped path). **Owners: `quorum-private` / `quorum-vm`.** Either make PTM initialisation install the hook (`initialise_connection` calls `install_vm_fetcher`), or make the precompile fail loudly (log at Error, as Go does) when no fetcher is installed. **The fix is shown by a test** that does only `initialise_connection` (no explicit install) and then imports the I-PRIV chain: the private roots must equal Go's at block 45, as `probes/replay/replay_priv_chain.py` checks without the probe's explicit `install_vm_fetcher()`. A second test asserts that the missing-fetcher path logs or errors | private, vm | The privacy-marker precompile reaches the PTM through a global hook. The hook must be installed separately (`quorum_private::install_vm_fetcher()`); initialising the PTM connection is not enough, though it is in Go, where the precompile reads `private.P`. Without the hook, every PMT is skipped **silently**: `fetch_private_transaction` returns `Err("private transaction manager not available")`, the precompile turns that into `Ok(empty)`, and nothing is logged. Go logs `Failed to retrieve inner transaction` at Error level. The private state then diverges from Go at the first PMT (R-6: block 45 of the I-PRIV chain). At c7f2fd7 no binary exists. At HEAD, `bin/geth` installs the hook in `make_config_node`. Any other embedder (tests, tools) must remember to install it |
| N-1 | not a finding (byte order of Go map iteration) | types, snapshot | Two kinds of values differ in bytes from Go's but not in content: stored MPS receipts (`PSReceipts`) and the snapshot journal. Go writes these lists in Go map iteration order, which is random; Rust writes them sorted. Two Go imports of D6 already differ from each other on 2 of the 10 receipts. Go decodes the Rust values, loads the Rust journal and verifies the state. Worth one line in the README's "Known differences". |

Missing-function check (mechanical symbol comparison, section 2): no undeclared gap. Every
ABSENT name has an equivalent: `Packet66<T>`, `ProposerPolicy::new_round_robin`,
`BlockChain::new_multitenant`, `ethash::Mode`. The exceptions are snap/1, which is known (M-1)
and landed in 251916d, and Go test helpers and mocks.

M-3 (AUDIT-1) is confirmed fixed at c7f2fd7: `cargo test -p quorum-state` gives 45 + 6 passed,
0 ignored.

## 1. Tests at c7f2fd7

Run with `CARGO_TARGET_DIR=$S/target-r2 cargo test -j 4 -p <crate>` in `$S/r2-src` (log:
`$S/r2-tests.log`):

| Crate | Passed | Failed | Ignored |
|---|---|---|---|
| quorum-state | 51 (45 unit + 6 go_interop) | 0 | 0 |
| quorum-core | 54 | 0 | 0 |
| quorum-consensus | 25 | 0 | 0 |
| quorum-clique | 9 | 0 | 0 |
| quorum-istanbul | 58 | 0 | 0 |
| quorum-snapshot | 59 | 0 | 0 |
| quorum-eth | 2 | **2** (T-1) | 0 |
| all 7 crates | 258 | 2 | 0 |

There is no `#[ignore]` in core, consensus, clique, istanbul, eth or snapshot. Every early
`return` in the test files of these six crates was read.

- They are either the printed `QUORUM_NO_GO_ORACLE=1` opt-out (`oracle_disabled(...)`,
  `oracle()`; without it, a missing oracle or archive fails by `assert!`), or control flow
  inside helpers (mock servers, iterators).
- One exception remains: V-5. The ethash difficulty fixture test still passes when the
  fixture is missing.
- Only the fail-open paths were reviewed. The tests were not judged for weak assertions,
  except T-1.

## 2. Missing functions (symbol comparison)

`acceptance/tools/symtool/match.py` compares Go exported symbols with the Rust sources (output
in `$S/r2-sym/*.tsv`):

| Go package | ok | ABSENT | ABSENT names, and their resolution |
|---|---|---|---|
| core | 239 | 9 | `NewMultitenantBlockChain` = `BlockChain::new_multitenant`; four Quorum error vars (texts present in `error.rs`); `PrivateMessage`; `TxStatus*` (les, node level) |
| consensus/ethash | 41 | 8 | `Mode*` = `ethash::Mode` enum; difficulty-calculator vars (API shape) |
| consensus/clique | 30 | 0 | |
| consensus/istanbul (+backend, ibft/qbft core and engine, validator, types, common) | 223 | 3 | `NewRoundRobinProposerPolicy`/`NewStickyProposerPolicy` = `ProposerPolicy::new_*`; `ProposalSelector` (type alias) |
| eth/protocols/eth | 106 | 22 | `*Packet66` = generic `Packet66<T>`; `*RLPPacket` = `RawList`; `Decoder` (Go interface); `ExpectPeerMessage` and `ExpectRequestHeadersByNumber` (Go test helpers); qlight dependencies |
| eth/protocols/snap | 27 | 34 | the whole protocol (known M-1; snap/1 landed after c7f2fd7 in 251916d, not audited) |
| core/state/snapshot | 24 | 0 | |
| core/forkid | 7 | 0 | |
| core/mps | 77 | 9 | gomock mocks only |

Go test functions without a same-named Rust test (U-1): core 270/305, istanbul 16/60,
eth/protocols/eth 2/13 (`TestGetNodeData65/66`), core/mps 16/16. Ethash, clique, snapshot and
forkid have none missing.

## 3. Independent probes on real Go data

### R-0 rawdb sweep at c7f2fd7: identical (brief item A)

The fix for W-1 changed `ListDecoder::next`, which every rawdb accessor uses. The P-1 sweep
was re-run at c7f2fd7 (`$S/target-r2/release/audit-rawdb-sweep`, from
`probes/rawdb-sweep`) on fresh extracts of all 11 datadirs. Every output is byte-identical to
the Go sweep `$S/sweep/<id>.go.tsv`:

| Datadir | Lines |
|---|---|
| D1 | 5,407,287 |
| D2 | 8,753 |
| D3 | 8,754 |
| D4 | 19,558 |
| D5 | 9,405 |
| D6 | 9,566 |
| D7 | 13,407 |
| D8 | 8,732 |
| D9 | 9,815 |
| D9b | 9,829 |
| D10 | 133,979 |

Nothing that Go accepts is rejected. Outputs: `$S/sweep-r2/`.

### R-1 Re-execution of every Go datadir through the Rust BlockChain

Probe: `probes/replay` (`audit-replay`, `run_replay.py`). For each datadir:

1. Go exports its chain (`geth export`).
2. Rust re-executes it into a fresh database:
   - `BlockChain::new` with the chain's real engine (clique, istanbul backend, or ethash full
     faker for raft, as Go);
   - archive mode, preimages recorded, tx lookup limit as Go's default;
   - snapshots on or off as the datadir's spec says;
   - for D5 and D6, the mock PTM serves the datadir's own store.
3. Go re-imports the same file into a fresh database (`geth init` + `geth --gcmode archive
   import`, with the same flags).
4. Both databases are swept and compared:
   - C lines (each canonical block's header, body, TD, receipts and tx lookups, decoded);
   - K lines (every key and value) by class.
5. Go reads the Rust-written database:
   - the Go sweep of it must equal the Rust sweep;
   - Go's `export` of it must equal the input file byte for byte;
   - with snapshots on, Go `snapshot verify-state` runs on a copy.

Results (`$S/r2-replay/results.json`; D1 in `$S/r2-replay-d1/`):

| Datadir | Blocks inserted by Rust | C lines equal | K keys equal | K differing | Go reads Rust DB | Go export of Rust DB | Go verify-state |
|---|---|---|---|---|---|---|---|
| D1 clique + freezer | 100,150 / 100,150 (831 s; Go 989 s) | 800,607 = | 93,980 each of header/body/receipts/td/canon, plus all state classes | 6,171 blocks in LevelDB only on Go's side (freezer timing, below); journal (N-1) | identical | = | OK |
| D2 qbft | 163 / 163 | 1,256 = | 12,174 | journal (N-1) | identical | = chain.rlp | OK |
| D3 ibft | 163 / 163 | 1,256 = | 12,325 | journal (N-1) | identical | = | OK |
| D4 raft | 449 / 449 | 3,000 = | 29,159 | journal (N-1) | identical | = | OK |
| D5 private + PE | 201 / 201 | 1,420 = | 12,697 | journal (N-1) | identical | = | OK |
| D6 MPS | 213 / 213 | 1,468 = | 12,804 | journal; 10 receipts (N-1) | identical | = | OK |
| D7 qbft archive | 163 / 163 | 1,256 = | 12,146 | journal (N-1) | identical | = | OK |
| D8 qbft, no snapshot | 163 / 163 | 1,256 = | 12,288 | none | identical | = | n/a |
| D9 qbft unclean | 154 / 154 | 1,220 = | 12,225 | none | identical | = | n/a |
| D9b unclean + snapshot | 2 / 2 | 12 = | 85 | none | identical | = | OK |
| D10 W4 chain | 3,000 / 3,000 | 24,007 = | 251,670 | journal (N-1) | identical | = | OK |

D1 note: C lines cover every canonical block, read through each side's own freezer and
LevelDB, and all 800,607 are equal.

- 6,171 blocks (header, body, receipts, TD, canonical hash) are still in LevelDB in Go's
  re-import, but already in the freezer in Rust's.
- Go's freezer moves blocks in a background loop on a timer. When the import stopped, Go had
  frozen fewer of the blocks older than 90,000 than Rust had.
- Where the data sits differs; what is read back does not. Go reads the Rust database
  identically, and Go `export` of it equals the input file.
- The freezer files were not compared byte for byte.

The sweeps were deleted for disk space. Their sha256 values are in `$S/r2-sweep-shas.txt`:
the c7f2fd7 Rust sweep and the Go sweep of the original D1 are the same file (`0dec64fe…`),
and so are the Go and Rust sweeps of the Rust-written D1 (`f04b2026…`). They are regenerated
by `probes/replay/run_replay.py --ids D1-clique-freezer`.

The equal K classes are:

- every trie node (public and private, archive);
- private state roots (`proot`), private blooms;
- code, preimages, snapshot accounts and slots;
- tx lookups, receipts, TD, canonical hashes, head markers;
- the tx index tail, and clique snapshots.

Within one block, Rust therefore computes the same:

- public state root, receipt root, bloom and gas used;
- private state root of every block on D5;
- per-PSI roots on D6.

These match what Go computes from the same block. Header acceptance is shown by the inserted
count with no `FIRST-DIVERGENCE`.

The first replay of D2 differed on preimages (2,210 only in Go) and on the tx index tail. The
cause was the probe's cache config, not the port: Go `import` records preimages in archive
mode and starts the tx indexer. With the probe set as Go's `MakeChain` (commit 212d52e), both
classes are equal.

### R-2 Snapshot journal: equal to Go's except for Go's map order, and Go loads it (N-1)

The journal bytes differ on 8 datadirs. Decoded, with every list sorted, all are equal (129
diff layers, the same roots and the same account and storage sets; `$S/journal_cmp.py`). D9b's
journal (no diff layers) is byte-equal.

- Go `geth export --verbosity 4` on a copy of the Rust D2 database logs `Loaded snapshot
  journal diskroot=be60a7..10a0c9 diffhead=fe79b6..e7638f`. It does not regenerate.
- Go `snapshot verify-state` passes on every Rust database that has snapshots on.

D6 receipts: the 10 receipts that differ are the ones with `PSReceipts`.

- The values are equal after decoding with the PSI map entries sorted.
- Rust uses a `BTreeMap` (sorted). Go uses `convertPrivateReceiptsForEncoding`
  (`core/types/receipt.go:597`), which ranges over a map.
- The original Go datadir and a Go re-import agree on only 8 of the 10.

### R-3 Negative control: the replay rejects what Go rejects

The test is whether R-1 could pass by not validating. Tool: `probes/replay/tamper`, Go,
built with `-overlay`. It takes the W4 clique chain, changes one consensus field of block 50,
re-seals block 50 with the signer's key (so the seal is valid), and writes blocks 1–50.

| Field changed | Rust `insert_chain` | Go `import` |
|---|---|---|
| state root | `FIRST-DIVERGENCE 50 … invalid merkle root (remote …c2 local …c3)`; head 49 | `invalid block 50: invalid merkle root` (same values) |
| receipt root | `invalid receipt root hash`; head 49 | same error |
| bloom | `invalid bloom`; head 49 | same error |
| gas used | `invalid gas used (remote: 671519 local: 671518)`; head 49 | same error, same values |
| tx root | `transaction root hash mismatch`; head 49 | same error |

### R-3b Negative controls for Istanbul seals and the clique signer

The question is whether R-1 and R-5 could pass without verifying seals. Tool:
`probes/replay/sealtamper`, Go, built with `-overlay`. Committed seals are outside the
Istanbul header hash, so they can be changed without breaking the chain. Block N's committed
seals are changed, and blocks 1–N are written.

The chains used:

- the live 4-validator QBFT chain of R-5, at block 10 (header validators, 3 seals) and at block
  60 (contract validators, 2 seals);
- D3 (IBFT, 1 validator), at block 50.

For clique, `tamper -field signer` re-seals block 50 of W4 with node 1's key, which is not a
signer.

| Chain, block | Change | Rust | Go `import` |
|---|---|---|---|
| QBFT 10 / 60 | none (control) | accepted, head 10 / 60 | accepted |
| QBFT 10 | 3 → 2 seals (4 validators) | accepted | accepted (same rule: both agree) |
| QBFT 10 / 60 | 1 seal left | `invalid committed seals`, head 9 / 59 | `invalid block 10/60: invalid committed seals` |
| QBFT 10 / 60 | last seal = copy of first | `invalid committed seals`, head 9 / 59 | same |
| QBFT 10 / 60 | one seal byte flipped | `invalid signature`, head 9 / 59 | same |
| IBFT D3 50 | none (control) | accepted | accepted |
| IBFT D3 50 | 0 seals | `zero committed seals`, head 49 | same |
| IBFT D3 50 | seal byte flipped | `invalid committed seals`, head 49 | same |
| clique W4 50 | sealed by a non-signer | `unauthorized signer`, head 49 | same |

### R-4 Reorg, side chain and SetHead (blockchain insert/reorg/SetHead)

Tool: `probes/replay/forkgen`, Go `core.GenerateChain` plus clique sealing. From the W4
genesis it builds three branches, each with 4 transfers per block and recipients and amounts
that differ per branch:

- a.rlp: blocks 1–30;
- c.rlp: blocks 6–20 of a branch forked after block 5 (shorter, a side chain);
- b.rlp: blocks 11–40 of a branch forked after block 10 (longer, a reorg).

Both sides import them in the order a, c, b: Rust through `insert_chain` per file
(`audit-replay … a.rlp,c.rlp,b.rlp`), Go with `geth --gcmode archive import a.rlp c.rlp b.rlp`.

- Rust head: 30, then 30 after c, then 40 (`15b9d7…3e30b4`), the same as Go.
- C lines equal (324). Every K class is equal, including:
  - headers, bodies and receipts of all 76 blocks (side blocks included);
  - 41 canonical hashes and 160 tx lookups (those of the dropped branch removed);
  - 1,436 trie nodes, and TD.
- The journal differs only in order (N-1).
- The Go sweep of the Rust database equals the Rust sweep.

SetHead: the same chain (a, c, b), then Rust `BlockChain::set_head(n)` (`AUDIT_SETHEAD=n`)
against Go `debug_setHead(n)` on a running copy of Go's database:

- **n = 25** (inside branch B) and **n = 7** (below both fork points): C lines equal (204 and
  60).
- Every K class is equal, except three keys that the Go node service writes at startup:
  `DatabaseVersion`, `quorum155active` and `unclean-shutdown` (`eth.New`, not `BlockChain`).
  The journal differs only in order.

### R-5 A live Go 4-validator QBFT chain with a validator contract

The chain: 148 blocks, 6,000 txs. QBFT with committed seals from 4 Go validators, and
validator selection by contract from block 20. It was exported from the I-QBFT-CONTRACT smoke
run. Rust re-executes all 148 blocks with the istanbul backend (`$S/r2-xchain/qbft-contract`).

Limit of this probe: with the transition's contract address changed to 0x…dead, **both** Go
`import` and Rust accept the chain. Block import does not depend on the contract address here,
so R-5 shows agreement with Go but does not test contract selection. The live row
I-QBFT-CONTRACT checks contract selection through `istanbul_getValidators` on every node.

### R-6 Privacy marker transactions and privacy enhancements (a live Go chain)

These are not in the datadir corpus. The I-PRIV harness ran with `--keep` (Go + Go, 60
blocks):

- private deploys and calls with privacy flags 0, 1 and 3, in both directions;
- then 2 PMT deploys and 2 PMT calls;
- the mock PTM store was dumped by `ptm_multi.py --dump`.

`probes/replay/replay_priv_chain.py` re-executes the chain once as each node, through Rust
and through Go (`geth import` with `--ptm.url`), with `compat/mock_ptm.py` serving that
node's share of the store.

Each run (results in `$S/r2-xchain/priv2/results.json`):

| As node | PTM txs it is party to | Rust inserted | C lines | K classes | Go reads Rust DB |
|---|---|---|---|---|---|
| n0 (party) | 26 | 60 / 60 | 266 = | all equal, including 23 private roots, 20 privacy-metadata roots (`PSR2PMDR…`), 139 trie nodes, 61 receipts and 60 private blooms | identical |
| n1 (party) | 26 | 60 / 60 | 266 = | all equal (same counts) | identical |
| n2 (non-party) | 0 | 60 / 60 | 266 = | all equal (23 private roots, 89 trie nodes) | identical |

The Go reference re-import of n0 is also equal to the live n0 node's own database (C lines
and every class), so the reference is faithful to the running network.

Negative control, by accident: the first run of this probe did not install the PMT hook (H-1).
It diverged at block 45, the first PMT, with every private root from there on stuck at
`0x26c4e2…`. The other differences were:

- 4 private roots, 4 receipts and 2 private blooms differ;
- 4 privacy-metadata roots, 14 trie nodes and 2 preimages are only in Go.

This shows the probe detects a PMT that is not executed.

**Owner action (R-6): `quorum-core`.** There is no wrong result to fix. What is missing is a
regression test: the Rust repo has no test that imports a chain with PMTs and compares its
private roots with Go's. The inputs of this probe could become that test's fixture:

- `$S/interop-runs/priv-for-replay/`: the chain export, and `ptm-store.json`, cut per node as
  `replay_priv_chain.py` does;
- the Go private roots per block, from the Go re-import.

The test passes when, for n0, n1 and n2, every `debug_privateStateRoot` equivalent (`P`+root
key), every receipt and every privacy-metadata root (`PSR2PMDR`+root) equals Go's. It fails
today if the fetcher hook is not installed (H-1).

### Not covered by these probes

These were not probed independently in this round:

- tx pool acceptance rules;
- forkid (its ported Go tests pass);
- proposer selection;
- the IBFT/QBFT core state machines;
- the eth/65+66 handshake;
- ethash PoW and rewards.

In more detail:

- Tx pool acceptance rules (no node at c7f2fd7).
- The IBFT/QBFT core state machines beyond what import checks. The worker's lockstep
  differential (ab4f3c0) is after c7f2fd7.
- eth/65+66 handshake and messages beyond T-1. The workers' live interop tests (71ab391,
  1ca1660) are after c7f2fd7.
- Ethash PoW verification on a real ethash chain (no such chain in the corpus; TestDifficulty
  passed in audit 1).
- MPS chains with PMTs (only D6, MPS without PMT, is replayed).

## 4. Interop harness (brief item B)

The harness is described in `interop/README.md`. CRITERIA §5.4 lists where the build differs
from the §5 design, with the reasons. Control results and runtimes are in
`interop/controls/README.md`.

## 5. Disclosures

- **R-4 SetHead.** The Go reference node was started with `--port 0 --maxpeers 0 --nodiscover
  --nat none` and HTTP on 127.0.0.1. With `--port 0`, Go's p2p listener binds a random port on
  **all interfaces** for the node's lifetime (two runs of about 5 s each, both stopped by PID).
  The run should have set `ListenAddr` 127.0.0.1 through TOML, as the interop adapter does.
- **Harness edits during the control runs.** `run.py` and `lib.py` changed while the first
  control lanes ran. The edits were:
  - stall detection;
  - Go verify-state in sync rows;
  - I-QLIGHT and I-GUARD;
  - the comparison after a mining failure;
  - the PTM dump.

  Results that carry `harness_sha256` ran with the frozen harness (`a77d6db7…`, commit e31a0f4).
  The rest are listed as earlier versions in `interop/controls/README.md`, and the positive
  rows were re-run with the frozen harness (`ctl2-*`).
- **Disk.** For space, the D1 replay databases and the round-1 D1 sweeps were deleted after
  their results and hashes were recorded (D1 note in R-1), and so were the round-1 target dirs.

## 6. Go repository check

Go repository check: see the end of `interop/controls/README.md` (manifest and `git status`
after all runs).
