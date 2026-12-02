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

(filled in at the end of the audit; see the sections below)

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
  - pass: D2, D3, D4, D5, D6, D7, D8, D10, D1 (see the D1 line below);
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
