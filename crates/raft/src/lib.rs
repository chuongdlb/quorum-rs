//! Port of GoQuorum `raft` and the etcd packages it builds on. See `DESIGN.md`.
//!
//! # Wiring `--raft` (what `bin/geth` has to do)
//!
//! Go: `cmd/utils.RegisterRaftService(stack, ctx, nodeCfg, ethService)` after the Ethereum
//! service is registered, with the eth handler in raft mode (`HandlerConfig::raft_mode`, no
//! mined-block loop, transactions accepted at once). The Rust counterpart:
//!
//! ```ignore
//! use quorum_raft::service::{register_raft_service, RaftFlags, RaftServiceConfig};
//!
//! let flags = RaftFlags {
//!     block_time_millis,           // --raftblocktime (default 50)
//!     join_existing_id,            // --raftjoinexisting N (0 when not given)
//!     use_dns,                     // --raftdnsenable
//!     raft_port,                   // --raftport (default 50400)
//!     raft_log_dir,                // --raftlogdir, else the datadir
//! };
//! let service = register_raft_service(
//!     &stack,                      // Arc<quorum_node::Node>; not yet started
//!     &flags,
//!     static_nodes,                // node config StaticNodes(): Vec<quorum_p2p::enode::Node>
//!     RaftServiceConfig {
//!         // overwritten by register_raft_service from the flags: raft_id, raft_port,
//!         // join_existing, block_time, use_dns, raft_log_dir, start_peers
//!         raft_id: 0, raft_port: 0, join_existing: false, block_time: Duration::ZERO,
//!         use_dns: false, raft_log_dir: PathBuf::new(), start_peers: vec![],
//!         blockchain,              // Arc<BlockChain> of the Ethereum service
//!         tx_pool,                 // Arc<TxPool>
//!         downloader,              // Arc<quorum_eth::downloader::Downloader>
//!         etherbase,               // e.Etherbase(), the zero address when none
//!         calc_gas_limit,          // Arc<dyn Fn(&Block) -> u64 + Send + Sync>: Quorum's
//!                                  // CalcGasLimit with the miner gas floor and ceiling
//!         pending_logs,            // Option<Arc<Feed<Vec<Log>>>>: ConsensusServicePendingLogsFeed
//!         on_sync_status,          // Option<Arc<dyn Fn() + Send + Sync>>: permission SetSyncStatus
//!     },
//! )?;                              // Err(text) = what Go prints with Fatalf
//! ```
//!
//! `register_raft_service` derives the raft id like Go (`--raftjoinexisting`, else the 1-based
//! position of the local enode in static-nodes.json; the error texts are Go's `Fatalf` ones),
//! builds the minter and the `ProtocolManager`, registers the `raft` RPC API
//! (`raft_role`, `raft_leader`, `raft_cluster`, `raft_addPeer`, `raft_addLearner`,
//! `raft_promoteToPeer`, `raft_removePeer`, `raft_getRaftId`) and registers the service as a
//! `quorum_node::Lifecycle`. The node then starts and stops it with the other lifecycles:
//!
//! * `Lifecycle::start`: `ProtocolManager::start` (replays the WAL and snapshots, binds the
//!   rafthttp listener on `0.0.0.0:<raftport>`, starts the event loop, the proposal server, the
//!   role handler and the mined-block forwarder). `Err` when the raft port cannot be bound or
//!   the raft state cannot be opened.
//! * `Lifecycle::stop`: stops the blockchain (as Go), then the protocol manager (releases the
//!   WAL lock and closes `quorum-raft-state`) and the minter. The chain database is closed by the
//!   Ethereum service.
//!
//! Files: `<raftlogdir>/raft-wal`, `raft-snap` and `quorum-raft-state` (the Go layout).
//!
//! Hooks and events:
//! * `calc_gas_limit` and `pending_logs` come from the Ethereum service (Go `e.CalcGasLimit`,
//!   `e.ConsensusServicePendingLogsFeed()`); the pending-logs feed is optional.
//! * `on_sync_status` is Go's `core.SetSyncStatus` (permission): it is called when the node
//!   finds itself caught up with the head of a raft snapshot. It is a closure here; on the eth
//!   side it is `HandlerConfig::sync_status_hook`.
//! * Mined blocks: the minter owns a `Feed<NewMinedBlockEvent>`
//!   (`RaftService::minter().subscribe_mined_blocks()`); the raft forwarder is its subscriber.
//!   Nothing else needs to subscribe: in raft mode the eth handler has no mined-block loop (Go
//!   posts the event to the node's event mux, where only that loop listens, and it is disabled).
//! * The p2p server gets `SetCheckPeerInRaft` (peers not in the raft cluster are refused) and
//!   `AddPeer`/`RemovePeer` as the raft membership changes; the downloader is used with
//!   `BoundedFullSync` to catch up to a snapshot's head block.

pub mod address;
pub mod api;
pub mod crc32c;
pub mod fileutil;
pub mod pb;
pub mod raft;
pub mod handler;
pub mod minter;
pub mod rafthttp;
pub mod service;
pub mod speculative_chain;
pub mod snap;
pub mod state;
pub mod wal;
