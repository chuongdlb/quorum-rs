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
node of it has passed the rehearsal for replacing a single validator of a Go QBFT network, and the
rehearsal of replacing all five nodes one after another has passed after re-judging; it has
not been deployed anywhere, the footprint target is not shown, and the overall goal is not yet
complete.

| Criterion | State on 2026-12-03 | Evidence |
|---|---|---|
| Function at protocol level | Ethereum fixtures: every per-test outcome equal to Go's. Go and Rust nodes reach consensus together under clique, IBFT, QBFT and raft, and sync from each other. Private transactions, multiple private states, permissioning, contract extension and qlight are ported and wired; the wirings of the last three were audited on 2026-12-04 (section 8; one qlight server defect found, fixed and re-judged) | `README.md` table, `acceptance/STATUS.md` |
| Data written by Go | 11 of 11 Go data directories pass in both directions (Rust continues Go's data, Go continues Rust's), run natively on macOS; in Linux containers the auditor re-ran three (clique, private transactions, multiple private states), and QBFT data is covered there by the rehearsals below | `AUDIT-4.md`, `AUDIT-5.md`, `STATUS.md` |
| CPU and memory at half of Go | **Not shown; deferred by the owner.** Near the target under load, about equal to Go at rest | section 10 |
| Code pushed to the owner's GitHub | Yes, private repository `quorum-rs`, branch `main` | |

> **Where the rehearsals ran, and what was not touched.** Every rehearsal of replacing validators
> described in this report was run in Docker containers on the developer's Mac. It is a local
> test network with freshly generated keys and freshly generated chain data, shaped like
> production: the same start command, flags, block periods, limits and peer layout. **Nothing has
> been created, changed, restarted or deployed on the production cluster.** The cluster was only
> read (get, top, logs), to learn its shape. The container names in the rehearsal are the same as
> the production pod names, so a name seen in a rehearsal log or result file says nothing about
> the cluster.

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

**Replacing the nodes one after another (rehearsed 2026-12-04, `acceptance/AUDIT-5.md` §H).** On
the same image, in the production state (every Go node restarted once), after a Go→Go control:
validators 1, 3, 4, 5 and the follower node 2 were replaced by Rust one at a time. Every step
passed clean stop and start, catch-up, peer counts, no wedge and agreement; while a validator was
down the chain kept committing with 3 of 4. On the all-Rust network a clean restart, a hard kill
and a rollback of one node to Go on Rust-written data passed. Raw score 53 of 59; the auditor
re-judged the 6 failures: 4 timestamp checks were too strict (Go itself gives the same spread),
1 was a script crash under machine load, and 1 lost proposer turn is a Go behaviour that Go
reproduced 2 of 2 times in a direct probe (12.20). Cold start of all five nodes on a quiet
machine: Rust 36.5 to 37.6 s to a full static mesh and 54 to 57 s to the first block; Go 36.3 to
36.7 s and 55 to 57 s. Nothing in it is specific to Rust; the earlier "Go about 5 s" figure was
wrong (12.7). One run per stage.

**First production swap (2026-12-04, by the owner's pipeline run; watched read-only by the lead).**
Validators 1 and 3 were replaced on the production cluster with the image of `0373415`. Both
opened their data on the real Azure Files shares at the block the Go node had stopped at, with no
lock or permission error, rejoined their peers and took part in consensus; validator 1 proposed a
block that the others committed. While the third node (validator 4) was stopped, the chain did
not commit a block for 3 minutes (one block at round 4): one of the just-swapped validators had
moved to higher rounds alone through the left-over timer described in 12.20, and with one
validator down the remaining three had no quorum in any single round until their rounds met.
The pipeline saw that the chain was not advancing, started validator 4 again unchanged on Go
and stopped. Nothing was lost and the chain returned to round 0. In this incident only a Rust
node was seen moving alone; that Go does the same rests on the local probe of 12.20, not on a
production observation. The pipeline now stops a validator only after three consecutive blocks
in the normal rhythm. State after the run: validators 1 and 3 on Rust, the other three on Go.
A memory reading taken minutes later corrects the expectation in section 10.4: a Go node that
had just restarted used about 100 MiB, the same as the two Rust nodes at the same age, so
Go's 370 to 1,175 MiB is growth over 41 hours and the comparison must be made at equal uptime.

**All five nodes on Rust (2026-12-04, about 09:07 UTC, second pipeline run by the owner).**
Validators 4 and 5 opened their data at the block the Go node had stopped at and proposed
blocks at round 0. Node 2 (not a validator) restored its copy at block 934,015 and synchronised
about 1.14 million blocks from the other Rust nodes in about 5 minutes. During the run one
block needed round 2; there was no stall. No pod restarted. In the following 75 minutes every
block was committed at round 0.

First footprint readings on the cluster (cAdvisor; Go after about 39 hours of uptime, Rust
after 1 to 2 hours, so this is **not** yet a comparison at equal uptime and not a verdict):

| Node | Go RSS MiB | Rust RSS MiB | Go CPU s/h | Rust CPU s/h (idle, 09:18-10:20) |
|---|---|---|---|---|
| validator 1 | 366 | 223 | 2.3 | 3.3 |
| node 2 | 2,419 | 778 | 38.2 (19.9 in a 30-minute window) | 2.5 |
| validator 3 | 365 | 506 | 2.4 | 3.3 |
| validator 4 | 1,144 | 300 | 3.5 | 3.3 |
| validator 5 | 429 | 226 | 2.7 (3.0 in a 30-minute window) | 3.4 |
| total | 4,723 | 2,033 | 49.0 | 15.8 |

What the readings say, plainly: in total, memory is at 0.43 and CPU at 0.32 of Go, and both
come almost entirely from node 2. An idle Rust validator does **not** use less CPU than an idle
Go validator (about 3.3 s per hour against 2.3 to 3.0), and validator 3 uses more memory than
its Go figure. Before node 2 synchronised, the Rust validators held about 95 to 110 MiB, the
same as a freshly started Go validator; serving node 2's synchronisation raised them to 223 to
506 MiB and the memory has not been given back since. The per-node target of one half is
therefore not shown for the validators.

Later readings (12:45 UTC, 3.7 to 4.8 hours of uptime) are unchanged: RSS 230 / 779 / 512 /
306 / 233 MiB for nodes 1 to 5 (total 2,060, 0.44 of Go), idle validator CPU about 3.3 s per
hour. Shown these numbers, the owner judged the footprint criterion acceptable as
"approximately" met (2026-12-04). The cause of the memory kept after serving a synchronisation
and of the idle CPU was not determined; a local diagnosis was started and stopped on that
decision. An equal-uptime reading (39 hours) was not yet available when this was written.

What these runs do **not** cover, and what therefore remains a risk of the first real swap:

- A long run on the real Azure Files service (two nodes have run on it since 2026-12-04).
- The deployment pipeline's changing steps: they have only been run as dry runs.
- For the rolling replacement: more than one run per stage, a validator-set checkpoint (the
  epoch is 30000 blocks and none was crossed), block numbers above 1024, the chart-rendered
  start line, and SMB volumes inside a network.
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
| `map` iteration (random order) | `HashMap` (random) or `BTreeMap` (sorted) | Where Go's random order reaches the disk, Rust writes the receipts of multiple private states sorted and the snapshot journal in its own arbitrary order; Go reads both (12.4) |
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

This section stays as the short list; the reasoning behind each item (what was compared, what was
ruled out, the options and the decision) is in section 12.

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
- Values Go stores in random map order are not byte-comparable: Rust writes the receipts of
  multiple private states sorted and the snapshot journal in its own arbitrary order (12.4).
- A qlight client reconnects after losing its server (Go's cannot).

Not done or not verified when the agents were stopped (the owner cut the team to two agents on
2026-12-03 because the usage budget was running out):

- CPU and memory at half of Go: **not shown**. Indicative numbers only: about equal when idle;
  about 0.4 of Go's memory while importing or catching up (`STATUS.md`, `acceptance/cifs/README.md`).
- A cold start of all five nodes takes about 37 s to connect all static peers and about 55 s
  to the first block. An all-Go network takes the same (measured 2026-12-04, 12.7); the earlier
  statement here that Go needs about 5 s was wrong.
- A long `eth_getLogs` scan is not cancelled when the client disconnects.
- Dashboard metrics: 53 of 76 names were checked, plus the database and trie meters; the full
  76-name comparison on Linux was not done.
- qlight with private transactions and TLS was tested at crate level, not through the node.
- `bootnode` was not compared with Go's on a live network.
- The rolling replacement (stages 2–5) was rehearsed once (section 1); its short-epoch stage
  and the chart-line variant were not run.
- Snap sync as a client is ported and has a smoke test (`bin/geth/tests/smoke_snap_sync.py`),
  but its row in `STATUS.md` was not re-judged by the auditor; full and fast sync were.
- Not ported: everything listed as out of scope in section 2.
- The wiring of permissioning, contract extension, qlight and snap sync into the node was
  audited on 2026-12-04 (`acceptance/AUDIT-5.md` §I). Permissioning (v2), extension and snap
  sync pass in every Go/Rust pairing. qlight passes with Rust as client; with Rust as server
  the audit found F-6 (the `[Node.QP2P]` section of a config file was ignored, so the server
  listened on the default port), fixed in `cc02579` with tests and re-judged: qlight now
  passes in both arrangements (AUDIT-5 §I.3). Not covered by the audit: permissioning
  v1 and on raft, extension cancel/reject and across a restart, qlight TLS, snap-sync resume.
  The audit also found that one permissioning check always passes and that the extension
  flow it ran is not in the repository; both are test gaps, not product defects.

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

Nothing in this section has been run against the production cluster: the cluster was only read
(get, top, logs), and every rehearsal ran in local Docker containers (section 1).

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

**Go baseline on the production cluster (read-only, 2026-12-04).** Before any swap, the five Go
pods were sampled for one hour (30 samples, 2 minutes apart) about 39 hours after their last
start, on a chain that is almost idle (one block per 60 s, nearly all empty):

| Node | CPU, average (cumulative CPU seconds since start) | Working set | Of it anonymous (RSS) |
|---|---|---|---|
| validator 1 | 1.0 m (89 s) | 370 MiB | 366 MiB |
| node 2 (non-validator, restores its data at start) | 5.3 m (1,488 s) | 2,427 MiB | 2,419 MiB |
| validator 3 | 1.0 m (92 s) | 375 MiB | 365 MiB |
| validator 4 | 1.5 m (135 s) | 1,175 MiB | 1,144 MiB |
| validator 5 | 1.1 m (104 s) | 433 MiB | 429 MiB |

Two things follow for the verdict. First, the memory of a long-running Go node in production is
several times what a freshly started Go node showed in the local containers (53 to 60 MiB), and
it is anonymous memory, not page cache; the "about 1.0 at rest" row in 10.3 therefore
understates Go's real footprint, and the Rust node's local peaks (72 to 151 MiB, 30 to 63 MiB
anonymous) would be under half of every row above. That is an expectation, not a result: the
Rust node has not run on the cluster. Second, the validators' CPU is 1 to 2 millicores, the
resolution of `kubectl top`, so the CPU half can only be judged from the containers' cumulative
CPU seconds over equal uptimes (the node's cAdvisor metrics), not from `kubectl top`.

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

## 12. Technical problems one by one: analysis and reasoning

Sections 7 and 8 list what went wrong and what differs. This section gives, for each technical
problem met in the port, the reasoning in five short parts: the symptom or question, the
analysis, the options considered, the decision, and how it was verified and what stays open.

How to read it:

- Sources are named in each part. `AUDIT-n` is `acceptance/AUDIT-n.md`, `STATUS` is
  `acceptance/STATUS.md`, `cifs README` is `acceptance/cifs/README.md`. Go paths are in the
  GoQuorum 24.4.1 source tree; Rust paths are in this repository. Result files that were kept only
  in the developer's scratch directories are said to be "not in the repository".
- **"Reasoning not recorded"** means: we looked in the audit files, the `STATUS` rows, the commit
  messages and the code comments and found no statement of why. It does not mean there was no
  reason. Where this phrase appears, do not treat our description as the reason.
- **"Lead's reasoning (added 2026-12-04)"** marks a paragraph the lead wrote for this report from
  memory of the decision, because nothing was written down when it was made. Treat it as the
  author's account, weaker than a record from the time, and check it against the code before
  relying on it.
- Rust terms, once: a *crate* is a compilation unit (like a Go module); an *enum* is a type with
  alternatives (like a Go interface with a closed set of implementers); a *trait* is an interface;
  a `Mutex<T>` is a lock that owns the data it protects; an OS *thread* is a thread of the
  operating system, a *tokio task* is a goroutine-like unit that runs on a small pool of threads;
  `BTreeMap` is a map that iterates in sorted key order, `HashMap` a map whose order is random
  (like a Go `map`); `unsafe` marks code the compiler cannot check (used for C calls).
- The work ran from 2026-12-02 to 2026-12-03. A later commit (`2f6c726`, 2026-12-04) added a
  rolling mode to the rehearsal script; its result (2026-12-04) is in AUDIT-5 §H, section 1 and
  12.20, and it corrects the cold-start part of 12.7.

Where section 7 gives the short version, this table points to the reasoning:

| Section 7 item | Subsection |
|---|---|
| 1 RLP | 12.3 |
| 2 database lock on SMB | 12.5 |
| 3 two validator orders | 12.6 |
| 4 first proposal before any peer | 12.7 |
| 5 simultaneous dial | 12.8 |
| 6 shell and SIGTERM | 12.9 |
| 7 behaviours that are Go's | 12.10 |
| 8 command line and passwords | 12.11 |
| 9 log index | 12.12 |
| 10 timing on a loaded machine | 12.14 |

Subsections 12.1, 12.2, 12.4, 12.13 and 12.15 cover choices and findings that section 7 does not
list. 12.16 to 12.19 are further problems with a recorded analysis.

### 12.1 Design choice: keeping Go's on-disk format, and the C++ LevelDB bridge

**Symptom / question.** The owner required that the port open a Go data directory as it is and
that Go open what the port wrote, so a rollback is always possible (section 2, `PORTING.md` rule
10). Go stores chain data in goleveldb, a Go rewrite of LevelDB. Which store should the Rust side
use to read and write the same files?

**Analysis.** `crates/ethdb/src/leveldb/mod.rs` records the basis: goleveldb implements the
LevelDB file format, so a directory written by either side can be opened by the other, and the
options follow Go's `ethdb/leveldb/leveldb.go`. Tests then found two places where upstream C++
LevelDB and goleveldb disagree, and both were patched in the vendored copy (module comment):

- the bloom filter policy name (patched so that goleveldb can read the files Rust writes);
- the sequence number written into the MANIFEST. Upstream writes the newest sequence handed out;
  goleveldb skips journal batches below that sequence, so a directory that Rust had closed or
  crashed with unflushed logs lost data when Go reopened it (commit message of `8c6f176`).

A third difference, file locking, is in 12.5. The cost side comes from the measurements in
section 10: the component benchmark of LevelDB alone gives a CPU ratio of 0.78 to 0.90 against Go
(`README.md` footprint table), and section 10.4 calls the database the weakest part for CPU. The
record has no measurement of LevelDB's share of a whole node's CPU, so none is given here. The
memory of the C++ library sits on the C heap, outside Rust's allocator; the first open after Go
replays Go's journal in about 46 MB of that heap (cifs README, section 10.4).

**Options considered.** The record shows one option: the vendored Google LevelDB 1.22.
`PORTING.md` rule 8 allows "an on-disk LevelDB-format store" from crates.io as a primitive and
names none. Section 5.3 says the C++ library was the lowest-risk way to get an identical on-disk
format. Why RocksDB, a reimplementation of LevelDB in Rust, or a crates.io LevelDB crate were not
chosen: reasoning not recorded (we searched all text files outside the directories named `leveldb` for
"RocksDB", "rusty-leveldb" and "reimplement"; the only hits are this report and a comment in
`bin/bootnode/src/goflag.rs` about Go's `flag` package, which is unrelated to storage).

**Lead's reasoning (added 2026-12-04).** The requirement is two-way: Go must reopen what Rust wrote, or there is no rollback. That rules
out RocksDB at once: it can read LevelDB files but writes its own format, which goleveldb cannot
open. A LevelDB written in Rust (a crates.io crate or our own) would produce the right format in
principle, but the risk sits in the rare paths (crash recovery, compaction, the MANIFEST), where a
mistake silently loses data and shows up only after a rollback. The C++ library is the reference
implementation of the format that goleveldb itself was written against, so every difference found
is a small, nameable patch (two so far, plus the lock). The price was accepted knowingly: the
database is the one component where Rust code is not doing the work, so it is also where the CPU
saving is smallest (section 10.4).

**Decision.** `1d3c188` added the store: the vendored sources in `crates/ethdb/leveldb`, built by
`crates/ethdb/build.rs`, behind a C shim (`crates/ethdb/leveldb/shim/shim.cc`) and a Rust wrapper
(`crates/ethdb/src/leveldb/mod.rs`). Patches followed in `8c6f176` (MANIFEST sequence) and
`ae9fc0a` (lock, 12.5). The freezer and the `core/rawdb` key schema are Rust code in the same
crate.

**How it was verified, and what remains open.** Go and Rust open each other's LevelDB directories
in tests that alternate the two (`cdee0bb`). The auditor's sweep of every key of all 11 Go data
directories reads identically in Go and Rust (AUDIT-1 P-1; again at `c7f2fd7`, AUDIT-2 R-0), and Go
reads databases that Rust wrote (AUDIT-2 R-1). Open: the CPU cost of the bridge has no verdict
(section 10 is indicative only); `Stat` supports a subset of Go's properties (`README.md`); the
README line saying the lock path "has never been compiled or run" on Linux is out of date (see
12.5).

### 12.2 Design choice: threads against async, and how goroutines were mapped

**Symptom / question.** Go's engines are written with goroutines, channels, `select`,
`time.AfterFunc` and mutexes. Rust offers OS threads and async tasks. What does each Go construct
become, and where does each kind of Rust concurrency go?

**Analysis.** The rules on record are `PORTING.md` rule 7 ("do not spawn threads Go does not have a
goroutine for") and the scope note that internal threading is flexible. Section 5.2 gives the
resulting split: tokio for `p2p`, `eth`, `rpc` and parts of `node`; plain threads for consensus,
block processing, the miner and the database. In `crates/p2p/src/server.rs` the server runs as one
tokio task plus the listener, dial and discovery tasks; each connection and peer is a task and there
is no thread per peer (module comment).

For the consensus engines the code comments give the mapping:

- QBFT core, `crates/istanbul/src/qbft_core/handler.rs`: Go's `handleEvents` goroutine, which
  `select`s over three subscriptions, becomes one handler thread with a single subscription to all
  five event types. Events are handled in the order they were posted. Go's `select` picks among
  ready channels at random, so this order is one of the schedules Go can run.
- Timers, `crates/istanbul/src/qbft_core/timer.rs`: `time.AfterFunc` becomes a cancellable timer
  that waits on its own thread. `stop` never waits for a callback that already started, as in Go.
- Locks, `crates/istanbul/src/qbft_core/core.rs`: every field the Go goroutines change lives in
  `CoreState` behind `current_mutex`. Each entry point locks it once, so no interleaving that Go's
  lock would forbid becomes possible; Go's other locks keep their sites and their order.
- IBFT core, `crates/istanbul/src/ibft_core/core.rs`: the same pattern with one state mutex, and
  separate mutexes for the timers so that `Stop` never needs the state lock.
- Raft, `crates/raft/src/handler.rs`: the module comment says "Threads replace goroutines" and
  lists the event loop, the proposal server, the role-change handler, the mined-block forwarder
  and the transport's accept loop.
- One deliberate difference: Go's `Start` launches the handler goroutine before `startNewRound(0)`.
  Rust starts the round first, with the subscription already in place, which avoids a Go race where
  an event is handled before `c.current` exists (a nil dereference) (`handler.rs`).

**Options considered.** Alternatives are not discussed in the record. Why network code is async and
consensus code uses threads: reasoning not recorded. Section 5.2 only states the rule and two
traps (do not hold a `std::sync::Mutex` across an `.await`; do not call blocking code directly in
an async task).

**Lead's reasoning (added 2026-12-04).** Network code holds many connections that are idle almost all the time; a task per connection costs
a few kilobytes where a thread costs a stack, which is the same reason Go uses goroutines there.
Consensus, block execution and the database are different: they compute or block on disk, there
are only a handful of them, and they had to be compared step by step with the Go engines. One
thread per Go goroutine, with Go's locks at Go's sites, keeps the two programs line-for-line
comparable (that is what made the 42,000-event lockstep test possible) and keeps blocking database
calls off the async threads, where they would stall every connection.

**Decision.** The split above, in the crates named. Each consensus entry point is serialised by one
lock; timers run on their own threads.

**How it was verified, and what remains open.** The Rust IBFT and QBFT cores were run in lockstep
with the unmodified Go cores through build-overlay hooks, 42,000 events each, with outputs
including signatures and state identical (`ab4f3c0`). Go and Rust validators in one network pass
for IBFT and QBFT (AUDIT-4 A.2, STATUS). AUDIT-4 V-6 found that one mixed-network scenario test
cannot detect a wrong quorum rule, because a Go survivor stalls the chain either way; the rule is
guarded by the lockstep test. Open: only one of Go's possible event schedules is run; the footprint
cost of one thread per pending timer was not measured in anything we found.

### 12.3 RLP: a short list decoded as a shorter list, and integers above 256 bits

**Symptom / question.** AUDIT-1 compared 295,299 typed RLP inputs through Go and Rust (every
header, body, block, transaction and receipt of four Go data directories, plus 18 deterministic
mutations of each seventh block and each fifth transaction or receipt). Both sides must give the
same accept or reject decision. At `38f3ffc` one input differed: a mutated D5 block body whose last
transaction lacked its v, r and s fields. Go rejected it; Rust returned a body with 4 transactions
instead of 5. A second question was how to treat integers wider than 256 bits.

**Analysis.** Go's struct decoder (`rlp/decode.go:396-401`) converts the end-of-list marker coming
from a field into the error "too few elements". Rust's list decoder (`crates/rlp/src/lib.rs`,
`decode_elems`) treated that marker, when returned by an element's own decoder, as the end of the
enclosing list. Hand-written decoders built on `ListDecoder::next` pass the marker through, so the
pattern reached transactions, headers, logs, access lists, stored receipts and several accessors
(AUDIT-1 W-1). Vectors built by Go for six element types all showed Go rejecting and Rust accepting
one element. Ruled out as not a finding: different error wording (7,066 inputs differ in the base
message, AUDIT-1 D-1), because wording is node level in the owner's scope. Ruled out as
protection: block import would still catch a truncated body or receipt list through the
transaction or receipt root. AUDIT-1 also names a future exposure: once the `eth` messages were
ported, Go would reject such a message and the peer, which the old Rust code would not have done.

The 25 declared cases are the other half of the same comparison. Go accepts 173,836 inputs; Rust
accepts 173,811 with identical re-encoding and hash. The remaining 25 (24 transaction inputs and 1
body) hold a field wider than 256 bits, which Rust rejects with "input string too long for
*big.Int" (AUDIT-1 P-6). Go's `*big.Int` has no size limit (`rlp/decode.go`, `decodeBigInt`). Rust
decodes into `U256`, a fixed 256-bit integer (section 5.1), and `crates/rlp/src/lib.rs` documents
the extra range check. The README lists it as a known difference. Why a fixed width was accepted
as a difference rather than a wide integer type everywhere: reasoning not recorded (section 10.1
lists "fixed-size values" as a footprint saving, but not as the reason).

A real consequence was found later: Go applies a contract-extension share whose balance is at least
2^256, Rust refuses it, so two parties of one private contract would hold different private
states. It needs a hand-made payload, no EVM execution can produce such a balance, and public
consensus is not affected (AUDIT-5, "Extension: the 2^256 balance divergence", from code reading).

**Options considered.** For the short list, the record describes one fix; alternatives:
reasoning not recorded. For the width, the only alternative visible in the record is Go's unlimited
integer, which was not taken (reasoning not recorded).

**Lead's reasoning (added 2026-12-04).** Every integer that can appear in valid consensus data fits in 256 bits: EVM words, balances,
gas prices, signature values, difficulty. A fixed 256-bit type lives on the stack and never
allocates, while an unlimited integer allocates on every arithmetic step; this type is used in
the hottest loops of the EVM. The cost is that Rust rejects at decoding what Go rejects, if at
all, only at a later validation step. We accepted that as a declared difference because such an
input cannot be part of a valid block; the extension case above is the one known place where the
two stages differ in effect, and it needs a hand-made payload.

**Decision.** `4d5cc26` makes a list element whose own list is too short an error and never the end
of the outer list (`crates/rlp/src/lib.rs`, `crates/rlp/src/__private.rs`), with regression tests
in `crates/rlp/tests/short_element.rs` and `crates/types/tests/short_elements.rs`. The 256-bit
limit stays and is declared in `README.md` ("Known differences"). The extension divergence is pinned
by the test `known_divergence_balance_of_257_bits_or_more` (`crates/extension/src/tests/oracle.rs`).

**How it was verified, and what remains open.** AUDIT-1 re-ran the whole corpus at `4d5cc26`: 0
inputs that Go rejects and Rust accepts, and the same 25 declared cases. The regression tests are
not vacuous: copied onto the old code they fail 4 of 7 and 6 of 6. The fix also changed
`ListDecoder::next`, which the database accessors use, so the sweep of all 11 data directories was
repeated and was identical (AUDIT-2 R-0). Open: the 25 cases and the extension divergence remain;
`STATUS` keeps the RLP row at "partial" because the differential check is wider than this corpus.

### 12.4 Values that Go stores in random map order

**Symptom / question.** Comparing databases written by the port with databases Go builds from the
same blocks, two kinds of value differed in bytes but not in content: the stored receipts of
multiple private states (`PSReceipts`) and the snapshot journal (AUDIT-2 N-1, R-2). Is writing them
in a different order safe?

**Analysis.** In Go both are built by ranging over a map. `convertPrivateReceiptsForEncoding`
(`core/types/receipt.go:597`) ranges over the map of receipts per private state. The diff-layer
journal writer (`core/state/snapshot/journal.go:296-313`) ranges over `destructSet`, `accountData`
and `storageData`. Go's order is random, so two Go imports of the same chain already differ: of
the 10 stored receipts of D6 that carry `PSReceipts`, the original Go data and a Go re-import agree
on only 8 (AUDIT-2 R-2). On the read side Go does not depend on the order: the journal loader
(`core/state/snapshot/journal.go:205-245`) puts the entries into maps, and
`convertPrivateReceiptsForDecoding` returns a map.

**Options considered.** The audit classed this as "not a finding" because Go's own output is not
stable (AUDIT-2 summary, N-1). Writing in Go's order is not possible, as that order is random.
Choosing sorted over another fixed order: reasoning not recorded.

**Lead's reasoning (added 2026-12-04).** Any fixed order is equally correct for Go's reader. Sorted was chosen for the receipts because it
makes two Rust runs produce identical bytes, so databases can be compared with a plain byte diff
in tests, which Go's own output does not allow.

**Decision.** Receipts: `crates/types/src/receipt.rs` keeps `ps_receipts` in a `BTreeMap` keyed by
private state identifier ("Go map iteration order is random, ours is sorted by PSI"). Snapshot
journal: see the conflict below. The README lists the difference ("Receipts of multiple private
states and the snapshot journal are written in sorted order").

**How it was verified, and what remains open.** Go loads the Rust journal without regenerating it
(`Loaded snapshot journal`), `snapshot verify-state` passes on every Rust-written database that has
snapshots on, and Go decodes the Rust receipts (AUDIT-2 R-2). Byte comparison is impossible, so
the audit compared the decoded content with every list sorted: 129 diff layers, the same roots and
the same account and storage sets.

**Open and conflicting.** `crates/snapshot/src/journal.rs` (the `journal` function) iterates
`destruct_set`, `account_data` and `storage_data`, which are `std` `HashSet` and `HashMap` values
(`crates/snapshot/src/difflayer.rs`). Rust randomises the order of those. We therefore could not
confirm from the code that the journal is written sorted, which AUDIT-2, the README and sections
5.1 and 8 of this report say. The safety argument above does not depend on the order, because Go's
loader builds maps, but the statement "written sorted" should be re-checked for the journal. The
database batch ordering in `e1a7fda` (batches of 32 or more records are written in key order) is a
different thing: the records of a batch are atomic, so the result is the same, and the change only
speeds up the write.

**Lead's reasoning (added 2026-12-04).** Checked on 2026-12-04: the journal writer does iterate `HashSet`/`HashMap` values and does not
sort, so the snapshot journal is written in an arbitrary order that changes from run to run,
exactly as in Go. Only the receipts of multiple private states are sorted. The earlier statement
"the snapshot journal is written sorted" (AUDIT-2 N-1, the README, sections 5.1 and 8) was wrong
in wording, not in effect: Go's loader does not depend on the order, and the audit's content
comparison stands. The README and sections 5.1 and 8 have been corrected.

### 12.5 The LevelDB lock on SMB (Azure Files type) mounts

**Symptom / question.** On a CIFS mount without the `nobrl` option, the node could not open its
database: `geth init` failed with `IO error: lock .../chaindata/LOCK: Permission denied`, while Go
24.4 started on the same mount (AUDIT-5 §D, image of `25bea79`). The production mounts have
`file_mode=0777 dir_mode=0777 actimeo=30 mfsymlinks nosharesock` and no `nobrl` (cifs README). The
fault was found on a Samba stand-in by the EVM agent (README, `node`, `cmd/geth` row).

**Analysis.** The commit message of `ae9fc0a` gives the cause: on Linux the node took an `flock`
on `<db>/LOCK`, and the vendored LevelDB then took `fcntl(F_SETLK)` on the same file. On CIFS
without `nobrl` both become server-side byte-range locks, and the whole-file `fcntl` lock
conflicts with the `flock` held on another descriptor (`EACCES`). Go takes only the `flock`
(goleveldb, `leveldb/storage/file_storage_unix.go`, which calls `syscall.Flock`; the version is
pinned in Go's `go.mod`).

Why Rust had both locks is in `crates/ethdb/src/leveldb/mod.rs`: on Linux `flock` and `fcntl` do
not exclude each other, so a Go node and a Rust node could have opened the same `chaindata` at the
same time. The port therefore added Go's lock on top of LevelDB's own. On macOS and BSD both kinds
of lock conflict, so LevelDB's own lock was enough there; the function that takes the `flock` is
compiled only for Linux, so the double lock existed only on Linux.

What was ruled out (AUDIT-5 §D): that the test mount was not really production-like (the mount
table inside the container lists the production options and no `nobrl`); that the two contenders
shared a mount (two volumes on the same share showed different superblocks and two SMB sessions);
and that the rig's mutant failed for another reason (it fails with the LevelDB lock error, the
freezer is unaffected, and the same binary opens with `nobrl`).

**Options considered.**

- Keep both locks and ask for `nobrl` on the mounts. The control shows it would work, but whether
  this was considered as a way out: reasoning not recorded.
- Use LevelDB's own `fcntl` lock only. It does not exclude goleveldb on Linux (module comment), so
  a Go node and a Rust node could share a directory.
- Use `flock` only, as Go does. Chosen.

**Lead's reasoning (added 2026-12-04).** Asking for `nobrl` was rejected. The mount options belong to volumes that already exist in
production and are shared with the Go node during a swap and a rollback; the first deployment
test changes one field, the image. A node that needs a storage change before it can start is not
a drop-in replacement, and Go starts on those mounts as they are, so the port has to as well.
(`nobrl` would also turn off the server-side lock that keeps two pods from opening one share.)

**Decision.** `ae9fc0a`. `qldb_open` takes an `external_lock` flag. When the caller holds the
`flock`, the shim gives LevelDB an environment whose `LockFile` and `UnlockFile` only keep a
process-wide table of locked names, so a second open of one directory in the same process is still
refused. Platforms without the `flock` keep LevelDB's own lock. Files: `crates/ethdb/leveldb/shim/shim.cc`,
`crates/ethdb/src/leveldb/mod.rs`, `crates/ethdb/src/leveldb/ffi.rs`. A side effect recorded in
`mod.rs`: the lock is always exclusive, also for read-only opens, which goleveldb takes shared,
because this LevelDB recovers the database on open and so writes the directory.

**How it was verified, and what remains open.** Tests: `crates/ethdb/tests/lock_dir.rs` (point
`QUORUM_LOCK_TEST_DIR` at a CIFS directory to run it there; it fails with the old double lock) and
the probe `crates/ethdb/examples/lockprobe.rs`. AUDIT-5 §D, with release images: the image of
`25bea79` cannot run `geth init` on the mount; the image of `c2d8513` (contains `ae9fc0a`) inits
and starts. In 8 cases (Go and Rust holder and contender, same mount and a second mount) the
second node was refused while the first ran and started at once (0.3 s) after the first was killed.
The full swap on the CIFS stand-in passed on the final image (section 1, run by a worker agent and
spot-checked by the lead; not re-run by the auditor).

Open:

- Only a Samba stand-in was used. It cannot show Azure's lock timeout for a vanished client, its
  directory `fsync` and rename error codes, or its latency (cifs README). With a vanished client,
  Samba refused the second mount for about 200 s (Go 201 s, Rust 205 s); what Azure Files does is
  not known.
- With real binaries the refusal comes from the node's data-directory lock, so the LevelDB and
  freezer locks rest on the EVM agent's probe matrix (12 + 24 cases) and the mutant (AUDIT-5 §D).
- Conflicting record: the README line "the Go/Rust lock exclusion is proven on macOS only; the
  Linux path is written but has never been compiled or run" is older than AUDIT-5 §D and the Linux
  images, which did run it. The README line should be updated.

### 12.6 Validator set order: byte order since genesis, checksummed-string order after a restart

**Symptom / question.** In a Go QBFT network the proposer of each block follows the order of the
validator set. Go sorts that set in two different ways, depending on how the set came to exist.
What does that mean for proposer rotation, for a Rust node, and for how a rehearsal must be built?

**Analysis.** The two call sites in Go:

- `consensus/istanbul/backend/backend.go`, `startQBFT` (lines 397-400) sets the proposer policy to
  `ValidatorSortByByte()`; `startIBFT` (lines 381-385) sets `ValidatorSortByString()`.
  `ProposerPolicy.Use` (`consensus/istanbul/config.go:97-103`) stores the sort function and
  re-sorts every validator set registered with the policy.
- `consensus/istanbul/backend/snapshot.go`, `UnmarshalJSON`: a snapshot read from the database
  builds its set with a new policy that sorts by string. The Go comment says this "should be fine,
  as the validator do not change only the order changes".

The string order compares the EIP-55 checksummed text, where upper-case letters sort before
lower-case ones (docstring of `acceptance/profile/addrorder.py`), so for some address sets the two
orders differ. The condition, as the lead read it from the Go source (AUDIT-5 §E): a network that
has never restarted rotates in byte order; once every node has restarted it rotates in string
order; the live production rotation is the string order. We read the two call sites above; which
objects Go rebuilds from storage after a restart and which it reuses is taken from AUDIT-5 §E and
its observations, not traced by us.

What happens when the two meet: in the stage-1 control, after a Go to Go restart of one validator in
a never-restarted network, that validator lost all 4 of its turns, each one round-changed, with
"invalid PREPARE message digest" on three nodes and no wedge. AUDIT-5 §E calls this "Go's own
defect and the baseline"; the cifs README says the same ("one restarted validator among
never-restarted ones never gets its turn whichever binary it runs").

**Options considered.** To normalise the order in Rust was not done: Rust follows both Go paths
(`crates/istanbul/src/istanbul_backend.rs` lines 246 and 260; `crates/istanbul/src/backend_snapshot.rs`
line 238). A specific discussion of this choice: reasoning not recorded. The general rule is that
consensus behaviour is strict, Go is the specification (`PORTING.md`, Scope). For the rehearsal,
a fresh network proves nothing about production after restarts, and a network with addresses that
sort the same under both orders proves nothing at all (docstring of `addrorder.py`).

**Lead's reasoning (added 2026-12-04).** "Fixing" the order in Rust was never an option. The proposer of a block is derived from this
order, so a Rust node that always sorted one way would disagree with Go nodes in the other state
about whose turn it is, and would lose its turns or reject theirs. The production network is in
the string-order state, so the node that replaces a Go validator must come up in that state from
the stored snapshot, exactly as a restarted Go node does. Copying both paths is the only choice
that is right in both states.

**Decision.** `c594a4e`: the rehearsal refuses keys whose two orders agree; it runs the control
state first (fresh, never restarted, byte order; validator 1 Go to Go and Go to Rust, each in its
own network) and then the production state (all nodes restarted once, rotation checked to be the
string order). Rust must rotate in string order, with a rate of blocks after a round change that is
no higher than the Go to Go control. `d92d3c9` added the order probe (`order.py`, `valorder.py`
under `crates/istanbul/tests/empty_block/`).

**How it was verified, and what remains open.** The storage agent's order differential
(`crates/istanbul/tests/empty_block/order.py`): the Rust restarter equals the Go restarter on every
field in 22 of 22 (writer, height) pairs, at heights 0, 5, 400, 1023, 1024, 1025, 1500, 2047, 2048,
2049 and 2100; at height 0 both start in byte order and restart in string order, from height 5 both
start in string order. A mutant that restarts in byte order at height 5 is detected (AUDIT-5 §E).
On the CIFS stand-in, in the production order state, Go to Rust shows strict string rotation over
108 blocks with 22 own blocks of the swapped validator. In stage 1 the Rust run and the Go to Go
control have identical rotation over 26 blocks (string order 20, both orders 6) (AUDIT-5 §G).

Open: the differential starts nodes on imported data, which is not a live network; the CIFS phases
were one run each, with 5 validators and 1 s periods; the production-shaped run did not go past the
first 1024-block checkpoint (AUDIT-5, last paragraph), although the CIFS phases ran around blocks
2950 to 3360.

### 12.7 Finding W-4: the first proposal sent before any peer is connected

**Symptom / question.** The test "2 Go + 2 Rust validators, validator contract, Rust node as first
proposer" stalled for 9 to 10 minutes at block 1 in 2 of 2 runs at `1de35da` (AUDIT-4 W-4). With Go
as the first proposer the same row passed.

**Analysis (AUDIT-4 W-4).** The Rust round-0 proposer broadcast its PRE-PREPARE before any peer was
connected (PRE-PREPARE at 06.915, first peer at 06.925), so the message reached nobody. After 10 s
only the proposer timed out, and its single ROUND-CHANGE is below the F+1 needed. Go in the same
position also loses round 0 in the Go-only control, but differently: it sends its first PRE-PREPARE
in the same millisecond as its first peer connection and reaches one peer, so two validators time
out together and round 1 starts. The other validators stay in the accept-request state, and each
new proposal request (about every 3 s under load) restarts their round-change timer: Go
`consensus/istanbul/qbft/core/request.go`, `handleRequest`. Round 0 therefore never expires until
the transaction stream pauses.

Ruled out: a block-validity difference (AUDIT-4: "a start-up ordering difference, not a
block-validity difference"); a new defect at `1de35da` (the same order is seen at `70119e5`). Why
the swapped I-IBFT and I-QBFT rows passed: both start in IBFT, whose request handler does not
restart the timer (`newRoundChangeTimer` is called only from `consensus/istanbul/ibft/core/core.go`),
so a lost first PRE-PREPARE costs 10 s there.

**Options considered.** AUDIT-4 names the target: "Go's start order, or at least one connected
peer before the first proposal". The code comment in `bin/geth/src/cmds.rs` adds why not to touch
the timer rule: it is Go's consensus behaviour, and the comment states that only the moment the
validator starts sealing changes, every message is one a Go node could send. Whether copying Go's
start order exactly was tried: reasoning not recorded.

**Decision.** `469b510`, `wait_for_first_consensus_peer` in `bin/geth/src/cmds.rs`: before the
miner starts, an IBFT/QBFT validator whose static-nodes list has at least one other node polls
every 1 ms until its eth handler has a registered peer, for at most 1 s. A lone validator, clique,
raft and non-mining nodes are unaffected. It is a deliberate, owner-accepted difference (commit
message, README "Known differences").

**How it was verified, and what remains open.** `bin/geth/tests/w4_start_race.py`, debug builds on a
loaded machine (load 12 to 87, recorded per run), old and new binaries interleaved. With Rust,
Rust, Go, Go validators: 9 of 10 reached block 3 before the fix (7 of them at 28 to 30 s) and 10
of 10 after (8 at 10 to 11 s). Go, Rust, Rust, Go: 7 of 8 before, 8 of 8 after. Go, Go, Rust, Rust:
8 of 8 both. The Go-only control reached 6 of 8. The script's header says the stalls that remain
are Go's own, at Go's rate, and must not be "fixed". AUDIT-5 §A reads the code and finds no
difference visible to Go peers other than timing (and `eth_mining` reads false during the wait, as
it does for Go before its miner starts); that is code reading only. The README says the auditor's
confirmation is pending.

Open:

- Slow meshing of an all-Rust cold start. `STATUS` records that `469b510` does not close this case:
  on build `4f58a30`, 2 of 5 cold starts of an all-Rust 5-node network lost the first proposal,
  the static peers meshed only after a 30 s redial, and block 1 came after a round change at 95 s;
  0 of 4 Go-only and 0 of 9 mixed starts did. The README says the static peers connect "only after up to
  about 40 s", and section 8 of this report says up to about 40 s against about 5 s for Go. The
  measurement file for those two figures is not in the repository,
  and `coldstart.py` by default samples every node's peers at 5, 40 and 80 s after the start, so
  we cannot tell from the repository whether 40 s and 5 s are measured values or sample instants.
- The cause of the slow meshing beyond the two fixed problems in 12.8: reasoning not recorded.

**Update, 2026-12-04 (AUDIT-5 §H).** The cold start was measured again on image `0373415` in the
production-shaped network, three repetitions each on a quiet machine. Rust: 36.5, 37.4, 37.6 s to a
full static mesh and 54.4, 55.9, 56.6 s to the first block, no block above round 0. Go: 36.4, 36.7,
36.3 s and 55.4, 56.7, 55.5 s, one block at round 1. So in this topology both implementations mesh
only after the 35 s redial of 12.8, and the "about 5 s for Go" in earlier texts was not a
measurement. Under heavy machine load both got worse (Go needed rounds 3 and 4, Rust round 1);
those runs are kept only as a confounded record. Nothing remains that is specific to Rust, so no
fix was made.

### 12.8 Two nodes dialling each other at the same instant

**Symptom / question.** Static peers that are started together sometimes do not connect for a
long time. In a gated test, 2 of 300 Go pairs never connected within 130 s (`README.md`). Is the
Rust node worse, and can it be better without changing the wire?

**Analysis (commit message of `fb811ef`).** When two static peers dial each other in the same
instant, each adds its own outbound connection first and refuses the other's as already connected;
both then drop. The dial history entry expires after `dialHistoryExpiration`, and the exact same
timers fire in the same instant again. In Go this is `p2p/dial.go:40`
(`inboundThrottleTime + 5*time.Second`, with `inboundThrottleTime` 30 s at `p2p/server.go:58`, so
35 s) and the entry is added at `p2p/dial.go:455`. Measured with a per-pair dial gate on both
implementations, 300 pairs, 35 s cycles, 130 s (number of pairs connected at each step):

| Implementation | First attempt | After 1 cycle | After 2 cycles | After 3 cycles | Never |
|---|---:|---:|---:|---:|---:|
| Go | 236 | 38 | 18 | 6 | 2 |
| Rust without jitter | 192 | 72 | 26 | 8 | 2 |
| Rust with jitter | 226 | 74 | 0 | 0 | 0 |

Ruled out: that Rust crosses more often than Go on the first dial ("Rust crosses no more often
than Go"). A separate fault was found by the mesh test with a delay sweep: a static dial that
connected while `Server::start` was still wiring up was dropped (`setup_conn` failed with
`ServerStopped`), and the pair stayed apart for the 35 s history (`df1b8bc`).

**Options considered.** The commit message does not list alternatives (for example a tie-break
rule). Reasoning not recorded for why a random delay was preferred.

**Lead's reasoning (added 2026-12-04).** A tie-break rule (for example "the node with the lower ID keeps its outbound connection") works
only if both ends apply it, and one end may be a Go node that will not. A delay on our own redial
timer needs no cooperation, changes nothing a peer can observe except the moment of a dial, and
breaks the symmetry also when the other end is Go.

**Decision.** `fb811ef`: a random delay of 0 to 1 s is added to the expiry of each dial history
entry (`crates/p2p/src/dial.rs`, `DIAL_HISTORY_JITTER`; `DialConfig` and `server::Config` get
`history_expiration` and `history_jitter`, where `None` means Go's values and the default is 1 s
for a server, 0 in the dial scheduler tests). Nothing on the wire changes. For the start-up fault,
`df1b8bc` adds static nodes after the started state is published (`crates/p2p/src/server.rs`). The
README lists the redial jitter as a deliberate node-level difference.

**How it was verified, and what remains open.** The table above: with the jitter all 300 pairs
connected within one cycle after the first. Five `geth` processes started together, 20 starts, 80
s: with Rust one pair healed at 35.6 s and none stayed apart; with Go none stayed apart. Tests:
`crates/p2p/tests/static_mesh_redial.rs` with the Go program `crates/p2p/tests/oracle/meshgate/main.go`.
Open: the Go side of a pair still retries at exactly 35 s; the record shows no separate
measurement of mixed Go and Rust pairs; section 12.7 lists what remains slow in a cold start.

### 12.9 PID 1, the shell and SIGTERM in the container image

**Symptom / question.** Did the node stop cleanly when Kubernetes stops the pod, so that state is
written and the next start finds its head? (AUDIT-5 F-4, found 2026-12-03; the harness records each stop
since `1a7cbce`.)

**Analysis (AUDIT-5 F-4).** The chart starts the container with `/bin/sh -c "...; geth ..."`. In
the Rust image on `debian:bookworm-slim`, `/bin/sh` is dash, which does not `exec` the last
command, so PID 1 was `sh`, which ignores SIGTERM. Every stop became a SIGKILL at the end of the
grace period. In the Go image, busybox ash executes the last command, so PID 1 is `geth`. The probe
(init, then `geth`, as two commands): Rust image with dash, pid1=`sh`, `docker stop -t 20` took 20
s, exit 137, no "Got interrupt" and no "Blockchain stopped"; Go 24.4, pid1=`geth`, 1 s, exit 0, both
lines present; the Rust `geth` run with `exec`, 1 s, exit 0, both lines present. So the binary
handles SIGTERM; only the image's shell was wrong. Not affected: the CIFS rig (`node.sh` runs
`exec geth`) and the chain agent's own driver.

Effect on earlier results: every Rust stop in every `acceptance/profile/rehearse.py` run before the
fix was a SIGKILL after 60 s. So those swap-out times and rollback rows describe a kill. In run
`prof-s1` none of the 7 Rust starts logged "Got interrupt" while all 8 Go starts did, and both Go
starts on a Rust-stopped datadir logged "Head state missing, repairing" (AUDIT-5 F-4).

**Options considered.** Making the start script `exec`, or changing the shell in the image. The
record shows the image was changed. Why not the script: reasoning not recorded; the runbook
(`acceptance/k8s/RUNBOOK-rolling-replacement.md`) starts from the premise that the change is one
field of the live StatefulSet, the image.

**Lead's reasoning (added 2026-12-04).** The start line is part of the live objects and is also the line the Go image must run again on a
rollback. Keeping it untouched means a swap and a rollback differ in exactly one field. The Go
image already gets the right behaviour from busybox, so giving the Rust image the same shell makes
the same line behave the same, and the pipeline can test it before any pod is touched.

**Decision.** `1a7cbce` made busybox ash `/bin/sh` in the image used by the harness
(`acceptance/k8s/Dockerfile.rust`) and made the harness record each stop (exit code, "Got
interrupt", "Blockchain stopped") and each start's loaded block; `5666f75` added the root
`Dockerfile` with the same shell (`ln -sf /bin/busybox /bin/sh`), the README build command and the
PID-1 probe. (AUDIT-5 names `1a7cbce` for the fix; the report's section 7 names `5666f75`, which is
the commit that put it in the root `Dockerfile`.)

**How it was verified, and what remains open.** The pipeline probe prints 1 (dash prints another
number, 8 in the audit), the stop probe gives pid1=`geth`, exit 0 and both log lines. In stage 1 on
`0373415` all 7 swaps logged a clean stop and start; each Rust stop exited 0 in 0.3 to 0.6 s, and
the next start loaded exactly the block it stopped at (AUDIT-5 §G). Open: all of this was observed
in local containers; how the real pods stop has not been observed, because the cluster was not
touched.

### 12.10 Go behaviours that look like bugs and were kept identical on purpose

**Symptom / question.** Four behaviours of the Go QBFT node look like defects: the first empty
block after a validator rejoins comes about 62 s after its parent; a round timeout can move on by
two rounds; the chain stalls in round 0 while the proposer is down and transactions keep arriving;
after a kill both Go and Rust rewind to the last clean stop. Should the port copy them or improve
on them? Section 7 item 7 says they are kept, and that the evidence is in `STATUS` and `AUDIT-5`.

**Analysis.** One behaviour at a time.

*(a) About 62 s for the first empty block after a rejoin.* AUDIT-5 §G, check
`timestamps-rust-proposed-like-go`, follows block 125 of the stage-1 run. Its parent had been
proposed empty at 19:36:57. The Rust node started at 19:36:59, imported blocks 121 to 124 as one
segment at 19:37:09 (after the 10 s synchronisation tick) and built block 125 immediately after.
Because the parent arrived 12 s after its own timestamp, the header time was set to the build time:
Go `consensus/istanbul/qbft/engine/engine.go:331-336` sets the time to parent plus block period and
raises it to the current time if that is in the past. Then the empty-block delay adds the rest:
`consensus/istanbul/qbft/core/request.go:70-77` delays an empty proposal by the empty-block period
minus the block period (50 s) and adds the same amount to the header time. The pre-prepare went out
at 19:37:59 and the block timestamp is 19:37:59: 62 s after the parent. Go does the same: the
like-for-like Go samples (`lx-late` runs, checked by the auditor) show 62 s and 62 s for a returning
Go node and 62 s and 63 s for a returning Rust node, and 60 s for the next empty block in all four
runs. The Go to Go control of that run did not exercise the case, because its first own block
after the rejoin had transactions.

*(b) A round timeout that jumps two rounds.* Reasoning not recorded. The statement is in section 7
item 7, but we found no audit entry, `STATUS` row, commit message or code comment that describes an
observed case or analyses it (we searched the commit history for "two rounds"). For reference only,
Go's timer path adds exactly one round (`consensus/istanbul/qbft/core/handler.go`,
`handleTimeoutMsg`, lines 225-237). What produced two rounds in the case that was seen is not
established by anything we read.

*(c) A stall in round 0 while the proposer is down and transactions keep arriving.* AUDIT-4 W-4
gives the mechanism: each proposal request restarts the round-change timer of a validator that is in
the accept-request state (Go `consensus/istanbul/qbft/core/request.go`, `handleRequest`, which
calls `newRoundChangeTimer` for each request: at once in the plain branch, and from the timer
callback after the delay for an empty block). If requests
arrive more often than the timeout, nobody round-changes until the stream pauses. The harness
`crates/istanbul/tests/empty_block/batch_stall.sh` builds exactly this: the proposer's validator is
down, one transaction every 3 s (below the 4 s timeout) for 40 s, then silence. Nobody may enter
round 1 during the stream, and all must do so about one timeout after it stops
(`stall_report.py`). A mutant of the Rust node that does not restart the timer on a repeated request
(`QUORUM_MUTANT=E`) is run through the same batch as a negative control. The result files of these
batches are not in the repository.

*(d) Both nodes rewind to the last clean stop after a kill.* In Go (`core/blockchain.go`), a
non-archive node keeps the state of recent blocks in memory and flushes it only on size or time
limits (`writeBlockWithState`, lines 1665-1714). `Stop` (lines 1150-1185) writes the states of
HEAD, HEAD-1 and HEAD-127 to disk. On start, `NewBlockChain` (lines 305-335, right after
`loadLastState`) finds that the head state is missing, logs "Head state missing, repairing" and
rewinds with `SetHeadBeyondRoot` to the snapshot's disk layer. After a SIGKILL the head state was never written,
so the rewind is the expected result in Go. The Rust counterpart is in
`crates/core/src/blockchain.rs` (the trie flush, the three states written on stop, and the repair
on start). The parity run `prof-sk` on `744b1e6` shows the rule is the same: after the first kill,
the datadirs killed under Go and under Rust, started by either implementation, all reloaded block
63, the last graceful stop (AUDIT-5 §G, last paragraph).

**Options considered.** To improve on Go (for example to write state more often, or to start the
timer differently) would change consensus timing or the data layout, which the scope (`PORTING.md`)
keeps identical to Go. A specific decision to leave these four unchanged is recorded only for (c),
in the header of `bin/geth/tests/w4_start_race.py`: the remaining stalls "are Go's own ... NOT a
defect to fix here". For (a), (b) and (d) the reasoning for not changing them: reasoning not recorded beyond the scope rule.

**Decision.** Keep all four as Go has them. For (a), the rehearsal now puts a proposer's first own
block after its catch-up import in its own timing kind for both implementations, and a Rust kind
with no Go sample fails as unjudged (`0d2caa4`; reporting per implementation in `f613650`).

**How it was verified, and what remains open.** (a): the final stage-1 run reports 61 s for both
implementations (Rust at block 182, Go control at block 155, both empty), while the earlier runs
above report 62. AUDIT-5 gives the rule (header time is the later of parent plus period and the
build time), so the figure depends on how late the parent reaches the node; we found no statement
that reconciles the 61 and the 62 samples. (b): nothing to verify, see above. (c): the harness and
mutant exist; the analysis is in AUDIT-4, not in `STATUS` or `AUDIT-5` as section 7 says, and the
batch results are not in the repository. (d): the parity run above; in stage 1 the first kill sent
Rust back to genesis and it synced after 184 s, as Go's first kill did (162 s, after which Go
failed fast sync for about 28 minutes); kills 2 to 4 went back to block 171 and rejoined in about
11.5 s (AUDIT-5 §G).

### 12.11 Command-line grammar and password prompts

**Symptom / question.** Command-line wording is node level, not a pass criterion. But the
production pods start with a script that runs `geth init` and then `geth` with 31 flags, one of the
pods (node 2) runs `geth removedb --datadir ...` first, and the audit found that the Rust binary
read some of these lines differently (AUDIT-5 F-3, F-5).

**Analysis.** F-3: `geth removedb --datadir /d` printed `error: unexpected argument '--datadir'
found` and exited 1, where Go opens the database and asks before deleting; the same for `init`,
`dumpconfig`, `export` and `account list`. The form `geth --datadir X <command>` worked. On the
live node-2 line with stdin closed both implementations exit 1 and delete nothing, but for different
reasons (Go reads EOF at its prompt, Rust fails to parse), so the first stage-1 `removedb` check
passed for the wrong reason. F-5(a): `geth account new --datadir /d` with stdin closed and no
`--password` exited 0 and wrote a key encrypted with an empty password, where Go exits 1 with
`Fatal: Failed to read password: EOF` and writes nothing.

The Go side: every command action is wrapped in `utils.MigrateFlags`
(`cmd/utils/flags.go:2662`), which copies flags set after the command into the global flag set,
and the parsing rules are urfave/cli v1.20 `Command.Run`; the passphrase prompts are
`cmd/utils/prompt.go`. The module comment of `bin/geth/src/cli_parse.rs` lists the resulting
rules: flags a command declares are accepted after it and win over the same flag before it; an
undeclared flag after the command is "flag provided but not defined" with exit 1; positional
arguments in front of the first flag are moved behind the flags; a flag given twice takes the last
value.

**Options considered.** `clap`, the command-line crate used, rejects a flag after a sub-command
that is not declared there and rejects a repeated flag (AUDIT-5 F-1). The record shows the choice
made, a layer on top of `clap` that reproduces Go's grammar (section 5.4), and gives one reason:
"the production start line depends on them" (section 7 item 8). Whether leaving the grammar to
`clap` and changing the start script was weighed: reasoning not recorded.

**Lead's reasoning (added 2026-12-04).** It was weighed and rejected for the same reason as in 12.9: the start lines exist in the live
objects (and one of them, node 2's `removedb` line, uses the flag-after-command form), and a
rollback runs the same line with the Go binary. Command-line wording is flexible in the owner's
scope, but whether a production start line parses is not wording; a node that exits at its own
start line is not a replacement. The password prompts were included because F-5(a) was a safety
difference (a key written with an empty password), not a cosmetic one.

**Decision.** `3aedf42` adds `bin/geth/src/cli_parse.rs` with a per-command table of the flags each
command declares. `6cacc24` routes every command that reads a passphrase through
`bin/geth/src/prompt.rs`, following `cmd/utils/prompt.go` (the "Unsupported terminal" line once, EOF
is an error, confirmation prompts, the password-file split as Go's `strings.Split`), and adds the
commands `account update` and `wallet import`.

**How it was verified, and what remains open.** `bin/geth/tests/cli_matrix.py` compares the grammar
with the Go binary command by command: 115 cases in `3aedf42`, 128 of 128 in `6cacc24`.
`bin/geth/tests/prompt_matrix.py` runs 59 cases (stdin closed, empty line, one line, two lines,
CRLF, password files, `account update`, `wallet import`, `--unlock` variants, 6 on a pty) and
compares exit code, stdout, stderr and the key files left on disk: 59 of 59 equal. The auditor
chose 34 further cases (`acceptance/profile/f3audit.sh`) and judged them by what is on disk
afterwards: all grammar cases equal; the failures were F-5(a), F-5(b) (12.15) and the number of
LevelDB files after `export` (25 against 39, same size of output), a storage-layout difference
and not a grammar one. On node 2's line with `y` answers both remove the same files (12 down to 2).
Open (module comment of `cli_parse.rs`): the message for a flag value that does not parse, the
usage text after "Incorrect Usage" (one line here, Go prints the flag list), `--help` of a command,
and the commands and flags the port refuses as not supported.

### 12.12 The bloom index and `eth_getLogs`

**Symptom / question.** On a 2,000,000-block chain, `eth_getLogs` over the whole range took about 25
s in Rust. With Go's index it takes about 1 s (section 7 item 9). A second finding came from the
same rig: a Go node whose data directory has no index for a 2,000,000-block chain builds it at
start (1.2 to 1.5 GB of anonymous memory, about 2.5 minutes), while Rust at build `9e3e9f4` did not
build it at all (peak 55 MiB on the same data) (cifs README).

**Analysis.** Go's `eth/filters/filter.go` (`Logs`) sends the sections that the index covers
through the bloom-bits matcher and scans the rest by header. The index is created by
`core.NewBloomIndexer` (`eth/backend.go:191`), started at `:280` and closed first on stop (`:842`).
Rust at `9e3e9f4` had neither the matcher in the filter nor the indexer, so every query was a
header scan: 25 s per whole-range query, 123 s for the widest query in the rig's battery
(`acceptance/cifs/results-2026-12-03/getlogs-X-rust-noindex-13k.txt`, measured on build
`80959f3`). So Rust did not read the index bits that Go had written, and a Rust node never built
them.

**Options considered.** To leave it: results were already equal to Go's, only slower. The record
does not say why the index was ported instead (reasoning not recorded); the commit message gives
the numbers.

**Lead's reasoning (added 2026-12-04).** Two reasons. First, 25 s (and up to 123 s) per query is long enough for client timeouts, so
applications that read events could see the swapped node as broken although its answers are
correct. Second, rollback: a Rust node that does not maintain the index leaves a gap that Go fills
at its next start, and Go's catch-up on this chain size took 1.2 to 1.5 GB of memory, a large part of
a pod's memory limit. A node that makes its own rollback risky breaks the data requirement in spirit.

**Decision.** `6e77d93`: the range filter uses the matcher below the stored section count, with a
new `start_bloom_indexer` and `ChainBackend::with_bloom_indexer` (`crates/core/src/bloom_indexer.rs`,
`crates/ethapi/src/filters.rs`, `crates/ethapi/src/chain_backend.rs`). It was not wired into the node
in that commit. `0373415` starts it with the node and closes it first on stop
(`bin/geth/src/ethereum.rs`); `import` and `export` do not start it, as in Go (`utils.MakeChain`).

**How it was verified, and what remains open.** Query time on the 2,000,000-block chain: 0.4 to 1.5
s with the index against 25 s without (cifs README; commit message of `6e77d93`: 25 s to 0.4 s).
`acceptance/profile/bloomaudit.py` on an 8,800-block chain with two sections and a tail: the Rust
index is byte-identical to Go's (4,099 keys and values), and `eth_getLogs` gives 15 of 15 identical
answers for Go on the Go directory, Rust on the Rust directory and Rust on the Go-indexed directory
(`d2591fc`). A dry run on the build without the wiring (`744b1e6`, run in `5c1739b`) found no Rust
index, so the check is not vacuous. A catch-up interrupted by SIGKILL can be continued by the
other implementation, and a reorg across sections gives identical data directories (cifs README).
Catching up the 494 sections of an unindexed 2,000,000-block chain: Rust 112 s and 538 MiB of
anonymous memory, Go 214 s and 1,362 MiB; sealing is not blocked. Tests: `crates/core/src/bloom_indexer_tests.rs`,
`crates/ethapi/tests/filters_bloombits.rs`, `bin/geth/tests/bloom_node.rs`.

Open: the timings were taken one container at a time on a shared host (host load 40 to 65, Docker
VM load 1.6 to 2.7); a long `eth_getLogs` scan is not cancelled when the client disconnects
(section 8).

### 12.13 Data compatibility in both directions: freezer, snapshot, unclean shutdown, raft, private state

**Symptom / question.** Rust must open each kind of data that Go writes, and Go must open what Rust
writes. Which parts were wrong at first, and how was each found?

**Analysis.** By kind of data:

- *Freezer (ancient store).* D1, a clique chain of 100,150 blocks with 10,122 frozen blocks, reads
  identically in Go and Rust (AUDIT-1 P-1). Rust re-executed all 100,150 blocks into a fresh
  database with a freezer, all 800,607 canonical lines equal Go's re-import, and Go reads the Rust
  freezer identically (AUDIT-2 R-1). Rust had moved 6,171 more blocks to the freezer than Go when
  both stopped; the audit explains it as a timing difference, since Go's freezer runs on a timer.
  The audit did not compare freezer files byte for byte, while the README `ethdb` row says
  "freezer (byte-identical)" from the porting agent's own tests; we did not reconcile the two.
- *Snapshot.* AUDIT-1 M-1 found the snapshot tree not wired into the state database (hook
  comments in place of code), so a Rust node would not have maintained Go's snapshot keys and a
  rollback to Go would have found a stale snapshot; fixed in `c64ebf0` (12.18). The journal's byte
  order is 12.4. A checkpoint snapshot written by Rust at block 4096 is byte-identical to Go's
  (cifs README). A SIGKILL with the snapshot root missing made Rust stay down until the snapshot
  was regenerated (20 to 40 s on a 100,000-block clique data directory, hours on a large state)
  where Go is up in 2 s; `0da3b10` regenerates it in the background, as Go does.
- *Unclean shutdown.* D9 and D9b are Go data directories written by a killed node. A test that read
  their head state without first rewinding failed on both; AUDIT-1 V-3 explains that after an
  unclean shutdown the head state is not on disk and Go rewinds on start (`core/blockchain.go:317-319`),
  so this was a test-design limit and not a Rust defect. Separately, `8c6f176` found by regression
  tests against Go that a directory Rust closed or crashed with unflushed logs lost batches when
  Go reopened it (12.1). Kill parity is in 12.10 (d).
- *Raft.* Order of events, from the commit history and the audits: the etcd WAL and snapshot
  formats were ported byte-identical against a Go oracle (`ed53cba`) and the handler restarted
  from the Go-written D4 in both directions (`15fea18`), but the node was not wired. At `bc30e6f`
  `--raft` was accepted and ignored, the node accepted 304 transactions into its journal and never
  minted (AUDIT-3 H-2). `cbea168` made the node refuse to start for raft, which is why D4 was
  "refused at start" at `c9ce3cd` (AUDIT-5 A). `ae75a39` registered the raft service. The auditor
  then ran the candidate of `ff2a4ac` (that commit itself only changes the README): D4 passes
  every phase on macOS and the mixed Go/Rust raft rows pass in both arrangements. An earlier failure
  of the auditor's raft row was traced to machine load (about 200) with a 7.9 s fsync stall and to
  behaviours of the Go node itself (a learner kept out by Go's 35 s dial history, a Go-internal
  `parent diff layer is stale` panic, a Go lock hang in `NodeInfo`) (`README.md`).
- *Private state and multiple private states.* D5 (14 roots: 13 private plus the public head) and D6 (21 per-state roots)
  dump identically in Go and Rust (AUDIT-1 P-2), every block re-executes to the same private roots,
  receipts and trie nodes (AUDIT-2 R-1, R-6), and the stored per-state receipts differ only in list
  order (12.4). The privacy-marker hook is 12.17.

**Options considered.** For the freezer, the snapshot and the raft formats the record shows no
alternatives to porting the Go format as it is; this is the owner's requirement (rule 10).

**Decision.** The fixes named above, in `crates/ethdb`, `crates/state`, `crates/snapshot`,
`crates/raft` and `bin/geth/src/ethereum.rs`.

**How it was verified, and what remains open.** All 11 Go data directories pass the five-phase
compat check (Rust opens and answers like Go, adds blocks, restarts, Go opens what Rust wrote): 10 at
`70119e5` and raft at `ff2a4ac` (AUDIT-4 A.1, AUDIT-5 A); in Linux containers the auditor re-ran D1, D5
and D6 at `f6a92aa`. Open:

- `STATUS` still has D4 and I-RAFT as "no" in its lower tables, which are older than the raft rows
  in the deploy-readiness table; the Linux and mixed-network raft rows are pending.
- The rate of hangs of Go raft members, Go-only against mixed, was still pending (12.19).
- Further raft work was paused by the owner (README).
- `mpsdbupgrade` was not checked (`STATUS`).

### 12.14 Measurement discipline

**Symptom / question.** How were results kept from being wrong because of machine load, a vacuous
check, or the wrong denominator? And why is the footprint at rest about equal to Go's while under
load it is near half?

**Analysis and rules in the record.**

- *Load.* In the last audit round the shared Mac ran at a 1-minute load of 80 to 200 on 12 cores.
  From then on rows ran one at a time, each result records the load at start and end, and a timing
  failure is re-run alone with its Go to Go control before any verdict (AUDIT-5, header). Examples:
  the Rust-first QBFT row failed because an RPC closed while the harness collected blocks at load
  about 180, which was called "a load symptom, not a judged result" and re-run alone; the raft "hang"
  counter declares a hang after one RPC gets no reply in 3 s, which a healthy Go member can miss at
  that load (12.19); the storage agent's batch of round-change runs was discarded for load (AUDIT-5
  §G). The rehearsal records load next to every check (`26a4387`; stage 1 on `0373415` ran at load 1.8
  to 10.8); the empty-block batch starts only on a quiet host (`215efd2`); the footprint script
  refuses to start above load 2.0, and its comparison discards runs started above it and calls a
  session INVALID when Go's own spread exceeds the noise gate (1.15 for CPU, 1.10 for memory;
  AUDIT-3 C, `CRITERIA.md` §3.3). Section 7 item 10 says one rehearsal was thrown away because a load
  test ran beside it; we found no record of that event in the audit files, `STATUS` or the commit
  messages (reasoning not recorded).
- *Negative controls and mutants* (`CRITERIA.md` §0.3). Every harness runs once against a stub that
  does nothing (must FAIL) and once with Go as the candidate (must PASS functionally and FAIL the
  footprint rule). Later checks also run against mutants: the regression tests for 12.3 fail on the
  old code (4 of 7 and 6 of 6); the flag-grammar check fails 16 of 16 cases on the old image and 15
  of 16 pass on the fixed one; the bloom audit found no Rust index on the build without the wiring;
  the order differential catches a Rust restarter that sorts by bytes; the lock rig's mutant fails with
  the LevelDB lock error. AUDIT-4's mutants on the 649f1f7 scenarios found one test that passed
  with a deliberately wrong quorum rule (V-6, 12.2).
- *Vacuous tests and stale builds.* AUDIT-1 found tests that pass by doing nothing when an
  environment variable or a fixture is missing (V-1 to V-6). `PORTING.md` rule 11 (no test may pass
  by doing nothing) had landed in `38f3ffc` itself, after those tests were written (AUDIT-1, timing
  note).
  It also found that `git archive` stamps every file with the commit time, so two exported trees
  sharing one build directory can reuse each other's artifacts: the auditor hit it once, when the
  regression tests for 12.3 appeared to pass on the old code. Each exported tree now gets a fresh build
  directory (AUDIT-1, "Hazard for anyone comparing two commits").
- *Retired instructions are information, not a verdict.* They hardly change with load, so they show
  whether an optimisation worked on a busy machine, but they are not CPU time: Go and Rust differ
  in instructions per cycle (`CRITERIA.md` §3.3 item 6). The verdict stays on CPU seconds and peak
  memory, with the strict rule `max(candidate) <= 0.5 x min(Go)`.

**Lead's reasoning (added 2026-12-04).** On the load-test event in the last bullet: this was the lead's own mistake, reported to the owner
at the time and not written into a file. A storage load test was started on the same Mac while a
rehearsal was running; the rehearsal's timing checks were then meaningless and the run was
discarded and repeated alone. The per-check load figures and the "refuse to start on a busy host"
guards were added because of it.

*Idle against load.* Section 10.3 lists the numbers. Under work the ratios are 0.35 to 0.55 for CPU
and 0.4 to 0.6 for memory (import 0.43 CPU and 0.39 memory on macOS; one pair in Linux containers
0.54 and 0.57; catching up 5,000 blocks 0.42 memory; building the log index 0.40 memory). At rest:
the idle QBFT node on macOS is 0.83 CPU and 0.26 memory (`STATUS`, W3, one run at load 15 to 55),
and the running node on the 2,000,000-block chain in a container is about 1.0 for memory (57 to 64
MiB against 53 to 60 MiB; cifs README). These two idle figures are on different bases (macOS process
memory against a container's cgroup peak) and we found no statement that reconciles them. The
explanation in section 10.4 (idle memory is mostly fixed costs kept at Go's sizes on purpose, and
Go's heap is small when nothing happens) is the lead's reading. The only measurement aimed at it,
`acceptance/cifs/big/attr.sh`, splits anonymous memory by flag variant, and its output is not in
the repository.

**Options considered.** Using retired instructions as a stand-in for CPU time was weighed and
rejected in `CRITERIA.md` §3.3 item 6, with the reason given there. Other options: reasoning not recorded.

**Decision.** The rules above. **The footprint target (half of Go's CPU and memory) is not shown. It
was deferred by the owner on 2026-12-02 and is to be measured on the cluster; nothing in this
section is a verdict.**

**How it was verified, and what remains open.** The controls are listed in `acceptance/bench/controls/`
and `acceptance/interop/controls/README.md` (21 results as expected, AUDIT-3 D). Open: no footprint
decision run was ever made on a quiet machine (AUDIT-4 E); Go's own CPU time was bimodal on the
loaded machine (13.49 to 22.77 s for the same import), which is why the session was INVALID
(AUDIT-3 C).

### 12.15 Stage-1 rehearsal findings not covered above

These come from AUDIT-5 §F and §G. F-3, F-4 and F-5(a) are in 12.11 and 12.9.

**Symptom / question.** Four findings and three re-judged checks. (1) F-1: the Rust `geth` refused
a flag given twice. (2) F-2: `dumpconfig` left out fields. (3) F-5(b): `dumpconfig <file>` ignored
the file argument. (4) The first stage-1 run (`prof-s1`) gave 33 passes and 3 failures. (5) The
Prometheus page of the Rust node.

**Analysis.**

- *F-1.* `clap` rejected `--allow-insecure-unlock` given twice ("cannot be used multiple times")
  and the node exited before opening anything; Go accepts repeats and the last wins, for every flag.
  The chart in the infrastructure repository renders that flag twice when `account.unlock` is set,
  so a pod rendered from the chart would have crash-looped. The live StatefulSets carry 31 flags,
  none repeated, and no `--unlock` or `--password`, so the production line itself would not have
  hit it. Stage 1 therefore judges on the live line (`LINE=live`, the default), with the chart
  line as a second variant. That variant was not run.
- *F-2 and F-5(b).* The Rust `dumpconfig` omitted `[Eth.TxPool] Locals, Rejournal, Lifetime` and
  `[Node] InsecureUnlockAllowed`, while the flags behind them were applied (`--txpool.lifetime` is
  parsed at `bin/geth/src/config.rs:349`, and unlocking behaves like Go over HTTP). A config file
  written by the Rust `dumpconfig` and read back with `--config` would lose those settings. F-5(b):
  Go writes the config into the file argument and prints nothing; Rust printed to stdout.
- *The three failures of `prof-s1`* were check errors, re-judged offline from `stage1.json` (AUDIT-5
  §G). (i) `authorship-rpc-same-on-go-and-rust`: the committed seals are outside the block hash and
  each node keeps the set it received, so extra data differs between Go nodes too; the corrected
  rule compares keys, miner and author, and requires the committers to be a quorum of validators on
  each node. (ii) `rust-rotates-in-string-order`: the old count included the turn missed while the
  node was held down; counted from the rejoin the Rust node had 6 own turns, all sealed by it at
  round 0, and the Go control 6 of 6. (iii) `timestamps-rust-proposed-like-go`: block 125, 12.10 (a).
- *Prometheus.* The scrape every 15 s succeeded 40 of 40 times on the Rust validator (365 to 369
  samples, at most 7 ms) and on a Go validator (732 to 740 samples); every Rust turn in the window
  was sealed at round 0.
- *Lone rounds* (`acceptance/profile/lone_rounds.py`): per window, round changes that one node
  entered alone, which would point to a stale or early timer. In both windows of the final run no
  round was entered alone and none with only one other node; the Rust validator logged no timer
  round change in the mixed window.

**Options considered.** For F-1: keep clap's behaviour and require the chart to change, or make the
binary accept repeats. The record shows the second was done; the first: reasoning not recorded. For
the three failures the choice was between changing the checks and changing the node. AUDIT-5 §G
calls all three check errors: for (i) and (iii) it shows that Go's own nodes produce the same
value, and for (ii) the count itself was wrong. The checks were changed. Whether a change to the
node was considered: reasoning not recorded.

**Lead's reasoning (added 2026-12-04).** On F-1: the chart is the owner's, already renders the flag twice, and Go accepts it. Asking the
owner to change charts so that the replacement can start is the wrong direction for a drop-in
node; accepting what Go accepts costs a few lines.

**Decision.** F-1: `f5eb7df` (repeated flags accepted, the last wins, parse errors exit 1) and
`f375cd9` (`--nodiscover` with any value disables discovery, as Go's `IsSet`). F-2 and F-5(b):
`45f0856` writes Go's layout to the file argument and reads every key of it
(`bin/geth/tests/dumpconfig_matrix.py`); whether that closes F-2 completely was not re-judged in
the audit files we read. The rehearsal checks were corrected as in the list above.

**How it was verified, and what remains open.** `acceptance/profile/flagclass.sh` runs 16 cases in
the release images: all 16 fail on the build before the fix and 15 pass after; the remaining case
is the F-2 print gap. The final stage-1 run (`prof-s2`, `0373415`) passed 44 of 44 checks (section
1). Open: the Rust page has about half of Go's series, and coverage of the owner's dashboard is not
audited (section 8: 53 of 76 names checked); stages 2 to 5, the chart-line variant, the W-4 cold
start rows, block numbers above the first 1024-block checkpoint in a production-shaped run, Go
starting on a datadir killed under Rust on a quiet machine, and the node on a CIFS volume inside a
network were not tested (AUDIT-5 §G, last paragraph).

### 12.16 W-3: validators selected by a contract could not run

**Symptom / question.** The row with 2 Go and 2 Rust validators and validator selection through a
contract stalled at block 20, the transition block, while Go-only passed (AUDIT-4 W-3). The Rust
validators logged `invalid validator smart contract err=no contract caller`. A Rust follower also
stopped at block 25 on a valid contract-mode chain that a Go node followed to block 70.

**Analysis.** `bin/geth` never gave the istanbul configuration its contract caller. In Go
`cfg.Istanbul.Client = ethclient.NewClient(client)` (`cmd/utils/flags.go:2273`). The unit-level
mixed-network scenario `net_contract_validators_mixed` injects its own chain caller, so it could not
see the missing wiring. The first verdict of the follower probe at `70119e5` was "PASS" and was
wrong, because its control only checked heights from the initial sync; the probe was strengthened.

**Options considered.** Reasoning not recorded in the audit. The fix follows Go's design, where the
engine gets its client at start-up.

**Decision.** `b94ffd6`: the BFT engine gets a client that calls the node's own `eth_call`
(Go's `RegisterEthService`, `Istanbul.Client`), with a node-level test of a single validator
crossing the transition (`bin/geth/src/ethereum.rs`).

**How it was verified, and what remains open.** AUDIT-4 §F at `1de35da`: with Go as first proposer
the row passes (643 s); the contract follower probe passes for a follower, a restart in contract
mode, a start at the transition block and a CLI import. A call made before the client has its
backend is an error, tested by `self_client_without_backend_is_an_error`; reading `Ethereum::new`
shows no peer block or sealing can reach the engine in that window, and one engine call does (the
`verify_header` in `BlockChain::new`, whose result is discarded, as in Go `core/blockchain.go:376`).
No log of any `1de35da` run contains the error texts. Open: the swapped arrangement then failed for
another reason, W-4 (12.7); a future change that acts on a header verified inside `Ethereum::new`
would reopen the question (AUDIT-4 §F). Go's own stop point when the contract excludes the sealer varies by one
block (25 or 26), so the probe's rule is "within one block of the referee, with a bad-block report".

### 12.17 The privacy-marker precompile skipped transactions silently

**Symptom / question.** Replaying a chain with privacy marker transactions (PMTs), the Rust state
diverged from Go's at block 45 of the I-PRIV chain unless the test called `install_vm_fetcher()`
explicitly (AUDIT-2 H-1, R-6).

**Analysis.** The PMT precompile reaches the private transaction manager through a global hook.
Initialising the manager connection did not install it, though in Go the precompile reads
`private.P`. Without the hook `fetch_private_transaction` returns an error, the precompile turns that
into an empty result, and nothing is logged; Go logs "Failed to retrieve inner transaction" at error
level. So every PMT was skipped and the private state diverged at the first one.

**Options considered.** AUDIT-2 gives two: make the manager's initialisation install the hook, or
make the precompile fail loudly when no hook is installed, with a test that does only the
initialisation and then imports the I-PRIV chain.

**Decision.** `b903142`: `set_p` installs the hook (`crates/private/src/lib.rs`) and fetch
failures are logged at error level; a test uses only `set_p` (`crates/private/tests/pmt_precompile.rs`).

**How it was verified, and what remains open.** AUDIT-3 rebuilt the replay probe without its explicit
call: all 266 canonical lines equal and no key-class difference; the same replay without the hook
had diverged at block 45. Open: any code that does not go through `set_p` would still have no
hook; none is known.

### 12.18 The snapshot tree and the state sync

**Symptom / question.** AUDIT-1 found two gaps in the state crate at `38f3ffc`: M-1, the snapshot
tree was not wired into the state database (and the trie prefetcher was absent); M-3, `StateSync`
panicked with `sub-trie ancestor not found` in all 11 state-sync tests, which were ignored with a
stale reason.

**Analysis.** M-1: `SNAPSHOT HOOK` comments stood where code belongs. Results stayed the same
because reads fall back to the trie, but a Rust node would not have maintained the snapshot keys Go
keeps, so a rollback to Go would have found a stale snapshot and regenerated it, which touches the
rule that Rust-written data stays usable by Go. The prefetcher is a footprint feature of Go
(`core/state/trie_prefetcher.go`) and was undeclared. M-3: the account callback queued the storage
sub-trie and code requests, and they were added after the trie scheduler had already committed and
removed the parent request. Go calls `AddSubTrie` and `AddCodeEntry` from inside the leaf callback
while the parent is still pending (`core/state/sync.go:50-51`; Go panics on a missing ancestor at
`trie/sync.go:179`). A Rust node could not have completed snap or fast sync from Go peers.

**Options considered.** Reasoning not recorded in the audit; the fix follows the shape of Go's
callback, which registers the sub-tries while the parent is pending.

**Decision.** The trie scheduler already had an after-children hook at `38f3ffc` (`1a2c852`, a
commit before the audit; AUDIT-1 notes that `StateSync` did not use it). `c64ebf0` made the state
sync use it (`crates/state/src/sync.rs`) and wired the snapshot tree into the state database
(accounts, storage, destructs, commit and cap; `crates/state/src/statedb.rs`,
`crates/state/src/snapstate.rs`), and runs the `/snap` fixture leaves. The audits name no fix
commit; the commit message of `c64ebf0` ("snapshot tree wiring ... and state sync hook") is the
match.

**How it was verified, and what remains open.** AUDIT-2 confirms M-3 fixed at `c7f2fd7`
(`cargo test -p quorum-state`: 45 + 6 passed, 0 ignored), and reads the journal Go loads without
regenerating (12.4). Full and fast sync in both directions pass; the Rust snap syncer is wired but
not re-judged by the auditor (README, section 8).

### 12.19 Raft peer addition: a lock-order change whose reason was not confirmed

**Symptom / question.** The raft handler's `addPeer` in Rust was reordered in `bed7ce7`. Is that
visible to Go members, and was the Go hang it was meant to avoid real?

**Analysis.** The commit message says Go's `addPeer` holds `pm.mu` while the p2p server loop can wait
for it in `peerExist`, which hangs a Go member now and then. AUDIT-5 §B read the Go source:
`raft/handler.go:795` `addPeer` holds the write lock across `p2pServer.AddPeer` and
`transport.AddPeer`; `AddPeer` is a channel send received by the dial loop, which never takes the
lock; `peerExist` (read lock) is reached only from the per-connection handshake in
`p2p/server.go:982`, not from the server loop or the dial loop. So `addPeer` can delay inbound
handshakes, but the source alone does not form the cycle the commit describes; the hang the agent saw
may have another cause (its harness keeps goroutine dumps). What the Rust change does: it records
the peer before dialling and does not hold its handler lock while dialling, which changes only the
member's own lock order; nothing different goes on the wire, and a Go member can notice only a
slightly earlier dial or accept.

**Options considered.** Reasoning not recorded.

**Decision.** `bed7ce7` (`crates/raft/src/handler.rs`): the peer is recorded before p2p is asked to
dial.

**How it was verified, and what remains open.** The test harness (`crates/raft/tests/common/cluster.rs`)
fails a mixed test if any Go member hung, even after a restart, and `QUORUM_CLUSTER_ALL_GO=1` gives the
Go-only control. Confound: a hang is declared when one `raft_leader` RPC gets no reply within 3 s in
the first 5 s, which a healthy Go member can miss under load, so a hang should be confirmed by the
goroutine dump. The measured hang rate, Go-only against mixed, was pending. Conflicting record: the
commit message states the lock cycle as fact; AUDIT-5 §B could not reproduce it from the source.

### 12.20 A proposer that loses its turn to a timer left over from the previous block

**Symptom / question.** In the rolling rehearsal one Rust validator did not seal one of its own
turns: block 206 was sealed at round 1 by the next validator (AUDIT-5 §H). Is that a defect of the
port?

**Analysis.** When the next block would be empty, QBFT delays the proposal by the empty-block
period minus the block period (50 s here) with a timer. Go does not stop that timer when the block
is committed: `consensus/istanbul/qbft/core/request.go:58-63` starts it and
`consensus/istanbul/qbft/core/final_committed.go:25` leaves it running. If it fires after the
commit, it starts a round-change timer in the new sequence on a node that is waiting to propose,
and that node changes round alone and loses its turn. The Rust code has the same two sites
(`crates/istanbul/src/qbft_core/request.rs`, `crates/istanbul/src/qbft_core/final_committed.rs`).

**Options considered.** Stopping the timer at commit would remove the lost turn, but it would make
a Rust validator time out at different moments than a Go validator in the same network, which is
consensus timing and therefore strict (`PORTING.md`, Scope). Rejected.

**Decision.** No change. The behaviour is Go's and is kept.

**How it was verified, and what remains open.** A direct probe built the situation on purpose
(run `prof-w4`, `measure.stale_timer`): the turn was lost in 2 of 2 Go repetitions and 2 of 2 Rust
repetitions, with the second timer line 20.0 s after the first in all four. The lead read the four
records in the result file. Open: the Go probes have no load reading of their own; an operator
will see an occasional round-1 block after an empty period on either implementation.
