# Audit 1: worker code at quorum-rs 38f3ffc

Auditor: `auditor` (acceptance owner). No crate code was changed; the only files added are under
`acceptance/`. The audited tree is `git archive 38f3ffc` extracted to
`/Users/henry/source/quorum-rs-toolchain/scratch/auditor/audit-src` (the working tree of
`/Users/henry/source/quorum-rs` holds other agents' uncommitted edits, which are not audited).
Go spec: `/Users/henry/source/quorum` at 5ffacc48 (read only; manifest check at the end).

Path shorthands: `$A` = audit-src (Rust at 38f3ffc), `$Q` = `/Users/henry/source/quorum`,
`$S` = `/Users/henry/source/quorum-rs-toolchain/scratch/auditor`, `$DD` = `$S/audit-dd` (fresh
extractions of the archives in `$S/datadirs`, never the archives themselves).

Severity classes (from the Lead's brief): **wrong result**, **missing function**,
**vacuous test**, **undeclared difference**. Each finding lists crate, Rust file:line, Go
file:line, what each side does, the command that established it and its output.

Note on timing: PORTING rule 11 (no test may pass by doing nothing) landed in 38f3ffc itself,
after the tests below were written. The findings are listed because the README status table
cites these tests as evidence, not as a judgement of the workers.

## Summary (ranked; strict scope of PORTING.md "Scope", owner's clarification of 2026-12-02)

The audit started before the scope change (PORTING.md commit b94319d). Findings are ranked by
the strict scope: encodings/hashes, crypto, on-disk formats, EVM/state incl. private state,
genesis, consensus, p2p wire. Node-level items are kept but marked.

| # | Severity | Crate | Finding |
|---|---|---|---|
| 1 | wrong result (**fixed in `4d5cc26`, re-checked**) | rlp, types | **W-1**: at 38f3ffc, a list whose last element lacks fields decodes as a shorter list where Go rejects. Shown for LegacyTx, AccessListTx, Header, Log, AccessTuple and ReceiptForStorage lists, and for a real D5 block body (5 txs become 4). At `4d5cc26` the full P-6 corpus and all W-1 vectors agree with Go on accept/reject (W-1 re-check). |
| 2 | wrong result | state (+trie) | **M-3**: `StateSync` panics (`sub-trie ancestor not found`) in all 11 state-sync tests. They are `#[ignore]`d, and the ignore reason looks stale (`AfterChildren` exists). Not in "Known differences". |
| 3 | missing function | state | **M-1**: the snapshot tree is not wired into `StateDB` (`SNAPSHOT HOOK`s), so a Rust node would not maintain Go's snapshot (rule 10). The trie prefetcher is absent and undeclared (node level, footprint only). |
| 4 | F-FIX-1 FAIL | tests | TestState `/snap` (35,164 leaves) is reported as skip (declared) and TestBlockchain is absent. All other suites are identical to Go, and F-FIX-2 passes 360/360 compared files (§5). |
| 5 | vacuous test | core, state, clique | **V-2..V-4**: the Go-datadir tests return early without env vars (rule 11). Real runs: core 11/11; state 9/11 (D9/D9b fail by test design; public state only); clique on D1 passes. |
| 6 | vacuous test | bin/evm, tests, consensus | **V-1** (evm scripts pass with no binaries and never exit non-zero; a real re-run gives 83/83 and 129/129; CLI is node level), **V-6** (`fixtures` exits 0 on a wrong path), **V-5** (ethash skip mirrors Go; rule 11 only). |
| — | not a finding | rlp, types | **D-1**: decode error wording differs (7,066 different base messages). Node level under the new scope. |

What holds up (independent Go-vs-Rust probes, §3 and §5):
- every LevelDB key and every canonical block of all 11 Go datadirs, D1 freezer included, is
  read identically;
- D5 private states (14 roots) and D6 per-PSI private states (21 roots) dump identically;
- trie walks and proofs are identical on four datadirs plus historical roots;
- 231 precompile edge cases are identical;
- on 173,811 accepted typed-RLP inputs from real data, re-encodings and hashes are identical;
- the fixture suites (except `/snap` and Blockchain) and F-FIX-2 are identical.

Not covered by this audit:
- privacy marker transactions (none of D1–D10 holds a tx to `0x…7a`);
- AccessListTx beyond the W-1 vectors (the Quorum datadirs hold none);
- stack trie and commit node sets;
- EVM gas edge cases outside precompiles and fixtures;
- per-crate F-UNIT vector sampling;
- the 77 symbol-matcher "word" rows (§2);
- p2p wire (RLPx, discovery) beyond the workers' oracle-gated tests;
- crates committed after 38f3ffc (forkid, ethapi, istanbul `5c237e1`, …) and the uncommitted
  `crates/state` edits in the working tree.

Other observations:
- My own harness `bench/fix2_check.py` deadlocked on large statetest outputs. It is fixed (§5).
- From 13:01 the Go repository had two extra git worktrees (`.claude/worktrees/agent-*`,
  branches `worktree-agent-*`) and an untracked `.claude/` directory. The lead says they came
  from nested subagents of another worker. They were removed, and at the final check (§6) the
  repository is clean.
- Hazard for anyone comparing two commits: `git archive` stamps every file with the commit
  time. Two exported trees that share one `CARGO_TARGET_DIR` can therefore reuse the other
  tree's newer artifacts. Cargo's metadata hash is the same for both trees, and its mtime
  fingerprint sees the older sources as fresh.
  - I hit this once: the W-1 regression tests appeared to pass on 38f3ffc. The isolated re-run
    is in the W-1 re-check.
  - For the audit's own 38f3ffc results I checked that this hazard does not apply. Between the
    briefly built 4238750 and 38f3ffc, the only crate change is the new `crates/clique`
    (`git diff --stat 4238750 38f3ffc`), so no 38f3ffc artifact can be stale.
  - `$S/target-audit` and `$S/target-audit-rel` now hold 4d5cc26 artifacts for the rlp/types
    crates. Commands documented here for 38f3ffc must not be re-run against those target
    dirs; use a fresh `CARGO_TARGET_DIR`.

## 1. Vacuous or weak tests

### V-1 `bin/evm`: both shell differentials pass when run without arguments (vacuous test)

- Rust: `bin/evm/cli_diff.sh:3` (`GO=$1; RS=$2`), `:87` (`echo "pass=$pass fail=$fail"`);
  `bin/evm/t8n_diff.sh:3` (`GO=$1; RS=$2; TD=$3`), `:60`.
- Go: `$Q/cmd/evm` (the binaries being compared).
- Behaviour: neither script checks its arguments, and both always exit 0 (the last command is
  `echo`). With `GO`/`RS` empty, every case runs the same "command not found" on both sides
  and counts as a pass. With `TD` empty, every t8n case reads a missing file on both sides.
- Established:
  ```
  cd $A && bash bin/evm/cli_diff.sh            -> pass=83 fail=0   (no binary given at all)
  bash bin/evm/t8n_diff.sh  (no args)          -> pass=2 fail=127
  bash bin/evm/t8n_diff.sh $GOBIN/evm $GOBIN/evm  (no TESTDATA) -> pass=129 fail=0
  ```
  The README status row cites "`evm` CLI 83/83 and `t8n` 129/129 cases identical". 83 is
  exactly the count the CLI script prints with no binary at all. Those numbers are not evidence
  until the scripts are re-run with real arguments; see V-1b.
- Also `cli_diff.sh:85`: `printf '{"a":"\x"}'` makes bash print
  `printf: missing hex digit for \x`, so case `j5` writes `{"a":"` and not the intended
  invalid-escape JSON.
- Severity: **vacuous test** (the script gives no failure signal; it needs an argument check
  and `exit $((fail>0))`).
- **V-1b, real re-run.** Rust `evm` built at 38f3ffc
  (`cargo build --release -p quorum-evm --bin evm`, target `$S/target-audit-rel`), Go evm at
  `gobin/evm`:
  ```
  bash bin/evm/cli_diff.sh $GOBIN/evm $RS_EVM                            -> pass=83 fail=0
  bash bin/evm/t8n_diff.sh $GOBIN/evm $RS_EVM $Q/cmd/evm/testdata        -> pass=129 fail=0
  ```
  So the README numbers hold when the scripts are run correctly.
  Negative control: `$S/mutants/evm-gasmut.sh` is the Go evm with one extra stdout byte when
  `--gas` is given. With it the CLI script reports `pass=80 fail=3` (badgas, run_gas, run_oog)
  but **still exits 0**.

### V-2 `quorum-core`: `go_written_chaindata_genesis` is a no-op by default (vacuous test, rule 11)

- Rust: `crates/core/tests/go_datadir.rs:30-33`. It returns early with
  `QUORUM_GO_DATADIR / QUORUM_GO_GENESIS not set: skipping` and passes.
- Go: `$Q/core/genesis.go` `SetupGenesisBlock`.
- Established: the workspace run (section 4) reports `test go_written_chaindata_genesis ... ok`
  without either variable set. The README row for `core` cites "genesis hash and setup match on
  a real Go data directory".
- Actual result when run for real (on fresh extractions in `$S/envgated/w-<id>`, genesis from
  each spec):
  `QUORUM_GO_DATADIR=… QUORUM_GO_GENESIS=… cargo test -p quorum-core --test go_datadir`
  **passes on all 11 datadirs** (D1–D10, D9b; logs `$S/envgated/core-<id>.log`).
  Negative controls:
  - D2 with `genesis-raft.json` fails the hash check at `go_datadir.rs:46`
    (`genesis hash differs from the one Go stored`);
  - D2 with the private genesis fails the config check at `:65`.
- Severity: **vacuous test** in its default configuration. The function it guards behaves
  correctly on the corpus.

### V-3 `quorum-state`: `go_geth_datadir_head_state` is a no-op by default and fails on 2 of 11 datadirs (vacuous test, rule 11)

- Rust: `crates/state/tests/go_interop.rs:451-454` returns early without `QUORUM_GO_DATADIR`.
- Go: `$Q/core/state/dump.go` (dumped by the committed state oracle).
- Actual result when run for real (`QUORUM_GO_DATADIR=… cargo test -p quorum-state --test
  go_interop go_geth_datadir_head_state -- --nocapture`, logs `$S/envgated/state-<id>.log`):
  - pass: D2, D3, D4, D5, D6, D7, D8, D10, and D1 (head 100150, state root `11b4c8a8…`;
    763 s in a debug build);
  - FAIL: D9 and D9b, at `go_interop.rs:71`:
    `oracle ["dump", …, "8f435dba…"] failed: error: missing trie node 8f435dba… (path )`.
  This is a test-design limit, not a Rust defect: after an unclean shutdown the head block's
  state is not on disk, and Go rewinds on start-up (`core/blockchain.go:317-319`). The test
  reads the head state without that rewind, so the Go oracle fails first.
- The test only covers the **public** head state. For D5/D6 the private state roots
  (`P`/`PSTP` keys) are not dumped, so the README claim ("head state of a real Go QBFT data
  directory dumped identically") says nothing about private state.
- Severity: **vacuous test** by default. The README claim holds for 9 of the 11 datadirs on the
  public state only.

### V-4 `quorum-clique`: `go_clique_datadir` is a no-op by default (vacuous test, rule 11)

- Rust: `crates/clique/src/tests/go_datadir.rs:78-81` returns early without
  `QUORUM_GO_CLIQUE_DATADIR`. The test hard-codes D1 facts (98 snapshots, head 100150).
- Go: `$Q/consensus/clique/snapshot.go`, `clique.go` `VerifyHeaders`.
- Established: the workspace run shows `test tests::go_datadir::go_clique_datadir ... ok` with
  no variable set.
- Real run: `QUORUM_GO_CLIQUE_DATADIR=<fresh D1>/data cargo test -p quorum-clique
  go_clique_datadir -- --nocapture` (`$S/envgated/clique-D1.log`) passes. It prints
  `verified 100150 Go clique headers in 15.12s`, and the rebuilt `clique-` entries equal Go's 98.
- Severity: **vacuous test** by default.

### V-5 `quorum-consensus` (ethash): `calc_difficulty_basic_tests` passes when the fixture is unreadable (vacuous test, rule 11)

- Rust: `crates/consensus/src/ethash/tests.rs:286-293`: `Err(e) => { eprintln!("skipping:
  {e}"); return; }`.
- Go: `$Q/consensus/ethash/consensus_test.go:65-67` also calls `t.Skip(err)` when the file is
  missing, so the Rust test mirrors Go.
- Established by reading both files. With the default path present the test runs (workspace
  run: `ok`).
- Severity: **vacuous test** under rule 11 only. The skip does not honour
  `QUORUM_NO_GO_ORACLE` and passes silently. This is a minor finding.

### V-6 `quorum-tests` fixtures binary: a missing fixture root gives exit 0 with zero leaves (weak)

- Rust: `crates/tests/src/runner.rs:141-146` and `:224-229` (the walk error is only printed);
  `crates/tests/src/bin/fixtures.rs:69-72` (exit 1 only if `fail > 0`).
- Go: `$Q/tests/init_test.go:205-210` `testMatcher.walk` calls `t.Skip("missing test files")`, so Go is
  equally lenient.
- Risk: `fixtures --tests /wrong/path` prints `leaf tests: 0 pass: 0 skip: 0 fail: 0` and exits
  0. The acceptance tool `tools/compare_fixture_outcomes.py` compares per-test outcomes with
  the Go list, so it catches this downstream; the binary's own exit code does not.
- Severity: **vacuous test** (exit-code level only; mitigated downstream).

### V-7 `quorum-tests`: every `TestState/.../snap` leaf is reported as a skip although `quorum-snapshot` is committed (weak, declared)

- Rust: `crates/tests/src/runner.rs:213`. Go runs both `/trie` and `/snap`
  (`$Q/tests/state_test.go:67-82`; the `/snap` variant at `:74`).
- 35,164 Go-run leaves are never executed. README declares "the 35,164 snapshot variants are
  skipped". The `SNAPSHOT HOOK`s in `crates/state/src/statedb.rs:37,268,687,802,844,865,966`
  and `state_object.rs:136,233` mean the snapshot crate is not wired into `StateDB`, so the
  snapshot-backed read path is untested and missing (see M-1).
- Severity: declared; listed for completeness. The F-FIX-2 verdict cannot be full until these
  run.

### V-8 `quorum-state`: 11 state-sync tests are `#[ignore]`d (declared)

- Rust: `crates/state/src/tests.rs:1389,1394,1399,1404,1409,1414,1478,1512,1517,1553,1595`,
  all with `needs a trie::TrieSync post-children hook`.
- Go: `$Q/core/state/sync_test.go`.
- README declares "11 state-sync tests ignored". Result of running them is in section 4.
- Other `#[ignore]`s: `crates/trie/tests/go_diff.rs:863,875` are debug aids (not tests), and
  `crates/trie/src/tests/stacktrie_test.rs:56` mirrors Go's `t.SkipNow()`. Both are acceptable.

### Checked and found sound (no finding)

- `crates/rpc/tests/replay.rs:155`: the live oracle re-check is optional
  (`QUORUM_RPC_REPLAY_ORACLE`), but the committed `golden.json` is real Go output. I built the
  committed `tests/replay/oracle_main.go.txt` into the Go checkout with `-overlay` and replayed
  `requests.json`: 182/182 answers equal `golden.json` (`$S/rpcreplay.live.json`). The two
  `known_divergence` entries (`replay.rs:30-40`) are both declared in the README.
- `bin/rlpdump/tests/go_diff.rs`: the live test asserts the Go binary exists and compares 400
  generated cases. The vector file is written only with `RLPDUMP_WRITE_VECTORS` and only from
  Go output (`:324-330`).
- `crates/types/tests/transaction_fixtures.rs:169-170` asserts `failures.is_empty()` and
  `run > 90`.
- Oracle-gated tests in private, multitenancy, accounts, rpc/geth_diff, p2p and rlpdump assert
  that the oracle exists (fail-closed), as rule 11 requires.

## 2. Missing or stubbed functions

Method: `$S/symtool/symtool` (go/ast, non-test files, build-ignored files skipped) lists the
exported symbols of each Go package, plus all symbols with `-all`. `$S/symtool/match.py` looks
for a Rust counterpart by snake_case name in the crate's non-test sources, and every "ABSENT"
entry was then checked by hand. Counts of exported symbols (ABSENT before the hand check):
core/types 248 (5), core/rawdb 138 (0), trie 83 (0), core/vm 456 (31), core/state 97 (3),
snapshot 28 (0), rpc 109 (12), rlp 44 (2), common 119 (4), crypto 36 (1), params 244 (12).
Nearly every ABSENT is a Go `Err*` variable that became an enum variant, a gomock type, a
`cli.Flag` variable, or a helper that Rust expresses differently (`BytesToHash` →
`Hash::from_slice`). Hand checks that found the function present:
- `PrivacyFlagType.{IsStandardPrivate,HasAll,Validate}` → `crates/types/src/privacy.rs:15-45`;
- the MPS V1 receipt storage (`storedPSIToReceiptMapEntryV1`) → `crates/types/src/receipt.rs:251,349,523,570`;
- the rpc security context (`WithIsMultitenant`, `WithPrivateStateIdentifier`, `WithPreauthenticatedToken`) → fields of `crates/rpc/src/context.rs:152-195` and `handler.rs:437-448`;
- ethash `Mode*` → the `Mode` enum.

The stub sweep (`todo!`, `unimplemented!`, `not ported`, `placeholder`, `HOOK`, `TODO`,
underscore-prefixed parameters of `pub fn`, and one-line constant bodies, all outside tests)
found no `todo!`/`unimplemented!`.

**Limits of this section.** It establishes **presence by name, not behaviour**. Only the ABSENT
rows were checked by hand. The 77 "word" rows across types, trie, vm, state and rpc were
**not** checked: there the name occurs only as text, possibly in a "not ported" comment.
Behaviour is covered only where §3 probes or §5 fixtures reach.

The remaining stub-sweep hits are copies of Go TODOs, or no-ops that
Go also has (`Evm::reset` ignores the private state like Go `EVM.Reset`, `evm.go:263`; p2p
`Msg::discard`).

### M-1 `quorum-state`: no trie prefetcher, and the snapshot tree is not wired into `StateDB` (missing function, partly undeclared)

- Rust: `crates/state/src/statedb.rs:37,268,687,802,844,865,966` and
  `state_object.rs:136,233` are `SNAPSHOT HOOK` comments in place of code; `state_object.rs:232`
  `finalise(&mut self, _prefetch: bool)` ignores its argument.
- Go: `$Q/core/state/statedb.go:174` `StartPrefetcher`, `:186` `StopPrefetcher`;
  `$Q/core/state/trie_prefetcher.go` (whole file: `triePrefetcher`, `subfetcher`);
  `statedb.go:130` `New(root, db, snaps)`; `:674` reads accounts from the snapshot first;
  `Commit` (`:1089`) calls `snaps.Update` (`:1148`) and `snaps.Cap` (`:1155`).
- Established: `ALL=1 match.py $Q/core/state …` lists `StartPrefetcher`, `StopPrefetcher`,
  `triePrefetcher`, `newTriePrefetcher`, `subfetcher` (and methods) as ABSENT; `grep -rn
  prefetch crates/state/src` finds only the hook comments.
- Effects:
  - results are the same, because reads fall back to the trie;
  - by code reading only (not run), a Rust node would not maintain the snapshot that Go keeps
    in `SnapshotRoot`/`a`/`o` keys,
    so a Go roll-back after Rust ran would find a stale snapshot and regenerate it (rule 10
    data written by Rust);
  - the prefetcher is a CPU-footprint feature of Go.
- The README declares only "TestState fixtures without the snapshot layer"; the prefetcher is
  not declared.
- Severity: **missing function**.
  - Snapshot maintenance is strict scope (rule 10, data written by Rust).
  - The prefetcher is node level (performance) and **undeclared**. Under the owner's
    2026-12-02 scope it is a finding only for footprint.

### M-2 `quorum-ethdb`: a stale module comment claims accessors are not ported (cosmetic)

- Rust: `crates/ethdb/src/rawdb/quorum.rs:1-3` says `WritePrivateBlockBloom`,
  `GetPrivateBlockBloom` and `HasBadBlock` "are not ported yet". They are, at
  `database_blocks_quorum.rs:11` and `accessors_chain_blocks.rs:486`, and are used by
  `rawdb/interop_tests.rs:231-236`.
- Severity: none (documentation); listed so the next reader does not chase it.

### Not ported, and declared as such in the README

`core` beyond state transition and genesis (blockchain, tx pool, block processing), istanbul
(IBFT/QBFT), raft, eth/les/light, ethapi/graphql, node/cmd (except `evm` and `rlpdump`),
permission/extension/plugin/qlight. These were not enumerated symbol by symbol, because the
README already marks them "no" or "in progress".

### M-3 `quorum-state`: `StateSync` panics on every state-sync test (wrong result; tests declared ignored)

- Rust: `crates/state/src/sync.rs:1-6,62-80`. The account callback only queues the storage
  sub-trie and code requests, and `apply_followups` adds them after `TrieSync::process` has
  already committed and removed the parent request. `TrieSync::add_sub_trie` then panics at
  `crates/trie/src/sync.rs:208` (`sub-trie ancestor not found`).
- Go: `$Q/core/state/sync.go:50-51` calls `syncer.AddSubTrie`/`AddCodeEntry` from inside the
  leaf callback while the parent is still pending. Go panics on a missing ancestor at
  `$Q/trie/sync.go:179`.
- Established: `cargo test -p quorum-state --lib -- --ignored` (`$S/state-ignored.log`):
  `test result: FAILED. 0 passed; 11 failed`. All 11 panic with
  `crates/trie/src/sync.rs:208:17: sub-trie ancestor not found: …`.
- The README declares the 11 ignored tests ("until a trie hook lands") but marks `core/state`
  "yes"; `StateSync` is not in "Known differences". State sync (fast/snap sync of state) does
  not work.
- The `#[ignore]` reason ("needs a trie::TrieSync post-children hook") looks stale.
  `quorum_trie` at 38f3ffc already exports `AfterChildren` (`crates/trie/src/sync.rs:148-152`),
  but `StateSync` does not use it.
- Severity: **wrong result** (panic). The tests are declared ignored; the function's
  brokenness is **undeclared** in the Known-differences list. This is strict scope. Go's snap-sync
  healing phase uses the same scheduler (`$Q/eth/protocols/snap/sync.go:538`
  `state.NewStateSync(root, s.db, nil, s.onHealState)`), as does fast sync
  (`$Q/eth/downloader/statesync.go:301`). A Rust node therefore cannot complete snap or fast
  sync from Go peers with this code.

## 3. Independent Go-vs-Rust differential probes

All probe sources are committed under `acceptance/probes/`. The Go side is compiled into the Go
checkout with `go build -overlay` (the checkout is not modified). The Rust side is a scratch
workspace member of the audited tree. Every run uses fresh copies of the archives.

### P-1 rawdb sweep over all 11 Go datadirs: identical (no finding)

- Probes: `probes/rawdb-sweep/go/main.go`, `probes/rawdb-sweep/rust/src/main.rs`.
- For every key of the Go LevelDB, classified by Go-side prefix rules (InspectDatabase plus the
  Quorum `P`/`PSTP`/`Pb`/`PSR2PMDR` prefixes), each side prints the key, sha256 of the value
  and its own typed decoding:
  - header, body, raw receipts and chain config as JSON;
  - TD; canonical hash; header number; tx-lookup entry; private-state roots;
  - snapshot account (slim RLP);
  - for trie nodes, `keccak(value)==key`.
- Then, for every canonical block 0..head, read through the freezer where frozen:
  - header, body and TD;
  - derived receipts (`ReadReceipts` with the stored config);
  - `ReadTransaction` location of every transaction.
- Result: **byte-identical output on D1, D2, D3, D4, D5, D6, D7, D8, D9, D9b and D10.**
  - The D1 file has 5,407,287 lines, covering 100,150 blocks of which 10,122 are frozen.
  - Classes covered include trienode, preimage, snapslot, snapacct, txlookup, pbloom, proot,
    psroot (MPS), extraroot (PSR2PMDR), bloombits, clique, `istanbul-snapshot*` and every
    named key.
- Command:
  `zzauditorkeys <copy> <copy>/ancient D.go.tsv; audit-rawdb-sweep <copy2> <copy2>/ancient D.rs.tsv; cmp`.
  The first run showed one differing line per QBFT/IBFT datadir. It was in the probe's own
  emulation of Go `strconv.Quote` for the non-UTF-8 `istanbul-snapshot` key name, not in the
  crate. After fixing the probe the outputs are identical, which also shows the comparison
  fails on a single line.
- Limits:
  - classes shown as `-` (code, preimage, snapslot, pbloom, bloombits, clique, named) are
    compared by raw value hash only, not typed decode;
  - Quorum `PSReceipts` are compared only as far as Go's receipt JSON shows them;
  - private transactions of D5/D6 (v=37/38) are covered through tx JSON. No datadir holds
    privacy marker transactions.

### P-2 D5 private state: every private state root dumps identically (no finding)

- Probe: `probes/state-dump/src/main.rs`, the Rust twin of the committed Go state oracle's
  `dump` (`crates/state/tests/testdata/state_oracle_main.go.txt`). The private roots are all 13
  distinct `P`+public-root values found by P-1, plus the public head root.
- Result: **14/14 roots identical**, including `GetPrivacyMetadata`/`GetManagedParties` for
  the three contracts of the spec:
  - `0x273c…` standard private gives `no account extra data found`, with Go's
    checksummed-address error text matched;
  - `0x76dc…` PP gives flag 1;
  - `0xdd83…` PSV gives flag 3.
- D6 (MPS):
  - A Go walker (`probes/mps-pst/main.go`, `trie.NewIterator` over each of the 14 distinct `PSTP`
    private-states trie roots) lists 22 PSI→root leaves, which give 21 distinct per-PSI
    private state roots.
  - All **21/21 dump identically** in Go and Rust, including the extra-data lookups for the
    three D6 contracts.
  - Here all three are standard-private, so the result is "no account extra data found", with
    Go's checksummed text.

### P-3 trie walk and proofs on real state: identical (no finding)

- Probes: `probes/trie-walk/{go,rust}`.
- For the state trie at a root and every storage trie it references, each side prints:
  - every node from `NodeIterator`: path, hash, leaf key, blob hash and `LeafProof` hash;
  - for every leaf, the sorted `Prove` node set and the `VerifyProof` result;
  - the same for an absent neighbouring key.
- Result: **identical** on:
  - the heads of D2, D7, D4 (raft) and D10 (3000 blocks, 57 tries, 72,545 nodes, 31,063
    leaves; all 31,063 absence proofs verify to nil);
  - archive D7 at blocks 1, 50 and 120.
- A pruned root (D2 block 50) gives the same error on both sides:
  `missing trie node 03bb3a32… (path )`.

### P-4 rpc replay golden data re-derived from Go (no finding)

- See section 1, "Checked and found sound": the committed Go replay oracle reproduces
  `golden.json` 182/182.

### P-5 `evm` CLI and t8n; precompile edge cases (no finding beyond V-1)

- CLI and t8n: 83/83 and 129/129 identical with real arguments (V-1b). Under the owner's
  2026-12-02 scope, CLI wording is node level.
- Precompiles (strict scope, EVM). `probes/precompiles/run.py GO_EVM RS_EVM` runs 231 cases
  through `evm --json run`: code that STATICCALLs precompiles 1–9 with all remaining gas and
  returns the output. Inputs include:
  - empty, boundary-length and random inputs;
  - ecrecover with v ∈ {0, 1, 26–29, 2^255};
  - modexp length headers up to 2^255, zero modulus, 2^255-19;
  - bn256 identity, generator and off-curve points, and pairing lengths;
  - blake2f with 0/1/12/2^32-1 rounds and final flag 0/1/2;
  - wrong lengths, and 30/700 gas limits.

  The per-opcode JSON trace (gas included), output, stderr and exit code are compared.
- Result: **231/231 identical**.
  Negative control: `probes/precompiles/evm-gasmut.sh` (Go evm with one extra stdout byte on
  `--gas` runs) gives `cases=231 identical=213 diff=18`, exit 1.
- Not covered: the BLS12-381 precompiles 0x0a–0x12, which are not active in the forks `evm run`
  enables. Gas edge cases outside precompiles are covered only by the fixture suites (§5).

### P-6 RLP typed decoders on real and mutated data: one wrong result, many undeclared error texts

- Probes: `probes/rlp-typed/go/main.go` (`gen` builds the corpus; `dec` decodes it with Go)
  and `probes/rlp-typed/rust/src/main.rs`.
- The corpus is 295,299 inputs:
  - every header, body and block of D4, D5, D6 and D10, every transaction in RLP and binary
    form, and every receipt in consensus and storage form, all as Go wrote them;
  - 18 deterministic mutations of each seventh block and each fifth tx/receipt (bit flips,
    truncations, trailing bytes, RLP-prefix boundary bytes, inserted bytes; seed 20261202).
- Each side prints ok, sha256 of the re-encoding and the hash, or err and the text.
- Result:
  - Go accepts 173,836 inputs. Rust accepts 173,811 of them with the same re-encoding and
    hash.
  - 24 tx/txbin inputs and 1 body input that Go accepts are rejected by Rust with
    `input string too long for *big.Int` (>256-bit field). This is declared in the README.
  - 1 body input is accepted by Rust and rejected by Go: W-1.
  - Of the 121,462 inputs both sides reject, 29,180 have a different error text: D-1.

#### W-1 `quorum-rlp`/`quorum-types`: a list whose last element has too few fields is silently truncated (wrong result)

- Rust: `crates/rlp/src/lib.rs:431-444` `decode_elems` treats `Error::TooFewElements` (the
  EOL sentinel) returned by an element's decoder as the end of the outer list and returns `Ok`.
  Hand-written decoders built on `ListDecoder::next()?` (`crates/rlp/src/lib.rs:364-367`)
  return that sentinel unchanged when their own list runs short. The pattern appears in
  `types/src/{transaction,receipt,header,log,istanbul,access_list}.rs`,
  `ethdb/src/rawdb/accessors_{chain_blocks,indexes,metadata}.rs` and `core/src/genesis.rs`.
- Go: `$Q/rlp/decode.go:399-400`. The struct decoder converts EOL into
  `too few elements for <type>`, so `decodeSliceElems` (`:306`) never sees EOL from an element.
- Established. Go builds the vectors and decodes them (`probes/rlp-typed/w1scope/main.go`,
  `zzauditorlist`); Rust decodes the same bytes with `decode_vec` (`w1scope`, `listdbg`). Each
  vector is a list `[valid, valid-minus-its-last-field]`:

  | element type | Go | Rust |
  |---|---|---|
  | LegacyTx | `too few elements for types.LegacyTx, decoding into (types.Transactions)[1]` | ok, 1 element |
  | AccessListTx (typed) | `too few elements for types.AccessListTx …[1]` | ok, 1 element |
  | Header | `too few elements for types.Header …[1]` | ok, 1 element |
  | Log | `too few elements for types.rlpLog …[1]` | ok, 1 element |
  | AccessTuple | `too few elements for types.AccessTuple …[1]` | ok, 1 element |
  | ReceiptForStorage | `too few elements for types.v4StoredReceiptRLP …[1]` | ok, 1 element |

  With the truncated element first, both sides already rejected at 38f3ffc. Rust said `call of
  ListEnd not positioned at EOL` (`listdbg` built from 38f3ffc into `$S/target-old38`). Through a real path: a mutated D5 block
  body (corpus line 14780) has 5 transactions, the last missing v/r/s. Go rejects it
  (`… decoding into (types.Body).Transactions[4]`); Rust's `Body` decoder returns `Ok` with 4
  transactions (`bodydbg`).
- Reach:
  - **demonstrated**: `Body` decode, and `decode_vec` of the six element types above;
  - **by code reading only**: `Block` decode (`block.rs:244`), uncles inside bodies, logs
    inside receipts, access lists inside typed transactions, and
    `rawdb::read_raw_receipts` (`accessors_chain_blocks.rs:412`);
  - **future exposure** (not ported at 38f3ffc): `eth` protocol messages (transaction gossip,
    `BlockHeaders`, `BlockBodies`, `Receipts`), where Go rejects the message and the peer.

  Block import would still catch a truncated body or receipt list through the tx/receipt root
  check. A truncated access list changes the tx hash, so such a block fails the tx root check
  too.
- Corpus note: P-6 holds only legacy transactions; no Quorum datadir has `0x01` txs.
  AccessListTx was covered only by the Go-built vector above.
- Severity: **wrong result**. This is strict scope: encodings and the p2p wire.

#### W-1 re-check at `4d5cc26` (lead's fix, 2026-12-02)

- Setup:
  - fresh `git archive 4d5cc26` into `$S/audit-src-4d5cc26`, with the unchanged probe added as
    a member;
  - release build into `$S/target-audit-rel`. All sources are newer than the earlier
    artifacts, so everything was rebuilt.
- P-6 corpus: `audit-rlp-typed $R/all.corpus $R/all.rs.4d5cc26.out`, compared per input with
  `all.go.out`.

  | outcome | 38f3ffc | 4d5cc26 |
  |---|---|---|
  | both accept, identical re-encoding and hash | 173,811 | 173,811 |
  | both reject | 121,462 | 121,463 |
  | Go rejects, Rust accepts | **1** (body, line 14780) | **0** |
  | Go accepts, Rust rejects | 25 (16 tx, 8 txbin, 1 body) | 25 (identical input-id set) |

  The remaining 25 are the declared >256-bit big-integer cases (README "Known differences").
  Line 14780 is now rejected with `too few elements for Transaction, decoding into (Body)[4]`;
  Go says `too few elements for types.LegacyTx, decoding into (types.Body).Transactions[4]`.
  The wording difference is node level.
- W-1 vectors:
  - `w1scope` (txs incl. AccessListTx, headers, logs, access tuples): every truncated-last
    vector is now `err too few elements for <T>, decoding into [1]`, and every valid vector is
    `ok (2 elements)`, as in Go;
  - `listdbg` on `lists.txt` (legacy txs, stored receipts) gives the same pattern.
- The lead's regression tests (`crates/rlp/tests/short_element.rs`,
  `crates/types/tests/short_elements.rs`) are not vacuous:
  - at 4d5cc26 they pass (7/7 and 6/6);
  - copied into the 38f3ffc tree and run with an isolated target dir (`$S/target-old38`), they
    fail 4/7 and 6/6.
  - `fixed_arrays_reject_short_elements`, `well_formed_lists_still_decode` and
    `exhausted_list_still_reports_the_sentinel` pass on old code too; they guard against
    over-correction.
- Verdict: **W-1 is fixed at 4d5cc26.** On this corpus and these vectors, no input is accepted
  by one side and rejected by the other, apart from the 25 declared big-integer cases.
- Not re-checked at 4d5cc26: everything else in this audit, including `cargo test --workspace`
  and the other probes. In particular, the fix also changed `ListDecoder::next`/`next_optional`,
  which the rawdb accessors and the receipt-storage fallbacks use. A `rawdb-sweep` of D5/D6 at
  4d5cc26 against the existing Go TSVs is still to do.

#### D-1 `quorum-rlp`/`quorum-types`: decode error texts differ from Go (node level under the 2026-12-02 scope; not a finding)

- Of the 121,462 inputs both sides reject, 29,180 have a different error text
  (`probes/rlp-typed/classify.py`). Breakdown:
  - 15,999 differ only by Go's `, decoding into (…)` context suffix;
  - 5,626 by that suffix plus Go type names;
  - 489 by type names only;
  - 7,066 have a different base message.
- Examples (Go / Rust):
  - `input list has too many elements for types.LegacyTx` / `call of ListEnd not positioned at
    EOL` (3,572 tx/txbin);
  - `element is larger than containing list` / `value size exceeds available input length`;
  - `expected input list for types.v4StoredReceiptRLP` / `expected List` (1,271);
  - `too few elements for X` / `end of list`. These 391 cases are the W-1 sentinel leaking.
- The owner's 2026-12-02 scope puts error wording at node level (flexible). This is therefore
  **not a finding**. It is recorded so a later reader does not redo the count.

## 4. `cargo test --workspace` at 38f3ffc

- Command:
  `cd $A && CARGO_TARGET_DIR=$S/target-audit cargo test --workspace --no-fail-fast -j 6`
  (PATH/GOPATH/GOCACHE/GOFLAGS as in PORTING.md; no `QUORUM_*` variables set; log
  `$S/cargo-test-audit.log`).
- Result: exit 0, 90 test binaries plus 20 doc-test runs, **1,283 passed, 0 failed,
  14 ignored**. The load average was 29 to 55 during the run.
- Ignored:
  - `quorum-state` lib: the 11 state-sync tests (V-8). Run with `--ignored`, all 11 FAIL
    (M-3).
  - `quorum-trie` lib: `stacktrie_test.rs:56` (mirrors Go `t.SkipNow`).
  - `quorum-trie` `tests/go_diff.rs`: 2 debug aids (`:863`, `:875`).
- Tests that "passed" without doing their real work in this run:
  - `go_written_chaindata_genesis` (V-2), `go_geth_datadir_head_state` (V-3) and
    `go_clique_datadir` (V-4) returned early because no variable was set;
  - their real results are in V-2/V-3/V-4: core 11/11 pass, state 9/11 pass (D9/D9b fail by
    test design), clique on D1 passes ("verified 100150 Go clique headers in 15.1s", the
    rebuilt `clique-` entries equal Go's 98 byte for byte).
- README says "1 Go-fixture test fails" in p2p. This run had 0 failures; the fix had already
  landed by 38f3ffc.
- Crates in the tree: accounts, clique, common, consensus, core, crypto, ethdb, multitenancy,
  p2p, params, private, rlp, rlp-derive, rpc, snapshot, state, tests, trie, types, vm, plus
  `bin/evm` and `bin/rlpdump`.

## 5. Fixture suites re-run (F-FIX-1)

- Rust `fixtures` (release, 38f3ffc):
  `fixtures --tests $TOOLCHAIN/ethereum-tests --suite all --threads 8 --out $S/ffix/rust-all.tsv`
  prints `leaf tests: 89294 pass: 53829 skip: 35465 fail: 0` (51 s).
- Compared with `tools/compare_fixture_outcomes.py $S/ffix/rust-all.tsv`, which exits 1 with
  `missing 3409, extra 0, different_outcome 35164`. Per suite, against the Go reference
  outcomes:

  | Suite | Result vs Go |
  |---|---|
  | TestState `/trie` | 35,164 pass + 2 skip: **identical** |
  | TestState `/snap` | 35,164 reported `skip` where Go passes. CRITERIA F-FIX-1 counts them as **FAIL** |
  | TestVM | 609: identical |
  | TestTransaction | 93 pass + 18 skip: identical |
  | TestDifficulty | 17,882 pass + 279 skip: identical |
  | TestRLP | 55: identical |
  | TestMatcherWhitelist | 26 + 2: identical |
  | TestBlockchain | 3,409 ids absent (not ported) |

- Verdict F-FIX-1: **FAIL overall**; PASS for VM, Transaction, Difficulty, RLP,
  MatcherWhitelist and the `/trie` half of State.

### F-FIX-2 (anti-self-report state tests)

- Command:
  `bench/fix2_check.py --evm <bin> --out …` for Go `gobin/evm` and the Rust `evm`, then
  `--compare`.
- Inputs: 381 files, the 181 W1 files plus the 200-file sample (`bench/inputs/w1-files.txt`,
  `fix2-sample.txt`, comment lines excluded). 21 are truncated, leaving 360 compared.
- Result: on both sides `files=360 truncated=21 roots_not_in_fixture=0`, with 13,590
  (stateRoot, trace-hash) pairs and every exit code 0. `--compare` reports
  `n_differing: 0`, exit 0. **PASS on the 360 compared files.**
- Both sides report `results` (non-null, non-empty) and at least one pair for every compared
  file, so the per-file equality is not `None == None`.
- Limit: 21 files whose trace exceeds 200 MB are skipped on both sides. 18 of them are W1 files,
  mostly the heavy `stQuadraticComplexityTest`/`stStaticCall` `*50000*` cases. `--compare`
  does not read the `truncated` lists at all. I checked by hand that the two lists are equal.
  These 21 files are not covered by F-FIX-2 in this run; W1 (CRITERIA §3.2) still checks
  their roots through the plain-mode output, but it is not part of this audit.
- Negative control (small): the first 10 lines of `w1-files.txt` hold 7 files. Go truncated 4
  of them, leaving 3 compared files (`modexp.json`, `CALLBlake2f.json`, `CALLCODEBlake2f.json`).
  With `bench/stub/evm` as candidate, all 3 differ and compare exits 1.
- Harness defect found and fixed: before this audit, `fix2_check.py` read only the stderr pipe.
  It deadlocked once the binary's stdout (the results list) filled the pipe buffer, first seen
  on `stTimeConsuming/sstore_combinations_initial*`. stdout now goes to a temp file. This
  harness had not completed on these lists before.

## 6. Go repository check

Final check (after the last Go build of this audit, `zzauditorw1`): the per-file sha256
manifest of `$Q` without `.git`/`.claude` (`$S/go-tree-manifest.audit1b`) equals
`$S/go-tree-manifest.before` when both are sorted. `git status --porcelain --ignored` is empty,
and `git worktree list` shows only `$Q 5ffacc482 [master]`.

Earlier check: `cd $Q && find . -path ./.git -prune -o -path ./.claude -prune -o -type f -print0 | sort -z |
xargs -0 shasum -a 256` gave output identical to `$S/go-tree-manifest.before`, the round-0
manifest. `git status --porcelain --ignored` shows only `?? .claude/`. `git worktree list`
shows two locked worktrees, `.claude/worktrees/agent-a09be4c67feb23d5c` and
`agent-a2711c403e12a4e21` (branches `worktree-agent-*`, created 2026-12-02 13:01). The auditor
did not create them and spawned no subagents. Every Go program of this audit was compiled with
`go build -overlay` into `$S/gobin-extra/`.
