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

## Summary (ranked)

| # | Severity | Crate | Finding |
|---|---|---|---|
| 1 | wrong result | rlp, types | **W-1**: a tx/receipt list whose last element has too few fields decodes as a shorter list (Go rejects). This affects block bodies, stored receipts (`read_raw_receipts`) and p2p tx lists. |
| 2 | wrong result | state (trie) | **M-3**: `StateSync` panics (`sub-trie ancestor not found`) in all 11 state-sync tests; they are `#[ignore]`d and the function is not in "Known differences". |
| 3 | vacuous test | bin/evm | **V-1**: `cli_diff.sh`/`t8n_diff.sh` report a pass with no binaries given (83/83, 129/129 equal the README figures) and never exit non-zero. A real re-run confirms 83/83 and 129/129. |
| 4 | vacuous test | core, state, clique, consensus | **V-2..V-5**: the Go-datadir tests return early without env vars (rule 11). Real runs: core 11/11 pass; state 9/11 (D9/D9b fail by test design, public state only); clique D1 passes. |
| 5 | undeclared difference | rlp, types | **D-1**: 29,180 of 121,462 decode error texts differ in substance (not only type names) and lack Go's `decoding into` context. These texts are user-visible through `eth_sendRawTransaction`. |
| 6 | missing function | state | **M-1**: no trie prefetcher (undeclared); snapshot tree not wired into `StateDB` (`SNAPSHOT HOOK`s). |
| 7 | F-FIX-1 FAIL | tests | TestState `/snap` (35,164) reported as skip (declared); TestBlockchain absent. All other suites are identical to Go (§5). |
| 8 | vacuous (exit code) | tests | **V-6**: `fixtures` exits 0 with 0 leaves on a wrong `--tests` path. |

What holds up (independent Go-vs-Rust probes, §3):
- rawdb read of every key and every canonical block of all 11 Go datadirs, D1 freezer
  included, is identical;
- D5 private states and D6 per-PSI states dump identically;
- trie walks and proofs on real state are identical;
- the rpc replay golden data re-derives from Go;
- 231 precompile edge cases are identical;
- the fixture suites other than `/snap` and TestBlockchain are identical.

Not covered by this audit:
- privacy marker transactions (no datadir holds one);
- stack trie and commit node sets;
- EVM gas edge cases beyond the precompile set and the fixtures;
- per-crate F-UNIT vector-identity sampling;
- p2p, accounts, private and multitenancy beyond reading how their oracle gates work.

Two other observations:
- My own harness `bench/fix2_check.py` deadlocked on large statetest outputs. It is fixed in
  this commit (§5).
- Since 13:01 today the Go repository has two extra git worktrees (`.claude/worktrees/agent-*`,
  branches `worktree-agent-*`) and an untracked `.claude/` directory. The auditor did not
  create them. The tracked tree excluding `.git` and `.claude` is byte-identical to the round-0
  manifest (§6).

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
  Negative control: D2 with the private genesis fails at `go_datadir.rs:65`
  (`assertion left == right failed`), so the test can fail.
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
  no variable set. Real run on D1: see the D1 line in section 1 results.
- Severity: **vacuous test** by default.

### V-5 `quorum-consensus` (ethash): `calc_difficulty_basic_tests` passes when the fixture is unreadable (vacuous test, rule 11)

- Rust: `crates/consensus/src/ethash/tests.rs:286-293`: `Err(e) => { eprintln!("skipping:
  {e}"); return; }`.
- Go: `$Q/consensus/ethash/consensus_test.go` `TestCalcDifficulty` (Go calls `t.Fatal` when it
  cannot open the file).
- Established by reading the code; with the default path present it runs (workspace run:
  `ok`). The skip path does not honour `QUORUM_NO_GO_ORACLE`, and it is a weaker failure mode
  than Go's.
- Severity: **vacuous test** (only in the fixture-missing case).

### V-6 `quorum-tests` fixtures binary: a missing fixture root gives exit 0 with zero leaves (weak)

- Rust: `crates/tests/src/runner.rs:141-146` and `:224-229` (the walk error is only printed);
  `crates/tests/src/bin/fixtures.rs:69-72` (exit 1 only if `fail > 0`).
- Go: `$Q/tests/init_test.go` `testMatcher.walk` calls `t.Skip("missing test files")`, so Go is
  equally lenient.
- Risk: `fixtures --tests /wrong/path` prints `leaf tests: 0 pass: 0 skip: 0 fail: 0` and exits
  0. The acceptance tool `tools/compare_fixture_outcomes.py` compares per-test outcomes with
  the Go list, so it catches this downstream; the binary's own exit code does not.
- Severity: **vacuous test** (exit-code level only; mitigated downstream).

### V-7 `quorum-tests`: every `TestState/.../snap` leaf is reported as a skip although `quorum-snapshot` is committed (weak, declared)

- Rust: `crates/tests/src/runner.rs:213`. Go runs both `/trie` and `/snap`
  (`$Q/tests/state_test.go:67-79`).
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
found no `todo!`/`unimplemented!`. The remaining hits are copies of Go TODOs, or no-ops that
Go also has (`Evm::reset` ignores the private state like Go `EVM.Reset`, `evm.go:263`; p2p
`Msg::discard`).

### M-1 `quorum-state`: no trie prefetcher, and the snapshot tree is not wired into `StateDB` (missing function, partly undeclared)

- Rust: `crates/state/src/statedb.rs:37,268,687,802,844,865,966` and
  `state_object.rs:136,233` are `SNAPSHOT HOOK` comments in place of code; `state_object.rs:232`
  `finalise(&mut self, _prefetch: bool)` ignores its argument.
- Go: `$Q/core/state/statedb.go:174` `StartPrefetcher`, `:186` `StopPrefetcher`;
  `$Q/core/state/trie_prefetcher.go` (whole file: `triePrefetcher`, `subfetcher`);
  `statedb.go` `New(root, db, snaps)` reads accounts and slots from the snapshot first, and
  `Commit` calls `snaps.Update`/`Cap`.
- Established: `ALL=1 match.py $Q/core/state …` lists `StartPrefetcher`, `StopPrefetcher`,
  `triePrefetcher`, `newTriePrefetcher`, `subfetcher` (and methods) as ABSENT; `grep -rn
  prefetch crates/state/src` finds only the hook comments.
- Effects:
  - results are the same, because reads fall back to the trie;
  - a Rust node would not maintain the snapshot that Go keeps in `SnapshotRoot`/`a`/`o` keys,
    so a Go roll-back after Rust ran would find a stale snapshot and regenerate it (rule 10
    data written by Rust);
  - the prefetcher is a CPU-footprint feature of Go.
- The README declares only "TestState fixtures without the snapshot layer"; the prefetcher is
  not declared.
- Severity: **missing function** (prefetcher **undeclared**).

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
- Go: `$Q/core/state/sync.go` calls `syncer.AddSubTrie`/`AddCodeEntry` from inside the leaf
  callback while the parent is still pending (`$Q/trie/sync.go` `AddSubTrie`).
- Established: `cargo test -p quorum-state --lib -- --ignored` (`$S/state-ignored.log`):
  `test result: FAILED. 0 passed; 11 failed`. All 11 panic with
  `crates/trie/src/sync.rs:208:17: sub-trie ancestor not found: …`.
- The README declares the 11 ignored tests ("until a trie hook lands") but marks `core/state`
  "yes"; `StateSync` is not in "Known differences". State sync (fast/snap sync of state) does
  not work.
- Severity: **wrong result** (panic). The tests are declared ignored; the function's
  brokenness is **undeclared** in the Known-differences list.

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

### P-5 `evm` CLI and t8n (no finding beyond V-1)

- 83/83 and 129/129 with real arguments (V-1b).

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

#### W-1 `quorum-types`/`quorum-rlp`: a list whose last element has too few fields is silently truncated (wrong result)

- Rust: `crates/rlp/src/lib.rs:431-444` `decode_elems` treats `Error::TooFewElements` (the
  EOL sentinel) returned by an element's decoder as the end of the outer list and returns `Ok`.
  The hand-written decoders return that sentinel unchanged when their own list runs short,
  because they use `l.next()?` (`crates/rlp/src/lib.rs:364-367`):
  - `LegacyTx` (`crates/types/src/transaction.rs:113-129`);
  - consensus receipt;
  - `ReceiptForStorage` (`crates/types/src/receipt.rs:343`, via `decode_for_storage`);
  - `Body`.
  `Header` maps it correctly.
- Go: `$Q/rlp/decode.go:399-400`. The struct decoder converts EOL into
  `too few elements for <type>`, so `decodeSliceElems` (`:306`) never sees EOL from an element.
- Established (`$S/rlptyped/lists.txt`; Go `zzauditorlist`, Rust `listdbg`):
  ```
  [tx_ok, tx_missing_last_field]      go: err rlp: too few elements for types.LegacyTx, decoding into (types.Transactions)[1]
                                      rust: ok 1 elements
  [rcpt_ok, rcpt_missing_last_field]  go: err rlp: too few elements for types.v4StoredReceiptRLP, decoding into ([]*types.ReceiptForStorage)[1]
                                      rust: ok 1 elements
  ```
  In the corpus, a mutated D5 block body with 5 transactions whose last transaction lost its
  v/r/s fields (corpus line 14780) is rejected by Go
  (`too few elements for types.LegacyTx, decoding into (types.Body).Transactions[4]`). Rust
  returns `Ok` with 4 transactions (`bodydbg` output).
- Reach:
  - `Body` and `Block` decoding (`header.rs:319`, `block.rs:244`), i.e. block bodies from the
    database and from peers;
  - `rawdb::read_raw_receipts` (`accessors_chain_blocks.rs:412` `decode_vec_exact`);
  - any `decode_vec` of these types, e.g. transaction lists from p2p.

  Consensus checks (tx root, receipt root) would catch a truncated body or receipt list in
  block import. A transaction gossip list or an RPC/IPC input would be accepted, minus its
  last element, where Go rejects the whole message.
- In the standalone case Rust also prints `rlp: end of list` where Go prints
  `rlp: too few elements for types.LegacyTx` (391 corpus inputs across tx, txbin, receipt,
  rstore, body and block).
- Severity: **wrong result**.

#### D-1 `quorum-rlp`/`quorum-types`: decode error texts differ from Go well beyond type names (undeclared difference)

- Of the 121,462 inputs that both sides reject, 29,180 have a different error text. Only 480
  of these differ only in Go reflection type names, which is the declared category. The rest
  differ in substance, for example (Go / Rust):

  | Go | Rust | count |
  |---|---|---|
  | `input list has too many elements for types.LegacyTx` | `call of ListEnd not positioned at EOL` | 3,572 tx/txbin |
  | `element is larger than containing list` | `value size exceeds available input length` | |
  | `expected input list for types.Body` | `expected List` | |
  | `expected input list for types.v4StoredReceiptRLP` | `expected List` | 1,271 |

  In addition, every nested error lacks Go's `, decoding into (types.X).Field[i]` context.
- Go's text is user-visible: `eth_sendRawTransaction` returns the decode error to the caller.
- Established with the same corpus (`$S/rlptyped/all.go.out` vs `all.rs.out`; classification
  script in this audit's session log).
- Severity: **undeclared difference**. The README's "Known differences" names only
  type-name cases (`ExtractIstanbulExtra`, `ExtractQBFTExtra`, TOML/JSON).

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

## 6. Go repository check

`cd $Q && find . -path ./.git -prune -o -path ./.claude -prune -o -type f -print0 | sort -z |
xargs -0 shasum -a 256` gives output identical to `$S/go-tree-manifest.before`, the round-0
manifest. `git status --porcelain --ignored` shows only `?? .claude/`. `git worktree list`
shows two locked worktrees, `.claude/worktrees/agent-a09be4c67feb23d5c` and
`agent-a2711c403e12a4e21` (branches `worktree-agent-*`, created 2026-12-02 13:01). The auditor
did not create them and spawned no subagents. Every Go program of this audit was compiled with
`go build -overlay` into `$S/gobin-extra/`.
