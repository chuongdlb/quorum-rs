# quorum-raft: design

Port of GoQuorum `raft/` (24.4.1) and of the parts of etcd it uses. The pinned etcd is
`github.com/coreos/etcd v3.3.20+incompatible`, replaced in `go.mod` by
`github.com/Consensys/etcd v3.3.13-quorum197+incompatible`. Everything below refers to that
module (`raft`, `raft/raftpb`, `wal`, `wal/walpb`, `snap`, `snap/snappb`, `rafthttp`,
`pkg/{fileutil,ioutil,pbutil,crc,types}`, `version`).

Scope: strict at protocol, wire and on-disk level (porting rules 9-11); flexible at node level
(goroutines and channels become threads and `std::sync::mpsc`; Go `net/http` becomes a small
HTTP/1.1 implementation over `std::net`).

## 1. Core choice: port of etcd's raft, not tikv raft-rs

Decision: port the Consensys etcd `raft` package line by line (about 3,500 lines of Go:
`raft.go`, `log.go`, `log_unstable.go`, `progress.go`, `storage.go`, `read_only.go`,
`node.go`, `status.go`, `util.go`).

Reasons, each checked against the sources:

1. The Consensys fork is not upstream 3.3.13. `Node` has `RoleChan() *channels.RingChannel`
   (fires `LEADER`/`NOT_LEADER` on every change of `r.lead`), which the Quorum handler uses to
   start and stop the minter. raft-rs has no such hook and the semantics (fires also when the
   lead is lost, coalescing ring channel of size 1) would have to be re-created around it anyway.
2. Quorum's learners are the etcd 3.3 learners: `ConfChangeAddLearnerNode`, a separate
   `learnerPrs` map, `ConfState{Nodes, Learners}`, `pendingConf bool`, no joint consensus.
   raft-rs follows etcd 3.4+ (`ConfChangeV2`, `learners_next`, `auto_leave`,
   `pending_conf_index`, `max_uncommitted_size`, `priority`, a different election and
   check-quorum code path). Message and `HardState`/`ConfState` fields map to the etcd
   protobufs, but behaviour does not: a Rust node using raft-rs would answer a Go node
   differently in learner promotion, pending-conf handling and `MsgHup` gating
   (`numOfPendingConf` of unapplied entries).
3. Bytes on disk and on the wire are produced by gogoproto marshalers (fields written in tag
   order, non-nullable scalars always written including zeros, `[]byte` written iff non-nil).
   The WAL framing, the `snappb` wrapper and the rafthttp stream formats are specified by
   etcd code, not by the `.proto` alone. A line-by-line port keeps one source of truth.
4. The Go raft tests are data-driven and deterministic, so they port one to one and give the
   behavioural evidence the porting rules ask for. (Go's election timeout is randomised with
   a time-seeded `math/rand`; the Rust port exposes a seeding hook for tests.)

Quorum runs it with `ElectionTick 10`, `HeartbeatTick 1`, `MaxSizePerMsg 4096`,
`MaxInflightMsgs 256`, `CheckQuorum false`, `PreVote false` (the `PreVote:` line is commented
out in `handler.go` and `CheckQuorum = !enablePreVote` is therefore false), tick 100 ms,
snapshot every 250 applied entries, `ClusterID 0x1000`. The port keeps both options
implemented (they are part of the state machine and of the ported tests) but the service
uses Quorum's values.

Known deliberate differences from Go:

* Map iteration order: Go iterates `prs` in random order, the port iterates ascending ids
  (`BTreeMap`). Only the order of messages inside one `Ready` changes.
* Unknown protobuf fields (`XXX_unrecognized`) are kept and re-emitted after the known fields
  by every message except `HardState` and `WalSnapshot` (kept `Copy`; they drop them). A fuzz
  test against the generated Go code (about 64,000 structured and mutated inputs) checks
  accept/reject and re-encoding for every type. One generated-code quirk is reproduced: the
  packed form of `ConfState` bounds its element reads by the whole buffer, not by the packed
  length.
* Logging goes through the `log` crate with the same texts for the lines that tests and the
  auditor grep (see the `BecameMinter`/`BecameVerifier`/`TxAccepted` checkpoints).

## 2. Module map

```
crates/raft/src/
  lib.rs            public interface, constructor / start / stop (documented at the top)
  pb.rs             raftpb, walpb, snappb: hand written gogoproto-compatible codec
  crc32c.rs         CRC-32C (Castagnoli) tables, `update(prev, data)`; same as Go crc32.Update
  fileutil.rs       flock locks, preallocate (fcntl F_PREALLOCATE + ftruncate on macOS,
                    fallocate on linux), F_FULLFSYNC / fdatasync, ZeroToEnd, PageWriter
  wal.rs            etcd wal: Create / Open / ReadAll / Save / SaveSnapshot / cut /
                    ReleaseLockTo / Close, record framing, CRC chain, file pipeline,
                    wal names `%016x-%016x.wal`
  snap.rs           etcd snap: SaveSnap / Load / Read, `%016x-%016x.snap`, `.broken` rename
  raft/
    mod.rs          raft.go (state machine: Step, tick, campaign, append, restore, conf)
    log.rs          log.go            unstable.rs  log_unstable.go
    progress.rs     progress.go (Progress, Inflights)
    storage.rs      storage.go (Storage trait, MemoryStorage)
    read_only.rs    read_only.go      status.rs    status.go     util.rs   util.go
    node.rs         node.go: Node thread, Ready, Advance, ApplyConfChange, RoleChan
  rafthttp/
    mod.rs          Transport (Start/Handler/Send/AddPeer/AddRemote/RemovePeer/ActiveSince/Stop)
    codec.rs        messageEncoder/Decoder, msgAppV2 encoder/decoder, link heartbeat
    http.rs         HTTP/1.1 server (keep-alive, Content-Length and chunked bodies,
                    chunked streaming responses) and client; mux of the four prefixes
    handlers.rs     pipelineHandler, streamHandler, snapshotHandler, probing handler,
                    version / cluster-id checks
    peer.rs         peer, streamWriter, streamReader, pipeline, remote, snapshot sender,
                    urlPicker, peerStatus
  state.rs          quorum-raft-state (LevelDB): `applied` -> 8 byte little endian
  address.rs        Address (RLP, new format with hostname and legacy format),
                    SnapshotWithHostnames / SnapshotWithoutHostnames
  handler.rs        ProtocolManager: startRaft, eventLoop, entriesToApply, applyNewChainHead,
                    conf changes, snapshots, role changes, local proposals
  minter.rs         minter, work, extra seal, speculative_chain.rs
  api.rs            `raft_*` RPC: role, leader, cluster, addPeer, addLearner, promoteToPeer,
                    removePeer, getRaftId
tests/              see section 4
```

Dependencies stay small: `quorum-ethdb` for the LevelDB-compatible store,
`quorum-core`/`quorum-types`/`quorum-miner`/`quorum-params`/`quorum-crypto`/`quorum-rlp`/
`quorum-p2p`/`quorum-eth` for the node-side pieces. The first four modules (pb, crc32c,
fileutil, wal, snap) and the raft core depend on nothing but `std` and `log` so they build
and test in seconds.

## 3. Formats and behaviours that must be byte-exact

* **WAL**: segment names `seq:016x-index:016x.wal`; each record is
  `u64 LE length field` then the protobuf `walpb.Record{type int64, crc uint32, data bytes}`
  padded to 8 bytes; length field carries the pad count in bits 56-58 and bit 63 set when
  padding is present. Record types 1 metadata, 2 entry, 3 state, 4 crc, 5 snapshot. CRC is
  CRC-32C chained over the `data` of every record, seeded per segment by a `crcType` record
  holding the previous running CRC. A new WAL is `crc(0)`, `metadata(nil)`, `snapshot{0,0}`;
  segments are preallocated to 64,000,000 bytes (zero filled); a cut writes
  `crc(prev)`, `metadata`, `state` and renames `N.tmp` to `seq+1-(lastIndex+1).wal`.
  A torn tail is detected as etcd does (sector-wise zero check) and zeroed on open.
* **snap**: `%016x-%016x.snap` (term, index), contents `snappb.snapshot{crc uint32, data}` where
  `data` is the marshalled `raftpb.Snapshot` and `crc` its CRC-32C; written with
  `WriteAndSyncFile` mode 0666; unreadable files are renamed `.broken`; `Load` tries newest
  first.
* **Quorum snapshot payload** (`raftpb.Snapshot.Data`): RLP of `SnapshotWithoutHostnames`
  (`[addresses[], removedRaftIds[], headBlockHash]`, each address
  `[raftId, nodeId(64 bytes), ip, p2pPort, raftPort]`) when every address is an IP, else
  RLP of `SnapshotWithHostnames` (address = `[raftId, nodeId, ip, p2pPort, raftPort,
  hostname, tail...]`). Decoding tries the new layout first, then the old one.
* **quorum-raft-state**: a goleveldb database with `OpenFilesCacheCapacity -1`,
  `BlockCacheCapacity -1`; one key `applied` -> 8 byte little endian applied index; written
  without fsync. Created through `quorum-ethdb`, which already reads/writes goleveldb files.
* **rafthttp**: HTTP/1.1; `POST /raft` (pipeline, body = marshalled `raftpb.Message`, reply
  204), `GET /raft/stream/msgapp/<fromID hex>` and `/raft/stream/message/<fromID hex>`
  (chunked response; `X-Raft-To`, `X-Server-From`, `X-Server-Version: 3.3.13`,
  `X-Min-Cluster-Version: 3.0.0`, `X-Etcd-Cluster-ID: 1000`, `X-PeerURLs`), `POST
  /raft/snapshot`, `GET /raft/probing`. Stream message framing is `u64 BE size` + protobuf for
  type `message`; `msgappv2` uses the 1 byte tag (0 link heartbeat, 1 app entries, 2 full
  message) format of `msgappv2_codec.go`. A `MsgSnap` always goes through the pipeline (Quorum
  carries the whole snapshot in the message), `MsgApp` uses the msgappv2 stream when
  attached, everything else the `message` stream, falling back to the pipeline.
  Status codes: 204 ok, 412 version / cluster mismatch, 403 member removed (pipeline),
  410 gone (stream of a removed member), 404 unknown sender.
* **Block entries**: a committed `EntryNormal` carries the RLP of a block; `ConfChange`
  entries carry the marshalled `raftpb.ConfChange` whose `Context` is the RLP `Address`.
* **Extra data of a minted block**: 32 byte vanity (zero) followed by RLP
  `[hex(raftId) without 0x as bytes, 65 byte signature of the header hash]`.

## 4. Test plan

1. `pb`: golden vectors produced by the Go etcd packages (oracle program in
   `tests/oracle/`, built with the repo's Go toolchain, `GOFLAGS=-mod=readonly GOPROXY=off`):
   random `Entry`, `Message`, `Snapshot`, `HardState`, `ConfState`, `ConfChange` encodings
   compared byte for byte, and decode then re-encode identity.
2. D4 datadir (`acceptance/compat/specs/D4-raft.json`, archive
   `D4-raft.tar.gz`): the Rust WAL reader reads Go's `0000000000000000-0000000000000000.wal`
   (CRC chain, metadata, snapshot, entries, states) and both snap files; Rust `Load` returns
   the term 2 / index 0xfb snapshot; `quorum-raft-state` yields the same applied index as Go.
3. Writer tests, both directions: Rust-written WAL and snap files are read by the Go oracle
   (`wal.Open` + `ReadAll`, `snap.Read`) and the Go-written ones by the Rust reader; a WAL
   created and filled identically by both is compared byte for byte (segment content up to
   the last record, then zero fill), including a forced cut across two segments.
4. Torn tail, bad CRC, metadata conflict, snapshot mismatch, `.broken` rename tests ported
   from `wal_test.go` and `snapshotter_test.go` (read from the module cache, ported where
   the files exist, otherwise written from the code paths above).
5. Raft core: the Go module cache keeps no `_test.go` files (checked: none under the
   Consensys etcd module), so etcd's own raft tests cannot be copied. Instead: (a) a Go
   oracle (`tests/oracle/raftdiff`, using the pinned `raft` package) runs scripted scenarios
   (campaign, propose, conf changes, learner promotion, partitions, snapshot send/restore,
   leader transfer, read index, flow control, log conflicts and truncation) on an in-memory
   network and prints every `Ready` (soft state, hard state, entries, committed entries,
   snapshot, messages, read states) and the `Status`; the Rust port runs the same script and
   the dumps must be identical. Scenarios avoid the randomised election timeout (they use
   `Campaign`/`MsgHup`, or both sides seed the timeout) so both runs are deterministic;
   (b) Rust unit tests for the invariants etcd's tests cover (`log`, `unstable`, `storage`,
   `progress`/`inflights`, `limit_size`, vote rules, `maybe_append`, `find_conflict`,
   `restore`), written from the Go sources; (c) a randomised network simulation with a fixed
   seed checking Raft safety (one leader per term, committed prefix agreement).
6. rafthttp: a recorded Go rafthttp exchange (pipeline POST, `message` stream, `msgappv2`
   stream including link heartbeats and the term/index compression, snapshot POST) is
   decoded and re-encoded identically; Rust server answers a Go `rafthttp.Transport`
   client and Rust client talks to a Go server in the oracle program.
7. Quorum logic: ported `handler_test.go`, `minter_test.go`, `backend_test.go`
   (speculative chain accept/unwind, extraSeal, InvalidRaftOrdering, entriesToApply,
   address and snapshot RLP in both formats, role strings, `raft_cluster` shapes).
8. Integration: `tests/handler_d4.rs` (Rust restarts from D4, Go from what Rust wrote, Rust
   again from what Go wrote; `raft_*` answers equal Go's recorded ones) and
   `tests/cluster_mixed.rs` (3-member Go/Rust clusters from static-nodes.json in both
   leadership arrangements with leader SIGKILL and re-election, transactions sent to
   non-minters, a Go and a Rust member each as learner + promote and as voter, removal of a Go
   and of a Rust member, and a Go and a Rust member that fall 280 blocks behind and catch up
   by raft snapshot and block sync). The auditor compat phases on D4 and interop row I-RAFT
   run as soon as `bin/geth` wires the service in.

Rule 11: every test above that needs the Go oracle or a Go-written file fails if it is
missing; the opt-out is `QUORUM_NO_GO_ORACLE=1`.

## 5. Interface for the node wiring (also at the top of `lib.rs`)

```rust
let service = quorum_raft::service::register_raft_service(
    &stack, &RaftFlags { block_time_millis, join_existing_id, use_dns, raft_port, raft_log_dir },
    static_nodes, RaftServiceConfig { blockchain, tx_pool, downloader, etherbase, calc_gas_limit,
                                       pending_logs, on_sync_status, .. })?;   // Go: RegisterRaftService + raft.New
// the node starts and stops it as a `quorum_node::Lifecycle` (Go: Start / Stop)
```

`register_raft_service` derives the raft id (`--raftjoinexisting`, else the 1-based position
of the local enode in static-nodes.json, Go's `Fatalf` texts as the `Err`), builds the minter
and the `ProtocolManager`, registers the `raft` API (`api.rs`) and the lifecycle. The p2p server
(`ServerP2p`) and the downloader (`DownloaderSyncer`, `BoundedFullSync` through a tokio
`Handle` and a std channel) are reached through the `P2pControl` / `ChainSyncer` traits of
`handler.rs`, so the handler is also tested with plain stand-ins. `tests/bin/raft_member.rs`
is a complete example of the wiring (a node with the p2p server, the eth `Handler` in raft
mode and the service) and is the Rust member of the mixed-cluster tests.

Deliberate differences from Go: `addPeer` records the peer before it asks the p2p server to
dial it and does not hold the handler lock across those calls (Go's `addPeer`, handler.go:795,
holds `pm.mu` through `p2pServer.AddPeer` and `transport.AddPeer`); the `raft_cluster` peers are
listed in raft id order (Go ranges over a map); `syncBlockchainUntil` without peers sleeps instead of spinning.

## 6. Go behaviours the mixed tests had to account for

* A Go member now and then did not answer RPC at start in the mixed tests (once in about 70
  member starts, with three clusters running at a time). The harness probes each started Go
  member, dumps the goroutine stacks with SIGQUIT when it hangs (kept under
  `QUORUM_HANG_DUMP_DIR`), restarts it, counts it, and every test asserts a count of 0 (a Go-only
  control: `QUORUM_CLUSTER_ALL_GO=1`, which only reports the rate). The cause is not
  established. A candidate from the source is the recursive read lock in Go's `NodeInfo()`
  (handler.go:192, then `isVerifierNode` -> `isVerifier` takes `pm.mu.RLock` again at about
  handler.go:767): a writer waiting between the two RLocks (`addPeer` 796, `handleRoleChange`
  700) would block `pm.mu` for good. `go_only_raft_role_hammer` (about 190,000 `raft_role`
  calls on Go-only clusters with leader kills) did not reproduce it, so it stays a candidate.
  The Rust `node_info` releases the lock before it calls `is_verifier_node`.
* A learner process that starts before the voters have applied its ConfChange makes its
  start-up static dials while the voters still refuse it; the refused dials sit in the dial
  history for `inboundThrottleTime + 5 s` = 35 s in Go and in Rust alike, and the learner
  spins in `syncBlockchainUntil` ("peer is unknown or unhealthy") until they expire. The
  `stall_voters_only_*` and `learner_*_started_before_it_is_added` tests reproduce it with a Go
  and with a Rust learner and show the same 35 s. Promoting such a learner at once and killing
  the leader leaves the cluster without a quorum for as long (interop row I-RAFT under a stall).
