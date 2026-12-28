# quorum-rs

A Rust port of [GoQuorum](https://github.com/Consensys/quorum) 24.4.1 (go-ethereum 1.10.3 fork).

**Status (2026-12-04): work in progress; not deployed anywhere. The node runs on Go data directories, produces blocks, syncs with Go nodes and takes part in mixed Go/Rust clique, IBFT, QBFT and raft networks. Replacing ONE validator of a Go QBFT network has passed its rehearsals on the image built from `0373415`: 44 of 44 checks on a production-shaped five-node network (`acceptance/AUDIT-5.md` §G) and the same swap on an SMB share mounted like Azure Files without `nobrl` (`acceptance/cifs/results-2026-12-03/phases-cifs-0373415*`). Replacing all five nodes one after another was rehearsed once on the same image and passes after the auditor re-judged 6 raw failures out of 59 checks (4 over-strict timestamp checks, 1 script crash, 1 lost turn that Go reproduces; `acceptance/AUDIT-5.md` §H). A cold start of all five nodes takes about 37 s to mesh and about 55 s to the first block on Rust and on Go alike. Not covered: the real Azure Files service, the deployment pipeline's changing steps, a validator-set checkpoint during the rolling replacement, and runs longer than hours. Not independently audited: the wiring of permissioning, contract extension, qlight and snap sync into the node. The footprint target (CPU and memory at most half of Go's) was deferred by the owner on 2026-12-02; it has no verdict and is not claimed as met (near the target under load, about equal to Go at rest; see `MISSION-REPORT.md` section 10).** `MISSION-REPORT.md` explains how the port was done, how it was verified and how to maintain it. The table below is the source of
truth for what exists; anything not listed as verified must be assumed missing.

## Goal

1. The port functions the same as GoQuorum at the blockchain protocol level: same encodings,
   hashes, EVM results, state roots, private-transaction semantics, consensus rules and wire
   protocols, so Rust and Go nodes can run in one network. At the node level (command line,
   logs, metrics, error wording, auxiliary tools) the port is free to differ; see `PORTING.md`.
2. CPU time and peak memory are at most half of the Go binary on the same workload.
3. Backward compatibility with existing data: the port opens a data directory produced by the
   Go version as it is (chain database, freezer, state, private state, raft logs, keystore,
   node files) and continues from there, with no export/import or migration. Data written by
   the port stays readable by the Go version.

The mechanical pass criteria, the measurement harness and the Go baseline numbers live in
`acceptance/`. Porting rules for contributors are in `PORTING.md`.

## Status

| Go package | Crate | Ported | Verified against Go |
|---|---|---|---|
| `common` (types, hexutil, math, bitutil, prque, mclock, formatting) | `crates/common` | yes, gaps listed below | Go vectors + Go-generated differential data (103 tests) |
| `rlp` (+ derive macro) | `crates/rlp`, `crates/rlp-derive` | yes, gaps listed below | Go vectors, RLPTests fixtures, Go-generated differential data (50 tests) |
| `crypto` (secp256k1, ECIES, blake2b F, bn256, BLS12-381, signify) | `crates/crypto` | yes, gaps listed below | Go vectors + differential data (73 tests) |
| `params` | `crates/params` | yes, gaps listed below | Go tests + differential data (22 tests) |
| `core/types` | `crates/types` | yes, gaps listed below | Go tests, TransactionTests fixtures (93/93 of Go's run set), byte-identical differential data (62 tests) |
| `ethdb`, `core/rawdb` | `crates/ethdb` | yes, gaps listed below | 77 tests incl. Go interop both ways: LevelDB files, freezer (byte-identical), crash repair, lock exclusion, legacy receipt/tx-lookup formats |
| `trie` (+ clean-cache journal) | `crates/trie` | yes, gaps listed below | 100 tests: Go vectors, TrieTests fixtures, ~510 random Go-vs-Rust scripts, Go interop on LevelDB both ways |
| `core/vm` | `crates/vm` | yes, gaps listed below | 92 tests re-run by the lead: Go vectors, all precompile vectors, 1,321 programs byte-identical to Go `evm --json` traces, memory expansion (exact out-of-gas point, Go's errors for huge offsets) |
| `core/state` | `crates/state` | yes, gaps listed below | 40 tests (11 state-sync tests ignored until a trie hook lands); all TestState fixtures without the snapshot layer; head state of a real Go QBFT data directory dumped identically, writes continued in both directions |
| `core/state/snapshot`, `pruner` | `crates/snapshot` | yes | 59 tests re-run by the lead, incl. Go differentials |
| `core` (state transition, genesis, block validation and processing incl. private state, blockchain, header chain, tx pool, fork id, chain indexer) | `crates/core` | yes | 323 tests re-run by the lead (one timing-based header-abort test, ported from Go as it is, failed once on the loaded machine and passed 5 of 5 alone), incl. Go's blockchain insert/reorg, SetHead and crash-repair tests; all 11 Go data directories re-executed with databases equal to Go's (second audit); a Go chain with privacy marker transactions replayed as both parties and the non-party with every private root, receipt and database key equal to Go's |
| `tests` (fixture runners), `cmd/evm` | `crates/tests`, `bin/evm` | yes | re-run by the lead: 92,703 fixture leaves, 92,397 pass, 306 skipped, 0 fail; every per-test outcome equal to Go's for BlockchainTests (3,404 pass / 5 skipped), state tests incl. the snapshot variants (70,328 / 2), VM (609), RLP (55), Transaction (93 / 18), Difficulty (17,882 / 279); `evm` CLI 83/83 and `t8n` 129/129 differential cases |
| `cmd/rlpdump` | `bin/rlpdump` | yes | 2,000+ live cases (stdout, stderr, exit code) identical to the Go binary; 537 recorded Go vectors |
| `consensus` (interfaces, ethash), `clique`, `istanbul` (IBFT/QBFT engines, message types and core state machines) | `crates/consensus`, `crates/clique`, `crates/istanbul` | yes | 25, 9 and 102 tests re-run by the lead: Go and Rust validators reach consensus together through a test hub under IBFT, QBFT, an IBFT-to-QBFT switch, validator vote-in and vote-out, validators selected by contract, the quorum-rule switch before and after its fork block, a crashed validator and an empty-block period, each side importing the other's sealed blocks; Go opens and verifies a data directory written by a Rust validator; Rust IBFT/QBFT cores in lockstep with the unmodified Go cores (42,000 events each), headers of 8 Go data directories verified, Go-generated chains with corrupted headers accepted/rejected as Go, all 100,150 clique headers of a Go chain verified |
| `p2p` (enode, ENR, NAT, RLPx, discovery v4/v5, DNS discovery, server, dial, Quorum permission files, qlight TLS transport, nodestate, tracker) | `crates/p2p` | yes except `p2p/simulations`; gaps listed below | 227 tests re-run by the lead, incl. live interop with Go `geth`, `bootnode` and `devp2p` (dial both ways, discovery v4/v5, qlight TLS), node database and nodestate records read and written both ways |
| `eth` (wire protocols eth/65+66 and snap/1, protocol manager, peer set, full-sync and fast-sync downloader with state sync, block and transaction fetchers, consensus message hooks) | `crates/eth` | full and fast sync yes; snap syncer wired (`--syncmode snap`, smoke test `bin/geth/tests/smoke_snap_sync.py`) but not re-judged by the auditor; qlight is its own crate (row below) | 145 tests re-run by the lead, 0 failed, incl. live tests against Go nodes through the real peer layer: full sync and fast sync in both directions (Go's state verification passes after fast-syncing from Rust), a Rust QBFT validator among 3 Go validators, a Go and a Rust clique signer alternating blocks through broadcast. Two fast-sync tests failed once each under load for the porting agent and are under investigation |
| `rpc` (server, client, HTTP/WS/IPC, subscriptions) | `crates/rpc` | yes, gaps listed below | 102 tests: 182-request replay byte-identical to Go on stream/HTTP/WS; 168 raw requests against a live Go `geth` with 0 mismatches; Rust client against the Go node |
| `internal/ethapi` (eth, net, web3, txpool, personal and private-transaction methods, filters, struct-logger tracing) | `crates/ethapi` | yes for reads; calls that need the miner's pending state do not work yet | see `cmd/geth` row |
| `node`, `cmd/geth` (`init`, `account`, `import`, `export`, `dumpconfig`, node with RPC, block production, peer protocols and full/fast sync) | `crates/node`, `bin/geth` | node that reads Go data, produces blocks (clique, IBFT, QBFT), syncs and takes part in mixed Go/Rust networks; refuses to start for features it lacks (contract-based permissioning, contract extension) | independent audit 4 (clean builds at commits 70119e5 and 1de35da, `acceptance/AUDIT-4.md`): the compatibility check passes on 10 of 11 Go data directories; the raft one passed later, at ff2a4ac, so all 11 have passed, not all on one commit. Mixed Go/Rust networks pass in both arrangements for full sync, multiple private states, IBFT, QBFT and clique; the bad-block guard passes; a Go node snap-syncs from a Rust node. Probes pass for sync through a reorg, dropping a peer that sends a bad block, transaction propagation both ways incl. private and privacy-marker transactions, handshake rejection, permissioned-node files. The contract-selected-validator defect of audit 3 is confirmed fixed. **Defect W-4, fix committed (469b510), auditor's confirmation pending:** a network that runs QBFT from block 1 under load stalled for 9-10 minutes at block 1 when a Rust validator was the first proposer, because it sent its first proposal a few milliseconds before any peer was connected; no wrong block resulted. The node now waits up to 1 s for its first peer before it starts sealing (see known differences); the chain agent's runs: 10 of 10 starts without a stall where the old binary stalled 9 of 10. **Defect found 2026-12-02 by the EVM agent on a Samba stand-in, fix committed (ae9fc0a; the node now takes only the flock, as Go does; ethdb tests re-run by the lead on macOS: 79 passed; audited at d2534ee with release images on the stand-in: the image of 25bea79 fails at `geth init`, the image of c2d8513 starts, Go and Rust refuse each other from the same and from a second mount and reopen 0.3 s after a kill):** on a CIFS mount without `nobrl` the node failed with `IO error: lock .../chaindata/LOCK: Permission denied` (flock by the node plus fcntl by LevelDB on the same file); Go, which only flocks, starts. **Open:** the W-4 fix does not cover a Rust-majority cold start (2 of 5 all-Rust starts lost the first proposal and needed a round change, 95 s; 0 of 4 Go-only). `--syncmode snap` is accepted since c2d8513 (3 geth-level tests by the networking agent, Rust as syncer from a Go and from a Rust source and resumed after an interrupt; not re-run by the lead). The command line of the owner's production pods (metrics and pprof flags with the Prometheus page, `--emitcheckpoints`, `geth removedb`, `geth init` on an existing data directory) is accepted since 25bea79 (4 tests by the chain agent, not re-run by the lead). Open check L-1: 32 start-up calls to the private transaction manager against Go's 38 |
| `accounts` (keystore, ABI, bind runtime, external signer, pluggable, usbwallet, scwallet) | `crates/accounts` | yes except the `abigen` generators and the simulated backend; gaps listed below | 131 tests re-run by the lead: Go-dumped ABI vectors + 3,000 random cases, keystore of a real Go node read and written both ways, hardware wallets against scripted transcripts only (never on real devices) |
| `private` (Tessera, Constellation, qlight proxy), `multitenancy` | `crates/private`, `crates/multitenancy` | yes, gaps listed below | 79 and 9 tests re-run by the lead: requests compared with the Go client against a mock transaction manager, TLS against a Go server, 8,000 random URL/token cases against Go |
| `miner` | `crates/miner` | yes; wired into `geth --mine` | 21 tests re-run by the lead (Go's miner, worker and unconfirmed tests incl. private state); the auditor's miner probe (same transactions in the same order, same roots as the Go miner; Go imports the Rust-sealed chain) was run by the porting agent, not yet independently |
| `raft` | `crates/raft` | ported and wired into `geth --raft`; mixed Go/Rust networks with the real binary pass in both arrangements (auditor at ff2a4ac; EVM agent 8 of 8 runs) | 72 tests re-run by the lead from a clean copy, 0 failed: the Rust handler restarts from the Go-written raft directory and mints, Go restarts from what Rust wrote, and back; the minter reproduces all 449 Go-minted blocks byte for byte; Go and Rust transports exchange messages both ways; 10 live three-member cluster scenarios with Go and Rust members (fresh start, leader kill and re-election, transaction forwarding, learner and voter joins, removals, catch-up by snapshot) using a test binary, three members and no load. An earlier run of the auditor's raft row failed both ways; it was traced to machine load (about 200) with a 7.9 s fsync stall and to behaviours of the Go node itself (a learner kept out by Go's 35 s dial history, a Go-internal `parent diff layer is stale` panic, a Go lock hang in `NodeInfo`). Further raft work is paused by the owner |
| `extension` | `crates/extension` | yes; wired into `geth` (89c9fac), Go/Rust pairings pass in the four arrangements (tests in `bin/geth/tests/`); the wiring is not independently audited | 62 tests re-run by the lead: contract calldata, transactions and events equal to Go's; 40 state-setting scenarios with private state root and privacy metadata equal to Go's; `activeExtensions.json` round-trips with Go byte for byte |
| `permission`, `qlight` | `crates/permission`, `crates/qlight` | permission ported (caches, config, v1/v2 contract calls, controller, watchers, `quorumPermission` API) and wired into `geth` (3aedf42; `bin/geth/tests/permission_matrix.py`, four Go/Rust pairings pass). qlight ported, including TLS and private transactions against Go at crate level, and wired into `geth` (e8278a7; `bin/geth/tests/qlight_matrix.py`, four pairings); private transactions and TLS through the node are untested. Neither wiring is independently audited | permission: 27 tests re-run by the lead from a clean copy, 0 failed (Go's permission tests for v1 and v2 on a real in-memory chain with Go's contract bytecode) |
| out of scope (node-level tools and layers, see `PORTING.md`): `abigen`, `clef`/`signer`, `puppeth`, `faucet`, `p2psim`, console, GraphQL, `ethstats`, plugins, `les`/`light`, mobile | — | not planned | — |

### Known differences from Go in the crates marked "yes"

- **Start of sealing (deliberate, node level):** a Rust IBFT/QBFT validator that has static peers waits up to 1 s for its first eth peer to be registered before it starts sealing, so that its first PRE-PREPARE can reach a peer; a lone validator or one without static peers starts at once. Go starts sealing at once, and on a network that runs QBFT from block 1 under a steady transaction stream a first PRE-PREPARE that reached nobody stalls the network until the stream pauses (2 of 8 starts in our Go-only control; before this change a mixed network with a Rust first proposer stalled far more often because the Rust node starts about 2 ms faster). Consensus rules and every message sent are unchanged; only the moment sealing starts differs. Commit 469b510, harness `bin/geth/tests/w4_start_race.py`; independent confirmation by the auditor pending.
- **Redial of static peers (deliberate, node level):** when two nodes dial each other in the same instant, each keeps its own connection and refuses the other's, both drop, and both retry when the dial history expires 35 s later. Go retries at exactly 35 s, so a pair that crossed can cross again every cycle (in a gated test 2 of 300 Go pairs never connected within 130 s; Rust without jitter behaved the same). Rust adds a random 0-1 s to each dial-history entry (fb811ef): 300 of 300 pairs connected within one cycle. Nothing on the wire changes.
- **Static peer DNS re-resolution (deliberate, node level):** Go resolves the hostname of a static enode URL once when it parses `static-nodes.json`, skips a name that does not resolve, and keeps the resolved IP for the life of the process; after a peer restart with a new IP the node never reconnects. Rust keeps the hostname of static/trusted peers (via a separate lenient static parser, while `enode::parse` keeps Go's behaviour), re-resolves it through the dial scheduler's injected resolver (a `ServerResolver` doing DNS off the async workers in the node) when a dial fails, keeps the hostname on the resolved node so later failures resolve again, and dials the stored resolved IP so async paths do no blocking DNS via `Node::ip()`, and keeps names that did not resolve at start-up in the static set, retrying them on every dial-history cycle (about 35 s, capped at that interval) instead of dropping them. Nothing on the wire changes (KNOWN-ISSUES.md #2; scripted-DNS tests in `crates/p2p/src/dial_tests.rs`, node-level retry check in `bin/geth/tests/owner_line.rs`, parsing tests in `crates/node/tests/node.rs` and `crates/p2p/tests/compat_nodedb.rs`).
- **qlight client reconnect (deliberate, node level):** Go's qlight client never unregisters its server peer, so after losing the server it cannot reconnect (max peers is 1). The Rust client unregisters the peer and reconnects (test in ac41a17). Nothing on the wire changes.
- Fixed after the first independent audit (`acceptance/AUDIT-1.md`): a list whose last element lacked fields was decoded as a shorter list where Go rejects it; 295,299 inputs now give the same accept/reject decision as Go except 25 declared cases with integers above 256 bits.
- Go `*big.Int` fields (header, transaction, receipt, chain config) are 256-bit here; larger values fail at decode instead of later. A nil big integer is zero.
- Go's nil-versus-empty slice distinction is lost (a nil log list serialises as `[]`, Go prints `null`).
- Receipts of multiple private states are written in sorted order and the snapshot journal in an arbitrary order; Go writes both in its random map order (two Go imports of the same chain already differ from each other). Go decodes and loads the Rust-written values.
- Some decode error texts differ where Go prints reflection type names (`ExtractIstanbulExtra`, `ExtractQBFTExtra`, TOML/JSON syntax errors).
- RLP decoding into `String` is lossy for non-UTF-8 bytes (use byte types where it matters).
- Not ported: `Block.String()`, `Bloom.Big`, `common/compiler` (solc wrapper), blake2b hash constructors, `signature_nocgo.go`, ECIES on P-256/384/521, the HTTP/TLS client helpers of `common/http`, `fdlimit` on Windows.
- EVM and state: only the JSON trace logger is byte-compared with Go; the struct/markdown loggers are not. Go's internal debug log lines are not emitted. The journal merges repeated writes to one storage slot (no Go counterpart; covered by the fixtures and 1,000 random snapshot/revert cases). Keccak-256 uses assembly kernels on x86_64/aarch64.
- RPC: a `null` list argument is answered as `[]` (Go: `null`); error text for a wrongly typed field inside a struct argument is not Go's; plain floats can format differently unless the Go-format wrapper type is used; TLS, CORS, virtual hosts and gzip are covered by unit vectors only.
- p2p: `p2p/simulations` and metered connections not ported; discovery uses real timers instead of an injectable clock; the DNS resolver is a minimal one (no search list); TLS and DNS error texts differ; a few inputs that make Go panic return an error instead; UPnP/NAT-PMP never ran against a real gateway.
- Accounts: `bind.Bind` code generators and the simulated backend not ported; about 20 Go ABI tests have no Rust counterpart yet; some paths return an error where Go panics; smart-card pairing file is rewritten sorted and truncated (Go leaves stale bytes).
- Private transaction client: one HTTP connection per request; the end-to-end path through the EVM is not tested yet; checked against a mock transaction manager, not real Tessera.
- Trie: metrics and parallel hashing omitted; the sync bloom filter uses a different (in-memory only) hash scheme.
- LevelDB: the store is vendored C++ LevelDB 1.22 patched to stay goleveldb-compatible; `Stat` supports a subset of properties. The Go/Rust lock exclusion was run on macOS and, since `ae9fc0a`, in Linux containers on an SMB stand-in (`acceptance/AUDIT-5.md` §D); the real Azure Files service is untested.
- Go data compatibility: `acceptance/compat` holds 11 data directories built with the Go binary (clique with 10,122 frozen blocks, QBFT, IBFT, raft, private transactions, multiple private states, archive, kill -9 cases, keystore + transaction journal). Second independent audit (`acceptance/AUDIT-2.md`, at commit c7f2fd7): every chain of the 11 directories was re-executed block by block through the Rust blockchain code with the real consensus engine into a fresh database; for the 10 smaller ones the result equals the database Go builds from the same blocks key by key (public and private state, receipts, lookups), Go reads it back identically and re-exports the same bytes; the 100,150-block clique chain imported fully, its comparison is reported separately in the audit. A chain with privacy marker transactions, a 4-validator QBFT chain with a validator contract, a reorg, a side chain and two rewinds gave the same result. With the Rust node as candidate the check passes every phase item except one answer (`admin_nodeInfo` protocols, empty until peer sync is wired in), so its verdict is still fail; the raft directory cannot run yet.

Footprint criterion: **not met, and deferred by the owner on 2026-12-02** (to be measured on the
cluster after deployment). The table below was taken early by the porting agents on a heavily
loaded machine (load average 25 to 90): raw medians of 5 runs, not verdicts. Later indicative
node numbers are in `acceptance/STATUS.md` (footprint section) and `acceptance/cifs/README.md`:
about equal to Go when idle, about 0.4 of Go's memory while importing or catching up.

| Workload | CPU vs Go | Peak memory vs Go | Target 0.50 |
|---|---|---|---|
| `evm statetest`, 181 files (W1) | 0.35 | 0.05 for the largest process (48 MB vs about 1 GB) | both met on these raw numbers |
| `evm run`, CPU loop (W2a) | 0.39–0.49 | 0.01 | borderline on CPU |
| `evm run`, 256 MiB memory program (W2b) | 0.40–0.52 | 0.27–0.32 | borderline on CPU |
| Block import, 3,000 clique blocks with 12,003 transactions, seals verified on both sides (W4; Rust measured with the import benchmark tool, not yet the `geth` binary) | 0.50 by retired instructions (18.8 G vs 37.4 G; was 0.59 three rounds earlier) | 0.42 peak RSS (147 MiB vs 348 MiB) | CPU on the line, memory met on these single runs; an allocator change and a streaming import in `geth` are still to come |
| Trie, 300k leaves (component) | 0.59 before the latest optimisation round | 0.92 before the latest round | to be re-measured |
| LevelDB store (component) | 0.78–0.90 | under 0.5 | CPU not met |

## Layout

- `crates/` — one crate per Go package (see the crate map in `PORTING.md`)
- `bin/` — command-line tools (`geth`, `evm`, `bootnode`, …) once they exist
- `acceptance/` — pass criteria, benchmark scripts, Go baseline

## Building

```sh
cargo build --release
cargo test --workspace
```

## Node image

The `Dockerfile` at the repository root builds the node image (linux/amd64, release profile,
`--locked`, root user, busybox ash as `/bin/sh` as in the `quorumengineering/quorum` image). Build it
from the root of a clean checkout of the commit to ship:

```sh
C=$(git rev-parse --short=7 HEAD)
docker build --platform linux/amd64 --build-arg COMMIT=$C -t <registry>/quorum-rs:$C .
```

Before pushing, check that the chart's start script will hand PID 1 to `geth`, so that the pod's
SIGTERM stops it cleanly (state written). The last line must print `1`:

```sh
docker run --rm --platform linux/amd64 --entrypoint /bin/sh <registry>/quorum-rs:$C \
  -c 'command -v cp rm mkdir cat cut geth >/dev/null && geth version; cut -d" " -f1 /proc/self/stat'
```

With debian's dash as `/bin/sh` it prints another number: `sh` stays PID 1, ignores SIGTERM, and every
pod stop becomes a SIGKILL at the end of the grace period.

## Licence

Derived from GoQuorum and go-ethereum. The library is licensed under the GNU Lesser General
Public License v3.0 (`COPYING.LESSER`) and the binaries under the GNU General Public License
v3.0 (`COPYING`), as in the original project.
