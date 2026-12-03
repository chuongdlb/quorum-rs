# Mission report: porting GoQuorum 24.4.1 to Rust

Written on 2026-12-03 by the lead of the port, for the team that will maintain this repository.
The team knows GoQuorum and Go, not Rust, so this report explains what was built, how it was
built, how it was checked, and how to change it safely. Numbers are taken from files and commits
in this repository; where a number comes from one of them, the file is named.

Related documents:

| File | What it is |
|---|---|
| `README.md` | Per-package status table and the list of known differences from Go |
| `PORTING.md` | The rules every contributor (human or agent) worked under |
| `acceptance/CRITERIA.md` | The pass criteria, written before the code existed |
| `acceptance/STATUS.md` | One row per criterion, with the evidence; kept by the auditor |
| `acceptance/AUDIT-1.md` … `AUDIT-5.md` | Independent audits of the porting agents' work |

## 1. Where the work stands

**In one sentence:** the port exists, talks the protocol with Go nodes and runs on Go data; one
node of it has passed the rehearsal for replacing a single validator of a Go QBFT network; it has
not been deployed anywhere, the footprint target is not shown, and the overall goal is not yet
complete.

| Criterion | State on 2026-12-03 | Evidence |
|---|---|---|
| Function at protocol level | Ethereum fixtures: every per-test outcome equal to Go's. Go and Rust nodes reach consensus together under clique, IBFT, QBFT and raft, and sync from each other. Private transactions, multiple private states, permissioning, contract extension and qlight are ported and wired; the wirings of the last three are tested but not independently audited | `README.md` table, `acceptance/STATUS.md` |
| Data written by Go | 11 of 11 Go data directories pass in both directions (Rust continues Go's data, Go continues Rust's), run natively on macOS; in Linux containers the auditor re-ran three (clique, private transactions, multiple private states), and QBFT data is covered there by the rehearsals below | `AUDIT-4.md`, `AUDIT-5.md`, `STATUS.md` |
| CPU and memory at half of Go | **Not shown; deferred by the owner.** Near the target under load, about equal to Go at rest | section 10 |
| Code pushed to the owner's GitHub | Yes, private repository `quorum-rs`, branch `main` | |

**Replacing one validator (the first deployment test the owner asked for).** Two rehearsals were
run on the image built from commit `0373415` with the root `Dockerfile` (the local build had image
id `sha256:146cc2bd…c722`, 183 MB; no product code changed between `0373415` and this report):

1. *Production-shaped network* (`acceptance/profile/rehearse.py stage1`, run `prof-s2`): five
   nodes in Linux containers with the owner's start command, flags, block periods, limits and
   peer topology. **44 of 44 checks passed.** Seven swaps of validator 1 (Go→Go as control,
   Go→Rust, Rust→Go, Go→Rust again) each stopped cleanly in under 1 s, and each side started at
   the exact block the other stopped at. Proposer rotation and block timestamps were equal to
   the Go control. Metrics were scraped every 15 s, 40 of 40 times, with every Rust turn sealed
   in round 0. Four hard kills all rejoined, with shorter outages than Go at the same offsets.
   Verdict by the auditor in `AUDIT-5.md` §G.
2. *Storage like production* (`acceptance/cifs/phases.sh`, result files
   `acceptance/cifs/results-2026-12-03/phases-cifs-0373415*`): the same swap with every data
   directory on an SMB share mounted with the production options. Go→Go control, Go→Rust and
   Rust→Go all passed: no lock or permission error, 21 proposals by the Rust node all in round 0,
   clean stop in 0.3 s, Go reopened the Rust-written data at the same block, memory peak 72 MiB
   under a 2 GB limit, and no error line that Go does not also print. This run was executed by a
   worker agent and spot-checked by the lead from its logs; the auditor did not re-run it, so
   `STATUS.md` still cites the earlier build for this row.
3. *Production-size data* (`acceptance/cifs/big/bigrun.sh`, result file
   `acceptance/cifs/results-2026-12-03/big-startup-2M-0373415.txt`, run by the lead): the same
   image started twice on a copy of a 2,000,000-block Go data directory (with Go's log index) on
   the SMB share, 1 CPU / 2 GB. RPC was up after 2.4 s and 1.2 s, the log index was not rebuilt,
   peak memory was 151 MiB then 83 MiB (43 and 38 MiB of it anonymous), and both stops were clean
   in 0.4 s.

What these runs do **not** cover, and what therefore remains a risk of the first real swap:

- The real Azure Files service (only a Samba stand-in was used).
- The deployment pipeline's changing steps: they have only been run as dry runs.
- Replacing the remaining nodes one after another, and a cold start of a network where Rust
  nodes are the majority (finding W-4 is still open for that case; it cannot occur with one
  Rust node among Go nodes).
- A long run: the rehearsals lasted hours, not days.

## 2. What was asked

The owner's acceptance criteria, in the order they were given:

1. **Function:** "all function must work the same". Clarified the same day: the same *at the
   blockchain protocol level*; at the node level (command line, logs, metrics, error wording,
   auxiliary tools) the port may differ.
2. **Footprint:** CPU and memory at most half of the Go node. Later deferred by the owner
   ("we can relax this for now"); the verdict is to be measured on the cluster, not on a laptop.
3. **Data:** the port must work on blockchain data written by the Go version, as it is.
   We read this in both directions: Rust opens a Go data directory and continues, and Go opens
   what Rust wrote, so that a rollback is always possible.

`PORTING.md` turns the first point into two lists. **Strict** (Go is the specification, bit for
bit): encodings and hashes, the EVM, state roots, private-transaction processing, block validity
and sealing under ethash, clique, IBFT, QBFT and raft, everything on the wire, everything on disk.
**Flexible** (must work, need not match Go): flags and help text, log and metrics formats, error
texts. **Out of scope:** `abigen`, `clef`, `puppeth`, `faucet`, `p2psim`, the JavaScript console,
GraphQL, `ethstats`, plugins, the light client and mobile bindings.

## 3. How the port was done

### 3.1 The method in one paragraph

The Go source was treated as the specification and never modified. Each Go package was rewritten
by hand as a Rust crate (a crate is Rust's unit of compilation, like a Go module with one
package tree). The rewrite went bottom-up, from byte encodings to the node binary, and no layer
was accepted on the strength of its own unit tests: every layer had to give the same answers as
the Go code on the same inputs. A separate auditor wrote the pass criteria before the code
existed and re-ran every claim itself.

### 3.2 Order of work

| Step | What was ported | Why in this order |
|---|---|---|
| 1 | `common`, `rlp`, `crypto`, `params` | Everything else depends on the byte encodings and hashes. Their public API was frozen (see "Frozen foundation API" in `PORTING.md`) so that several agents could build on it in parallel |
| 2 | `core/types`, `ethdb` + `core/rawdb`, `trie` | Transactions, blocks, the database and the state trie: enough to read a Go data directory |
| 3 | `core/vm`, `core/state`, snapshot, `core` | The EVM and block processing including Quorum's private state. From here the Ethereum test fixtures can run |
| 4 | `consensus`, `clique`, `istanbul` (IBFT and QBFT), `raft`, `miner` | Sealing and validating blocks |
| 5 | `p2p`, `eth` (wire protocols, sync), `rpc`, `internal/ethapi` | A node that talks to Go nodes and to applications |
| 6 | `node`, `cmd/geth`, then `private`, `permission`, `extension`, `multitenancy`, `qlight`, `accounts` | The binary and the Quorum features on top |
| 7 | Production rehearsal | The owner's own start command, flags, limits and storage type, with Go and Rust nodes swapped in and out |

### 3.3 Who did what

The owner allowed five helper agents. Four of them ported code and one audited. Each porting
agent owned a fixed set of crates and could edit only those, which is why the history has few
merge conflicts despite 400 commits in about a day.

| Agent | Crates |
|---|---|
| chain | `types`, `rpc`, `ethapi`, `accounts`, `private`, `node`, `miner`, `bin/geth`; later the wiring of every feature into the node |
| networking | `common`, `rlp` (first), then `p2p`, `eth`, sync |
| evm | `vm`, `state`, `core`, fixture runners, `raft`, bloom index |
| storage | `ethdb`, `trie`, `snapshot`, `clique`, `istanbul`, `extension` |
| auditor | no product code: `acceptance/` (criteria, harnesses, audits, the rehearsal) |

Short-lived helpers were used at the start for single units (IBFT core, QBFT core, BLS12-381,
precompiles, RLP hardening, test ports). Some of them were started by the porting agents
themselves; that was stopped early because it went past the owner's limit of five. The smaller crates (`permission`, `qlight`, `metrics`, `log`) were handed to whichever agent was
free. Section 11 lists every agent with its token use.

### 3.4 The rules that kept the result honest

These are in `PORTING.md` and `acceptance/CRITERIA.md` §0. They matter for maintenance because
they are what a future change must keep true.

- **No silent stubs.** `todo!()`, empty bodies and "simplified" behaviour are not allowed unless
  listed as a gap. The node refuses to start for a feature it lacks instead of ignoring the flag.
- **A test may not pass by doing nothing.** A test that needs a Go binary or a Go data directory
  fails when it is missing. The only opt-out is `QUORUM_NO_GO_ORACLE=1`, and the test prints
  that it was skipped.
- **Same inputs, same oracle.** A check compares Rust with Go on the same inputs in the same
  script. "The Rust tests pass" alone counts for nothing.
- **Outcome sets, not counts.** Where Go reports pass/skip/fail per test, Rust must reproduce the
  same mapping test by test.
- **Negative controls.** Every harness was run against a stub that does nothing (must FAIL) and
  against Go itself as the candidate (must PASS). Later harnesses also carry *mutants*: copies of
  the node with one deliberate bug, which the check must catch.
- **Nobody marks their own work.** A row in `STATUS.md` is "yes" only after the auditor re-ran
  the command.
- **No special-casing.** Product code that recognises a test or fixture name fails the whole
  acceptance.

## 4. Map of the code: Go package to Rust crate

File names follow Go where possible, so a Go file is usually found under the same name with
`.rs`: `consensus/istanbul/qbft/core/handler.go` is `crates/istanbul/src/qbft_core/handler.rs`,
`core/blockchain.go` is `crates/core/src/blockchain.rs`. Lines of Rust include tests and were
counted at commit `d2591fc` (about 271,000 in total; the Go repository has about 405,000 lines
outside tests, including the out-of-scope tools).

| Go package | Crate | Rust lines | Notes |
|---|---|---:|---|
| `common` | `crates/common` | 7,289 | `Address`, `Hash`, `U256`, hex helpers |
| `rlp` | `crates/rlp`, `crates/rlp-derive` | 4,198 | The derive macro replaces Go's reflection-based encoder |
| `crypto` | `crates/crypto` | 3,318 | secp256k1, ECIES, bn256, BLS12-381 |
| `params` | `crates/params` | 3,196 | Chain config and fork rules incl. Quorum's |
| `core/types` | `crates/types` | 6,659 | Transactions (public and private), headers, receipts |
| `ethdb`, `core/rawdb` | `crates/ethdb` | 9,699 | LevelDB, freezer, key schema. See 5.3 |
| `trie` | `crates/trie` | 11,398 | State trie, proofs, clean-cache journal |
| `core/state`, snapshot, pruner | `crates/state`, `crates/snapshot` | 14,521 | Public and private state |
| `core/vm` | `crates/vm` | 9,577 | EVM and precompiles |
| `core` | `crates/core` | 26,752 | Block processing, blockchain, tx pool, genesis, bloom index |
| `consensus`, `clique`, `istanbul` | `crates/consensus`, `crates/clique`, `crates/istanbul` | 23,713 | ethash, clique, IBFT, QBFT |
| `raft` | `crates/raft` | 16,567 | Includes the etcd raft log and snapshot formats |
| `miner` | `crates/miner` | 2,953 | |
| `p2p` | `crates/p2p` | 28,825 | RLPx, discovery v4/v5, DNS discovery, dialling |
| `eth` | `crates/eth` | 27,109 | eth/65, eth/66, snap/1, downloader, fetchers |
| `qlight` | `crates/qlight` | 912 | |
| `rpc`, `internal/ethapi` | `crates/rpc`, `crates/ethapi` | 17,069 | HTTP, WebSocket, IPC, subscriptions, API methods |
| `node`, `cmd/geth` | `crates/node`, `bin/geth` | 10,756 | The node binary is still called `geth` |
| `accounts` | `crates/accounts` | 14,138 | Keystore, ABI, hardware wallet protocols |
| `private`, `multitenancy` | `crates/private`, `crates/multitenancy` | 5,073 | Tessera and Constellation clients |
| `permission`, `extension` | `crates/permission`, `crates/extension` | 11,227 | |
| `metrics`, `log` | `crates/metrics`, `crates/log` | 9,269 | Prometheus names kept for the dashboards |
| `tests`, `cmd/evm`, `cmd/rlpdump`, `cmd/bootnode` | `crates/tests`, `bin/evm`, `bin/rlpdump`, `bin/bootnode` | 6,712 | Fixture runners and tools |

## 5. Reading this code as a Go engineer

### 5.1 Concepts side by side

| In Go | Here in Rust | What to know |
|---|---|---|
| package, `go.mod` | crate, `Cargo.toml`; all crates are listed in the root `Cargo.toml` (a *workspace*) | `Cargo.lock` pins every dependency version; builds use `--locked` |
| `interface` | `trait` | `consensus.Engine` is the trait `Engine`; `dyn Engine` is a value behind an interface |
| `struct` + methods | `struct` + `impl` block | |
| `error`, `if err != nil { return err }` | `Result<T, Error>` and the `?` operator | `?` is exactly "return the error if there is one". Error types are enums made with the `thiserror` crate |
| `nil` pointer | `Option<T>` (`None` / `Some(x)`) | The compiler forces the `None` case to be handled, so there are no nil dereferences |
| `panic` | `panic!`, `unwrap()`, `expect()` | An `unwrap()` on a value that can be absent is a bug waiting; in review, ask why it cannot fail |
| goroutine | OS thread (`std::thread::spawn`) or an async task (`tokio::spawn`) | See 5.2 |
| channel | `std::sync::mpsc` or a tokio channel | |
| `sync.Mutex`, `sync.RWMutex` | `std::sync::Mutex<T>`, `RwLock<T>` | The lock *contains* the data it protects; you cannot touch the data without holding the lock |
| `defer` | `Drop` (runs when a value goes out of scope) | Database handles, locks and files close this way |
| garbage collector | ownership: each value has one owner and is freed when the owner goes away; `Arc<T>` is a shared, reference-counted pointer | No GC pauses and no GC heap overhead: this is where most of the memory saving comes from |
| `*big.Int` | `U256` (the `ruint` crate), a fixed 256-bit integer | Values above 256 bits fail at decode; listed in the README differences |
| `map` iteration (random order) | `HashMap` (random) or `BTreeMap` (sorted) | Where Go's random order reached the disk, Rust writes sorted; Go reads both |
| `[]byte(nil)` vs `[]byte{}` | no difference | JSON shows `[]` where Go shows `null` in a few places (README) |
| reflection (`rlp`, JSON, TOML) | derive macros: `#[derive(RlpEncodable)]`, `#[derive(Serialize)]` | Code is generated at compile time |
| `go test ./...` | `cargo test -p quorum-<crate>` | Tests live in `src/` next to the code (`#[cfg(test)]`) and in each crate's `tests/` directory |
| `unsafe` package, cgo | `unsafe { }` blocks, C via the `cc` build script | Concentrated in `crates/ethdb` (the C++ LevelDB bridge) and `crates/crypto`; everywhere else it should stay rare |

### 5.2 Threads and async

Network code (`p2p`, `eth`, `rpc`, parts of `node`) uses **tokio**, an async runtime: an
`async fn` is a function that can pause at each `.await` without holding a thread, much like a
goroutine blocked on I/O. Consensus, block processing, the miner and the database use ordinary
threads. The rule from `PORTING.md` is that Rust has no thread for which Go has no goroutine.
Two traps for newcomers: never hold a `std::sync::Mutex` across an `.await`, and never call
blocking code (database reads, long hashing) directly inside an async task.

### 5.3 The database

Go uses goleveldb, a Go rewrite of LevelDB. This port bundles Google's C++ LevelDB
(`crates/ethdb/leveldb`, compiled by `crates/ethdb/build.rs`) behind a thin Rust wrapper, because
the on-disk format had to be identical in both directions and that was the lowest-risk way to
get it. Consequences:

- A C++ compiler is needed to build (the Dockerfile installs `clang`).
- LevelDB's memory is on the C heap, outside Rust's allocator.
- File locking is LevelDB's own. On an SMB/CIFS mount without `nobrl` (the Azure Files default)
  the original double lock failed; the fix is in `ae9fc0a` and its test rig is `acceptance/cifs/`.

The freezer (`chaindata/ancient`) and every key schema of `core/rawdb` are hand-ported in the
same crate.

### 5.4 Libraries from outside

Crates from crates.io are used for primitives only; everything GoQuorum changed relative to
upstream Ethereum is hand-ported.

| Purpose | Crate |
|---|---|
| 256-bit integers | `ruint` |
| Keccak | `tiny-keccak` |
| secp256k1 | `secp256k1` (bindings to the same C library Go uses) |
| bn256, BLS12-381 | `substrate-bn`, `blst` |
| Async runtime, HTTP, WebSocket, TLS | `tokio`, `hyper`, `tokio-tungstenite`, `rustls` |
| JSON, TOML, protobuf | `serde_json`, `toml`, `prost` |
| Keystore | `scrypt`, `aes` |
| Command line | `clap`, with our own layer in `bin/geth/src/cli_parse.rs` that reproduces Go's (urfave/cli) grammar |
| Memory allocator | `mimalloc` (default feature of `bin/geth` and `bin/evm`) |

## 6. How it was verified

The checks form a ladder. Each rung catches what the one below cannot, and a change to the code
should climb as far up as the change reaches.

| Rung | What is compared | Cases | Where |
|---|---|---|---|
| 1. Ported Go unit tests | Go's own `_test.go` vectors, rewritten | 2,316 test functions in the workspace | each crate |
| 2. Ethereum test fixtures | Per-test outcome equal to Go's, test by test | 92,703 fixture leaves: 92,397 pass, 306 skipped, 0 fail; the same sets as Go (state tests 70,328, blockchain tests 3,404, VM 609, transaction 93, RLP 55) | `crates/tests` |
| 3. Differential tests against Go | Random or generated inputs through Go and Rust, results byte for byte | e.g. 1,321 EVM programs against Go's `evm --json` traces; about 510 random trie scripts; 295,299 RLP inputs (same accept/reject decision except 25 declared cases above 256 bits); 3,000 random ABI cases; 2,000+ `rlpdump` runs | each crate's `tests/`, oracle programs in Go |
| 4. Data written by Go | 11 Go data directories (D1–D10 and D9b: clique with freezer, QBFT full/archive/no-snapshot/unclean shutdown, IBFT, raft, private transactions with privacy enhancements, multiple private states, keystore and tx journal). Phases: Rust opens it and answers RPC like Go; Rust adds blocks; Rust restarts; **Go opens what Rust wrote** and continues | 11 of 11 pass (10 at `70119e5`, raft at `ff2a4ac`; `AUDIT-4`, `AUDIT-5`) | `acceptance/compat/` |
| 5. Go and Rust in one network | 2 Go + 2 Rust validators or signers, then roles swapped: clique, IBFT, QBFT (with IBFT→QBFT switch and validator contract), raft (membership change, leader kill), full and fast sync both ways, private transactions through a mock transaction manager, multiple private states, qlight, permissioning, contract extension | per row in `STATUS.md` | `acceptance/interop/`, `bin/geth/tests/*_matrix.py` |
| 6. Command line and RPC | 182-request RPC replay byte-identical on stream, HTTP and WebSocket; 168 raw requests against a live Go node with 0 mismatches; command-line grammar 128 of 128 cases; password prompts 59 of 59; `dumpconfig` 19 of 19 with 91 of 91 key mutations detected | `acceptance/`, `bin/geth/tests/` |
| 7. Production rehearsal | Five nodes in Linux containers with the owner's start command, flags, block periods, limits and peer topology. Go→Go swap as control, Go→Rust swap on the Go data, clean stop, kill, rollback to Go, second swap, metrics scraped every 15 s | see section 1 for the final run | `acceptance/profile/rehearse.py` |
| 8. Production storage and size | The same swap on an SMB share mounted like Azure Files; a 2,000,000-block data directory under 1 CPU / 2 GB; 40 kill-and-restart runs across the four Go/Rust combinations; share stalls; lock held by a vanished client | `acceptance/cifs/README.md` | `acceptance/cifs/` |
| 9. Independent audit | The auditor re-ran the agents' claims and looked for vacuous tests | five audit files | `acceptance/AUDIT-*.md` |

What the upper rungs found that unit tests could not is in section 7. That list is the best
argument for running them again after any change to consensus, storage or start-up.

## 7. What went wrong on the way, and what it teaches

Each of these was found by a comparison with Go, not by a Rust test.

1. **A list with missing fields was decoded as a shorter list** where Go rejects it (audit 1).
   Lesson: decoders need differential fuzzing, not only vectors.
2. **The node could not open its database on the production storage type.** LevelDB's lock used
   two lock calls that conflict on SMB without `nobrl`. Found only on an SMB stand-in
   (`ae9fc0a`). Lesson: rehearse on the real filesystem type.
3. **Two orders for the validator set.** A Go QBFT node that has run since genesis sorts
   validators by bytes; one that restarted sorts them by checksummed text. The orders differ for
   some address sets, and with them the proposer of each block. A rehearsal must use addresses
   that sort differently and a network where every node has restarted, or it proves nothing.
4. **The first proposal was sent before any peer was connected** when Rust validators were the
   first proposers (finding W-4). Rust now waits up to 1 s for its first peer; this is a
   deliberate, documented difference.
5. **Two nodes dialling each other at the same instant** refuse each other and retry in step.
   Go has the same weakness; Rust adds up to 1 s of random delay (`fb811ef`).
6. **The container's shell swallowed the stop signal.** With Debian's `sh` as process 1 the node
   never received SIGTERM, so every stop in the first rehearsal was really a kill. The image now
   uses busybox `sh`, as the Go image does, and the deployment pipeline tests for it (`5666f75`).
7. **Behaviours that look like bugs but are Go's**, and are kept identical on purpose: the first
   empty block after a rejoin comes about 62 s after its parent; a round timeout can jump two
   rounds; the chain stalls in round 0 while the proposer is down and transactions keep arriving;
   after a kill both nodes rewind to the last clean stop. The evidence for each is in
   `acceptance/STATUS.md` and `AUDIT-5.md`.
8. **Go's command-line grammar** (flags are only valid after their own subcommand) and its
   password prompts had to be reproduced because the production start line depends on them
   (`3aedf42`, `6cacc24`).
9. **Log search was slow without the bloom index** (25 s for `eth_getLogs` over 2,000,000
   blocks). The index was ported; it is byte-identical to Go's and the query takes about 1 s
   (`6e77d93`, `0373415`).
10. **Timing measured on a loaded machine is worthless.** One rehearsal was thrown away because
    of a load test running beside it (the lead's mistake). The rehearsal now records the
    machine load with every check, and the batch and benchmark scripts refuse to start on a busy host.

## 8. Differences from Go and known gaps

The maintained list is "Known differences from Go" in `README.md`. The ones an operator should
know:

- A validator with static peers waits up to 1 s for its first peer before sealing.
- Static peers are redialled with up to 1 s of random extra delay.
- Values Go stores in random map order are written sorted.
- A qlight client reconnects after losing its server (Go's cannot).

Not done or not verified when the agents were stopped (the owner cut the team to two agents on
2026-12-03 because the usage budget was running out):

- CPU and memory at half of Go: **not shown**. Indicative numbers only: about equal when idle;
  about 0.4 of Go's memory while importing or catching up (`STATUS.md`, `acceptance/cifs/README.md`).
- A cold start of an all-Rust network on Linux takes up to about 40 s to connect all static
  peers (Go: about 5 s). It does not affect a mixed network.
- A long `eth_getLogs` scan is not cancelled when the client disconnects.
- Dashboard metrics: 53 of 76 names were checked, plus the database and trie meters; the full
  76-name comparison on Linux was not done.
- qlight with private transactions and TLS was tested at crate level, not through the node.
- `bootnode` was not compared with Go's on a live network.
- The rolling replacement of the remaining nodes (stages 2–5) was not rehearsed.
- Snap sync as a client is ported and has a smoke test (`bin/geth/tests/smoke_snap_sync.py`),
  but its row in `STATUS.md` was not re-judged by the auditor; full and fast sync were.
- Not ported: everything listed as out of scope in section 2.
- The wiring of extension, permissioning, `dumpconfig` and qlight into the node passed its
  tests but was not audited independently.

## 9. Maintaining it

### 9.1 Build and run

```sh
cargo build --release --locked -p quorum-geth      # binary: target/release/geth
cargo test -p quorum-istanbul                      # one crate
C=$(git rev-parse --short=7 HEAD)
docker build --platform linux/amd64 --build-arg COMMIT=$C -t <registry>/quorum-rs:$C .
```

The Rust version is pinned in the `Dockerfile` (1.100.1). The image must keep busybox as
`/bin/sh`; the probe is in the README section "Node image".

### 9.2 What the tests need (important)

Most differential tests need things that are **not in this repository** and that they look for
at fixed paths on the machine the port was made on (`/Users/henry/source/quorum-rs-toolchain`;
65 files refer to it):

| Need | What it is | How to recreate |
|---|---|---|
| `gobin/` | Go binaries used as the oracle: `geth`, `evm`, `bootnode`, `rlpdump`, `ethkey`, `devp2p` and a few small helper programs | Build the GoQuorum 24.4.1 checkout with Go 1.20; the helpers' sources are in the `tests/oracle` directories of the crates that use them |
| `ethereum-tests/` | The Ethereum test fixtures at commit `c600d7795aa2ea57a9c856fc79f72fc05b542124` (the commit GoQuorum pins) | `git clone` and check out that commit |
| `scratch/auditor/datadirs/` | The 11 Go data directory archives (422 MB) | `acceptance/compat/make_datadirs.py`; checksums in `acceptance/compat/ARCHIVES.sha256` |

Individual tests accept overrides (`QUORUM_GETH`, `QUORUM_GO_DATADIR_ARCHIVES` and others; search
the test file for `QUORUM_`). There is no single variable for the whole directory yet. The
first maintenance task we recommend is to keep a copy of this directory with the repository's
CI and to add one root variable. Until then, `QUORUM_NO_GO_ORACLE=1` runs the tests that need
no oracle and prints the ones it skips, which is **not** a pass.

### 9.3 Making a change safely

1. Find the Go function. It is the specification; read it including its error paths.
2. Find the Rust counterpart under the same file name (section 4).
3. Write the test first. If the behaviour is in the strict scope, the test compares with Go:
   a vector dumped from Go, a fixture, or a small Go program used as oracle.
4. Change the code and run the crate's tests, then the rungs of section 6 that the change can
   reach: anything in `types`, `vm`, `state`, `core` runs the fixtures (`crates/tests`); anything
   that writes to disk runs `acceptance/compat/check.py`; anything in consensus, `p2p` or `eth`
   runs its `acceptance/interop/` row in both arrangements; anything in start-up, shutdown or
   storage runs `acceptance/profile/rehearse.py`.
5. Never weaken or skip a failing test to get a green run. Report it.
6. If the change is a deliberate difference from Go, add it to the README list.

### 9.4 When GoQuorum or go-ethereum changes

The port follows GoQuorum 24.4.1. To take a Go change, diff the Go file, apply the same change
to the Rust file of the same name, and port the Go test that came with it. Because file and
function names follow Go, a Go diff is usually a usable to-do list.

### 9.5 Debugging tips

- Run the Go node and the Rust node on copies of the same data directory and compare RPC answers;
  `acceptance/compat/check.py` automates this.
- For consensus problems compare the two nodes' logs around the same block; message names and
  round numbers match Go's.
- A mismatch in a state root is found fastest with the fixture runner or `evm --json` traces
  (`bin/evm`), which are byte-comparable with Go's.
- Memory: the Rust heap (mimalloc) and LevelDB's C heap are separate; `acceptance/cifs/big/attr.sh`
  shows how they were told apart.

### 9.6 Deploying

The deployment pipeline and its runbook are in the infrastructure repository, not here. It
replaces the image of one node at a time, refuses images whose shell does not pass the stop
signal, and has a rollback action. Cluster details are deliberately kept out of this file.

## 10. CPU and memory: what was done, what was measured

**The target (half of Go's CPU and memory) has not been shown, and for an idle node it is not
met.** The owner deferred the criterion on 2026-12-02 and moved its measurement to the cluster.
Everything below was measured on a laptop or in local containers and is indicative only.

### 10.1 Qualitative analysis: where the savings come from

Savings that come with the language, with no special effort:

- **No garbage collector.** A Go program lets its heap grow to about twice the live data before
  it collects, and spends CPU on collecting. Rust frees each value when its owner goes away.
  This is the main reason for the memory ratios under load.
- **Fixed-size values.** `Address`, `Hash` and `U256` live on the stack or inline in their
  struct. Go's `*big.Int` and byte slices are separate heap objects.
- **No reflection.** RLP, JSON and TOML encoders are generated at compile time
  (`#[derive(...)]`); Go's walk the types at run time.
- **Build settings.** `opt-level = 3` and thin link-time optimisation (root `Cargo.toml`), and
  the `mimalloc` allocator in `geth` and `evm`.

Targeted work, each step measured against Go before and after:

| Area | Change | Commit |
|---|---|---|
| EVM | Faster interpreter loop: small result type, fast path for plain opcodes, hot opcodes inlined | `9f6344f` |
| EVM, state | Repeated writes to one storage slot are merged in the journal; faster hash maps for in-memory state; assembly Keccak for `SHA3`; call input borrowed instead of copied; buffers zeroed lazily | `e82611b`, `30e34fa` |
| EVM | Large EVM memory that is only partly touched is backed by `mmap`, so untouched pages cost nothing | `e637983` |
| Trie | In-place insert, compact full nodes, commit that consumes the tree instead of copying it, paged dirty-node table | `d50248e`, `b705459` |
| Database | No error-message allocation for "not found" in the LevelDB bridge; clean-cache chunks committed lazily; ordered in-memory database | `af6bfd9` |
| Block import | State prefetch only where it can pay for itself | `837db94` |
| Start-up | The state snapshot is rebuilt in the background, as in Go | `0da3b10` |

Rules that stop the footprint from creeping back (`PORTING.md` rule 7): no cache larger than
Go's default, no thread for which Go has no goroutine, no needless copies on hot paths.

### 10.2 Quantitative analysis: method

- **What is measured.** CPU = user + system seconds of the process; memory = peak resident set
  size. In containers: the cgroup's peak memory, split into *anonymous* memory (the heaps) and
  page cache (file data the kernel may drop), because only the first decides whether a pod is
  killed for memory. Retired CPU instructions are recorded too: they barely change with machine
  load, so they show whether an optimisation worked even on a busy machine. They are information
  only; the verdict stays on CPU time and memory.
- **Same work.** Go and Rust run the same inputs in alternation, and a run only counts if its
  *functional digest* (block hashes, state roots, receipts) equals Go's. A faster run that did
  less work is a FAIL (`CRITERIA.md` §0.4).
- **Noise.** The decision script (`acceptance/bench/run_candidate.sh`) refuses to run when the
  machine's load is above 2.0. Almost all numbers below were taken under higher load, which is
  why none of them is called a verdict.
- **Controls.** Go measured against Go must give a ratio near 1.0 and fail the 0.5 rule; a stub
  binary must fail on the digest (`acceptance/bench/controls/`).
- **Component first, then node.** Each layer (EVM, trie, database) was benchmarked alone against
  the same Go package before the node existed, so that a regression could be traced to a layer.

### 10.3 Quantitative analysis: results

Ratio = Rust / Go on the same workload; below 0.50 would meet the target.

| Workload | CPU | Peak memory | Source |
|---|---|---|---|
| `evm statetest`, 181 files | 0.35 | 0.05 | `README.md` footprint table (loaded machine) |
| `evm run`, CPU loop | 0.39–0.49 | 0.01 | same |
| `evm run`, 256 MiB memory program | 0.40–0.52 | 0.27–0.32 | same |
| Block import, 3,000 blocks / 12,003 transactions, macOS | 0.43 | 0.39 (140 MB vs 357 MB) | `STATUS.md`, W4 |
| Same import, one pair in Linux containers | 0.54 | 0.57 | `README.md` status line |
| Catching up 5,000 blocks from a peer, 2,000,000-block chain, 1 CPU / 2 GB container | 16.5–22 s vs 24–28.6 s | 0.42 (158–165 MiB vs 374–385 MiB) | `acceptance/cifs/README.md` |
| Building the log index for a 2,000,000-block chain | 112 s vs 214 s | 0.40 (538 MiB vs 1,362 MiB) | `acceptance/profile/`, `acceptance/cifs/` |
| Idle QBFT node, 120 s, macOS | 0.83 | 0.26 | `STATUS.md`, W3 (one run) |
| **Running node on the 2,000,000-block chain, container, quiet chain** | not measured | **about 1.0** (57–64 MiB vs 53–60 MiB) | `acceptance/cifs/README.md` |
| Block import by retired instructions | 0.50 (18.8 G vs 37.4 G; 0.59 three optimisation rounds earlier) | — | `README.md` |
| First open of a database Go closed with a 143 MB journal to replay | not compared | 180–183 MiB peak, 54–61 MiB of it anonymous; Go 194–388 MiB | `acceptance/cifs/` |
| Restart after a kill, no snapshot, 1 GiB container | — | Rust peak 407–528 MiB; Go was killed for memory in 1 of 2 runs | `acceptance/cifs/` |
| Trie alone, 300,000 leaves (component benchmark, before the last round) | 0.59 | 0.92 | `README.md` |
| LevelDB alone (component benchmark) | 0.78–0.90 | under 0.5 | `README.md` |

### 10.4 Conclusions

- Under work (executing transactions, importing, catching up, indexing) the port uses roughly
  0.35–0.55 of Go's CPU and 0.4–0.6 of its memory: near the target, not reliably under it.
- At rest in a container the two nodes use about the same memory. An idle node's memory is
  mostly fixed costs (database buffers, page cache, peer connections), which the port keeps at
  Go's sizes on purpose, and Go's heap is small when nothing happens. A network that is idle
  most of the time will therefore see little difference at rest and a clear one during sync,
  restarts and bursts.
- The database is the weakest part for CPU: the bundled C++ LevelDB does about the same work as
  Go's.
- Memory attribution on the 2,000,000-block chain: the Rust node's anonymous memory was 30–63 MiB;
  the rest of its peak was page cache. The first open after Go replays Go's journal inside the C++
  LevelDB heap (about 46 MB for a normal journal), which is why the start script's separate
  `geth init` step is worth keeping: it does the replay in a short-lived process.
- Neither node was ever killed for memory at the production limit (1 CPU / 2 GB) in these runs.

To reach a verdict: run the footprint harness (`acceptance/bench/`, container method in
`CRITERIA.md` §3.5) on the cluster with Go and Rust nodes on the same workload. To push the
idle numbers down, the places to look are the LevelDB cache and write-buffer sizes, the clean
trie cache, and an idle CPU profile of the peer and consensus timers.

## 11. Token use per agent

Counted from the session transcripts on 2026-12-03 after the final checks, one row per agent,
de-duplicated by request. "Cache read" is the conversation being re-read from cache on every
request; it is billed at a fraction of the normal input price and is by far the largest column
because long-running agents re-read their history thousands of times.

| Agent | Type | Model(s) | Requests | Output | Cache write | Cache read | Uncached input |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| chain (types first, then rpc, accounts, private, node, geth, miner) | sonnet-worker | claude-sonnet-5-5 | 3,185 | 3,276,278 | 11,315,195 | 704,198,499 | 6,524 |
| networking (foundation first, then p2p, eth, sync) | sonnet-worker | claude-sonnet-5-5 | 2,600 | 3,149,691 | 8,459,017 | 591,100,663 | 5,296 |
| evm (EVM, state, core, fixtures, now raft) | sonnet-worker | claude-sonnet-5-5 | 2,664 | 2,982,521 | 7,692,410 | 586,270,181 | 5,402 |
| storage (database, trie, snapshot, clique, IBFT/QBFT, now extension) | sonnet-worker | claude-sonnet-5-5 | 2,718 | 2,857,724 | 8,364,733 | 598,320,603 | 5,554 |
| auditor (acceptance criteria, audits, harnesses) | opus-high | claude-opus-5-5 | 2,148 | 1,646,409 | 10,531,913 | 474,972,177 | 4,532 |
| lead (this session) |  | claude-fable-5-2 | 728 | 726,437 | 2,388,753 | 165,474,243 | 1,486 |
| helper: Common crate completion | sonnet-worker | claude-sonnet-5-5 | 63 | 171,142 | 290,011 | 10,953,205 | 130 |
| helper: Port IBFT core to Rust | opus-high | claude-opus-5-5 | 55 | 140,288 | 270,320 | 9,615,079 | 112 |
| helper: Port QBFT core to Rust | opus-high | claude-opus-5-5 | 59 | 129,621 | 379,281 | 11,302,698 | 120 |
| helper: RLP hardening and derive macro | opus-high | claude-opus-5-5 | 44 | 117,396 | 222,919 | 7,103,708 | 92 |
| helper: Port Go trie package to Rust | sonnet-worker | claude-sonnet-5-5 | 37 | 95,638 | 243,211 | 5,864,851 | 76 |
| helper: BLS12-381 precompile ports | opus-high | claude-opus-5-5 | 46 | 85,458 | 169,331 | 5,639,002 | 96 |
| helper: Port EVM precompiled contracts | sonnet-worker | claude-sonnet-5-5 | 34 | 57,894 | 160,166 | 4,018,387 | 68 |
| helper: Port sethead and repair tests | sonnet-worker | claude-sonnet-5-5 | 22 | 22,799 | 106,370 | 1,991,628 | 46 |
| helper: CIFS pass on final image | sonnet-worker | claude-sonnet-5-5 | 28 | 22,405 | 241,815 | 1,823,946 | 56 |
| helper: Port misc and private core tests | sonnet-worker | claude-sonnet-5-5 | 29 | 11,967 | 187,940 | 4,120,626 | 60 |
| helper: Port blockchain_test.go and snapshot tests | sonnet-worker | claude-sonnet-5-5 | 24 | 11,259 | 179,231 | 3,375,937 | 52 |
| helper: Port tx_pool and tx_list tests | sonnet-worker | claude-sonnet-5-5 | 11 | 6,243 | 101,738 | 743,100 | 22 |
| helper: Wait placeholder check | Explore | claude-haiku-5-5 | 2 | 1,226 | 21,840 | 19,386 | 4 |
| helper: Wait for background tasks | Explore | claude-haiku-5-5 | 2 | 502 | 14,573 | 24,474 | 6 |
| helper: placeholder | general-purpose | claude-sonnet-5-5 | 1 | 131 | 16,190 | 18,274 | 2 |
| **Total** |  |  | 14,500 | 15,513,029 | 51,356,957 | 3,186,950,667 | 29,736 |

How to read it: the four porting agents and the auditor account for most of the work; the lead
(this report's author) planned, reviewed, re-ran results and wrote the deployment pipeline. The
short "helper" rows are single-unit tasks at the start and one scripted test run at the end.
The count stops when this report was written; the commit and the final message are not in it.
