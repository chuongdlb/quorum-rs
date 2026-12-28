//! Port of `raft/handler.go`, `raft/snapshot.go`, `raft/wal.go`, `raft/persistence.go` and the
//! parts of `raft/peer.go` the handler uses: the raft `ProtocolManager`.
//!
//! The manager owns the etcd raft node, its WAL, snapshots and in-memory storage, the rafthttp
//! transport and the cluster membership (raft id -> address, p2p node), applies committed
//! blocks to the blockchain and proposes locally minted blocks and membership changes.
//!
//! Threads replace goroutines: the event loop (ticks, `Ready` handling), the local proposal
//! server, the role-change handler, the mined-block forwarder and the rafthttp accept loop.

use crate::address::{go_ip_string, parse_ip, Address, SnapshotPayload};
use crate::minter::{InvalidRaftOrdering, Minter};
use crate::pb::{ConfChange, ConfChangeType, ConfState, Entry, EntryType, Message, Snapshot, WalSnapshot};
use crate::raft::core::Config as RaftConfig;
use crate::raft::node::{restart_node, start_node, Context, Node as RaftNode, Peer as RaftPeer, Role, SnapshotStatus};
use crate::raft::{MemoryStorage, RaftError, Storage};
use crate::rafthttp::{RaftHandler, ServerHandle, Transport};
use crate::snap::{is_empty_snap, SnapError, Snapshotter};
use crate::state::RaftState;
use crate::wal::{self, Wal};
use quorum_common::Hash;
use quorum_core::blockchain::BlockChain;
use quorum_core::error::Error as CoreError;
use quorum_core::events::NewMinedBlockEvent;
use quorum_core::feed::Subscription;
use quorum_p2p::enode::{self, Node as EnodeNode};
use quorum_p2p::server::CheckPeerInRaft;
use quorum_types::Block;
use std::collections::{HashMap, HashSet};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// `minterRole`
pub const MINTER_ROLE: i32 = Role::Leader as i32;
/// Raft's ticker interval
pub const TICKER_MS: u64 = 100;
/// Snapshot after this many raft messages
pub const SNAPSHOT_PERIOD: u64 = 250;
/// `ClusterID: 0x1000`
pub const CLUSTER_ID: u64 = 0x1000;
pub const CHAIN_EXTENSION_MESSAGE: &str = "Successfully extended chain";

/// The p2p server operations the handler needs (`*p2p.Server`). `add_peer` and `remove_peer`
/// are fire-and-forget (Go's are channel sends).
pub trait P2pControl: Send + Sync + 'static {
    fn add_peer(&self, node: EnodeNode);
    fn remove_peer(&self, node: &EnodeNode);
    fn set_check_peer_in_raft(&self, f: CheckPeerInRaft);
    /// `enode.MustParse(server.NodeInfo().Enode)`
    fn local_node(&self) -> EnodeNode;
}

/// `downloader.Synchronise(peerID, hash, big.NewInt(0), downloader.BoundedFullSync)`; blocks.
pub trait ChainSyncer: Send + Sync + 'static {
    fn synchronise(&self, peer_id: &str, hash: Hash) -> Result<(), String>;
}

pub struct ProtocolManagerConfig {
    pub raft_id: u16,
    pub raft_port: u16,
    /// Whether to join an existing cluster when a WAL doesn't already exist
    pub join_existing: bool,
    pub bootstrap_nodes: Vec<EnodeNode>,
    pub raft_log_dir: PathBuf,
    pub use_dns: bool,
    /// `core.SetSyncStatus` (permission): called when the node is synced with the chain head
    pub on_sync_status: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// A peer that we're connected to via both raft's http transport, and ethereum p2p
#[derive(Clone)]
pub struct Peer {
    pub address: Address,
    pub p2p_node: EnodeNode,
}

/// Local and remote peer state, protected by `mu` vs concurrent access via the API.
struct State {
    address: Option<Address>,
    /// Role: minter or verifier
    role: i32,
    /// The index of the last-applied raft entry
    applied_index: u64,
    /// The index of the latest snapshot.
    snapshot_index: u64,
    leader: u16,
    peers: HashMap<u16, Peer>,
    /// *Permanently removed* peers
    removed_peers: HashSet<u16>,
    conf_state: ConfState,
    stopped: bool,
}

/// `RaftNodeInfo`
#[derive(Clone, Debug)]
pub struct RaftNodeInfo {
    pub cluster_size: usize,
    pub role: String,
    pub address: Option<Address>,
    pub peer_addresses: Vec<Address>,
    pub removed_peer_ids: Vec<u16>,
    pub applied_index: u64,
    pub snapshot_index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PmError {
    NoLeaderElected,
    Msg(String),
}

impl std::fmt::Display for PmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PmError::NoLeaderElected => write!(f, "no leader is currently elected"),
            PmError::Msg(m) => write!(f, "{}", m),
        }
    }
}

impl std::error::Error for PmError {}

fn err<T>(m: impl Into<String>) -> Result<T, PmError> {
    Err(PmError::Msg(m.into()))
}

/// `fatalf`: a message on stdout and stderr, then exit 1.
pub fn fatalf(msg: String) -> ! {
    println!("Fatal: {}", msg);
    eprintln!("Fatal: {}", msg);
    std::process::exit(1);
}

pub struct ProtocolManager {
    // Static configuration
    join_existing: bool,
    bootstrap_nodes: Vec<EnodeNode>,
    raft_id: u16,
    raft_port: u16,
    use_dns: bool,
    on_sync_status: Option<Arc<dyn Fn() + Send + Sync>>,

    mu: RwLock<State>,
    /// `quitSync`
    quit: AtomicBool,

    // P2P transport
    p2p: Arc<dyn P2pControl>,
    syncer: Arc<dyn ChainSyncer>,

    // Blockchain services
    blockchain: Arc<BlockChain>,
    minter: Arc<Minter>,

    // Blockchain events
    mined_sub: Mutex<Option<Subscription<NewMinedBlockEvent>>>,

    // Raft proposal events
    block_proposal_tx: SyncSender<Arc<Block>>,
    block_proposal_rx: Mutex<Option<Receiver<Arc<Block>>>>,
    conf_change_tx: SyncSender<ConfChange>,
    conf_change_rx: Mutex<Option<Receiver<ConfChange>>>,

    // Raft transport
    unsafe_raw_node: Mutex<Option<Arc<RaftNode>>>,
    node_cv: Condvar,
    transport: Mutex<Option<Transport>>,
    http: Mutex<Option<ServerHandle>>,

    // Raft snapshotting
    snapshotter: Snapshotter,
    snapdir: PathBuf,

    // Raft write-ahead log
    waldir: PathBuf,
    wal: Mutex<Option<Wal>>,

    // Storage
    /// Persistent storage for last-applied raft index
    quorum_raft_db: Mutex<Option<RaftState>>,
    /// Volatile raft storage
    raft_storage: MemoryStorage,

    threads: Mutex<Vec<JoinHandle<()>>>,
    event_loop_thread: Mutex<Option<thread::ThreadId>>,
}

impl ProtocolManager {
    /// `NewProtocolManager`
    pub fn new(cfg: ProtocolManagerConfig, blockchain: Arc<BlockChain>, minter: Arc<Minter>, syncer: Arc<dyn ChainSyncer>, p2p: Arc<dyn P2pControl>) -> Result<Arc<ProtocolManager>, String> {
        let waldir = cfg.raft_log_dir.join("raft-wal");
        let snapdir = cfg.raft_log_dir.join("raft-snap");
        let quorum_raft_db_loc = cfg.raft_log_dir.join("quorum-raft-state");

        let (block_proposal_tx, block_proposal_rx) = sync_channel::<Arc<Block>>(10);
        let (conf_change_tx, conf_change_rx) = sync_channel::<ConfChange>(0);

        let db = RaftState::open(&quorum_raft_db_loc).map_err(|e| e.to_string())?;

        Ok(Arc::new(ProtocolManager {
            join_existing: cfg.join_existing,
            bootstrap_nodes: cfg.bootstrap_nodes,
            raft_id: cfg.raft_id,
            raft_port: cfg.raft_port,
            use_dns: cfg.use_dns,
            on_sync_status: cfg.on_sync_status,
            mu: RwLock::new(State {
                address: None,
                role: 0,
                applied_index: 0,
                snapshot_index: 0,
                leader: crate::raft::core::NONE as u16,
                peers: HashMap::new(),
                removed_peers: HashSet::new(),
                conf_state: ConfState::default(),
                stopped: false,
            }),
            quit: AtomicBool::new(false),
            p2p,
            syncer,
            blockchain,
            minter,
            mined_sub: Mutex::new(None),
            block_proposal_tx,
            block_proposal_rx: Mutex::new(Some(block_proposal_rx)),
            conf_change_tx,
            conf_change_rx: Mutex::new(Some(conf_change_rx)),
            unsafe_raw_node: Mutex::new(None),
            node_cv: Condvar::new(),
            transport: Mutex::new(None),
            http: Mutex::new(None),
            snapshotter: Snapshotter::new(&snapdir),
            snapdir,
            waldir,
            wal: Mutex::new(None),
            quorum_raft_db: Mutex::new(Some(db)),
            raft_storage: MemoryStorage::new(),
            threads: Mutex::new(Vec::new()),
            event_loop_thread: Mutex::new(None),
        }))
    }

    pub fn raft_id(&self) -> u16 {
        self.raft_id
    }

    // -----------------------------------------------------------------------------------------
    // lifecycle

    /// `Start`
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        log::info!("starting raft protocol handler");

        let (rx, sub) = self.minter.subscribe_mined_blocks();
        *self.mined_sub.lock().unwrap() = Some(sub);
        self.start_raft()?;
        // update raft peers info to p2p server
        let pm = Arc::downgrade(self);
        self.p2p.set_check_peer_in_raft(Arc::new(move |n: &EnodeNode| pm.upgrade().map_or(false, |pm| pm.peer_exist(n))));
        let pm = self.clone();
        self.spawn("raft-mined-broadcast", move || pm.mined_broadcast_loop(rx));
        Ok(())
    }

    fn spawn(self: &Arc<Self>, name: &str, f: impl FnOnce() + Send + 'static) {
        let h = thread::Builder::new().name(name.into()).spawn(f).unwrap();
        self.threads.lock().unwrap().push(h);
    }

    /// `Stop`. Safe to call from any thread, including the manager's own (the event loop stops
    /// the manager when the local node is removed from the cluster); it never joins the caller.
    pub fn stop(&self) {
        {
            let mut st = self.mu.write().unwrap();
            if st.stopped {
                return;
            }
            st.stopped = true;
        }
        log::info!("stopping raft protocol handler...");

        let peers: Vec<(u16, Peer)> = self.mu.read().unwrap().peers.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (raft_id, peer) in &peers {
            self.disconnect_from_peer(*raft_id, peer);
        }

        if let Some(s) = self.mined_sub.lock().unwrap().take() {
            s.unsubscribe();
        }

        if let Some(t) = self.transport.lock().unwrap().take() {
            t.stop();
        }

        if let Some(h) = self.http.lock().unwrap().take() {
            h.stop();
        }
        self.quit.store(true, Ordering::SeqCst);
        self.node_cv.notify_all();

        if let Some(n) = self.unsafe_raw_node.lock().unwrap().clone() {
            n.stop();
        }

        // end the threads (never the calling one) before the databases they use are closed
        let me = thread::current().id();
        let ts: Vec<JoinHandle<()>> = self.threads.lock().unwrap().drain(..).collect();
        for t in ts {
            if t.thread().id() != me {
                let _ = t.join();
            }
        }
        let on_event_loop = *self.event_loop_thread.lock().unwrap() == Some(me);
        if !on_event_loop {
            // the event loop closes the WAL and the applied-index database when it exits; when
            // it never ran, do it here
            self.close_storage();
        }

        self.minter.shutdown();
        log::info!("raft protocol handler stopped");
    }

    /// Closes the applied-index database and the WAL (idempotent).
    fn close_storage(&self) {
        if let Some(mut w) = self.wal.lock().unwrap().take() {
            let _ = w.close();
        }
        if let Some(db) = self.quorum_raft_db.lock().unwrap().take() {
            let _ = db.close();
        }
    }

    /// `NodeInfo`
    pub fn node_info(&self) -> RaftNodeInfo {
        let (role, address, peers, removed, applied, snap) = {
            let st = self.mu.read().unwrap();
            let r = st.role;
            (r, st.address.clone(), st.peers.values().map(|p| p.address.clone()).collect::<Vec<_>>(), st.removed_peers.iter().copied().collect::<Vec<_>>(), st.applied_index, st.snapshot_index)
        };
        let role_description = if role == MINTER_ROLE {
            "minter"
        } else if self.is_verifier_node() {
            "verifier"
        } else if self.is_learner_node() {
            "learner"
        } else {
            ""
        };
        let mut removed = removed;
        removed.sort_unstable();
        // (Go ranges over a map; a stable order is the one deviation)
        let mut peers = peers;
        peers.sort_by_key(|a| a.raft_id);
        RaftNodeInfo { cluster_size: peers.len() + 1, role: role_description.to_string(), address, peer_addresses: peers, removed_peer_ids: removed, applied_index: applied, snapshot_index: snap }
    }

    /// `rawNode`: Go polls until `unsafeRawNode` is set (raft calls `Process` before
    /// `StartNode` has returned in rare cases).
    fn raw_node(&self) -> Result<Arc<RaftNode>, RaftError> {
        let mut g = self.unsafe_raw_node.lock().unwrap();
        loop {
            if let Some(n) = g.as_ref() {
                return Ok(n.clone());
            }
            if self.quit.load(Ordering::SeqCst) {
                return Err(RaftError::Stopped);
            }
            g = self.node_cv.wait_timeout(g, Duration::from_millis(100)).unwrap().0;
        }
    }

    fn set_raw_node(&self, n: RaftNode) {
        *self.unsafe_raw_node.lock().unwrap() = Some(Arc::new(n));
        self.node_cv.notify_all();
    }

    fn next_raft_id(&self) -> u16 {
        let st = self.mu.read().unwrap();
        let mut max_id = self.raft_id;
        for peer_id in st.peers.keys() {
            if max_id < *peer_id {
                max_id = *peer_id;
            }
        }
        for removed_id in &st.removed_peers {
            if max_id < *removed_id {
                max_id = *removed_id;
            }
        }
        max_id.wrapping_add(1)
    }

    /// `IsIDRemoved(raftId)` of the local node.
    pub fn is_id_removed_local(&self) -> bool {
        self.is_raft_id_removed(self.raft_id)
    }

    pub fn is_raft_id_removed(&self, id: u16) -> bool {
        self.mu.read().unwrap().removed_peers.contains(&id)
    }

    fn is_raft_id_used(&self, raft_id: u16) -> bool {
        if self.raft_id == raft_id || self.is_raft_id_removed(raft_id) {
            return true;
        }
        self.mu.read().unwrap().peers.contains_key(&raft_id)
    }

    fn is_node_already_in_cluster(&self, node: &EnodeNode) -> Result<(), PmError> {
        let st = self.mu.read().unwrap();
        let this_enode = self.p2p.local_node();
        if this_enode.enode_id() == node.enode_id() {
            return err(format!("enode is this enode (self): node with this enode has already been added to the cluster: {}", node.id()));
        }
        for peer in st.peers.values() {
            let peer_raft_id = peer.address.raft_id;
            let peer_node = &peer.p2p_node;
            if peer_node.id() == node.id() {
                return err(format!("node with this enode has already been added to the cluster: {}", node.id()));
            }
            // Go compares `peerNode.IP().Equal(node.IP())`, which resolves hostname peers on
            // both sides (several peers can share a resolved IP; an unresolvable name has no
            // IP and never clashes). The explicit lookup happens here and in `newAddress`,
            // not in `Node::ip()` (KNOWN-ISSUES.md #2).
            let peer_ip = peer_node.resolve_ip();
            let node_ip = node.resolve_ip();
            if ip_equal(peer_ip, node_ip) {
                if peer_node.tcp() == node.tcp() {
                    return err(format!(
                        "existing node {} with raft ID {} is already using eth p2p at {}:{}",
                        peer_node.id(),
                        peer_raft_id,
                        ip_str(node_ip),
                        node.tcp()
                    ));
                } else if peer.address.raft_port == node.raft_port() {
                    return err(format!(
                        "existing node {} with raft ID {} is already using raft at {}:{}",
                        peer_node.id(),
                        peer_raft_id,
                        ip_str(node_ip),
                        node.raft_port()
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn peer_exist(&self, node: &EnodeNode) -> bool {
        let st = self.mu.read().unwrap();
        st.peers.values().any(|p| node.id() == p.p2p_node.id())
    }

    /// `ProposeNewPeer`
    pub fn propose_new_peer(&self, enode_url: &str, is_learner: bool) -> Result<u16, PmError> {
        if self.is_learner_node() {
            return err("learner node can't add peer or learner");
        }
        let node = enode::parse_v4(enode_url).map_err(|e| PmError::Msg(e.to_string()))?;

        if !self.use_dns {
            // hostname is not allowed if DNS is not enabled
            if !node.host().is_empty() {
                return err("raft must enable dns to use hostname");
            }
            let len = match node.ip() {
                Some(std::net::IpAddr::V4(_)) => 4,
                Some(std::net::IpAddr::V6(_)) => 16,
                None => 0,
            };
            if len != 4 {
                return err(format!("expected IPv4 address (with length 4), but got IP of length {}", len));
            }
        }

        if !node.has_raft_port() {
            return err(format!("enodeId is missing raftport querystring parameter: {}", enode_url));
        }

        self.is_node_already_in_cluster(&node)?;

        let raft_id = self.next_raft_id();
        let address = new_address(raft_id, node.raft_port(), &node, self.use_dns);

        let typ = if is_learner { ConfChangeType::ConfChangeAddLearnerNode } else { ConfChangeType::ConfChangeAddNode };
        let cc = ConfChange { typ, node_id: raft_id as u64, context: Some(address.to_bytes()), ..Default::default() };
        self.conf_change_tx.send(cc).map_err(|_| PmError::Msg("raft handler stopped".into()))?;
        Ok(raft_id)
    }

    /// `ProposePeerRemoval`
    pub fn propose_peer_removal(&self, raft_id: u16) -> Result<(), PmError> {
        if self.is_learner_node() && raft_id != self.raft_id {
            return err("learner node can't remove other peer");
        }
        let cc = ConfChange { typ: ConfChangeType::ConfChangeRemoveNode, node_id: raft_id as u64, ..Default::default() };
        self.conf_change_tx.send(cc).map_err(|_| PmError::Msg("raft handler stopped".into()))?;
        Ok(())
    }

    /// `PromoteToPeer`
    pub fn promote_to_peer(&self, raft_id: u16) -> Result<bool, PmError> {
        if self.is_learner_node() {
            return err("learner node can't promote to peer");
        }
        if !self.is_learner(raft_id) {
            return err(format!("{} is not a learner. only learner can be promoted to peer", raft_id));
        }
        let cc = ConfChange { typ: ConfChangeType::ConfChangeAddNode, node_id: raft_id as u64, ..Default::default() };
        self.conf_change_tx.send(cc).map_err(|_| PmError::Msg("raft handler stopped".into()))?;
        Ok(true)
    }

    /// `WriteMsg` (the `p2p.MsgWriter` interface): proposes the payload to raft
    pub fn write_msg(&self, payload: Vec<u8>) -> Result<(), RaftError> {
        self.raw_node()?.propose(&Context::background(), payload)
    }

    // -----------------------------------------------------------------------------------------
    // startRaft

    fn start_raft(self: &Arc<Self>) -> Result<(), String> {
        if !self.snapdir.exists() {
            std::fs::create_dir(&self.snapdir).map_err(|e| format!("cannot create dir for snapshot ({})", e))?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.snapdir, std::fs::Permissions::from_mode(0o750));
        }
        let wal_existed = wal::exist(&self.waldir);
        let mut last_applied_index = self.load_applied_index();

        let transport = Transport::new(self.raft_id as u64, CLUSTER_ID, self.clone());
        *self.transport.lock().unwrap() = Some(transport.clone());

        // We load the snapshot to connect to prev peers before replaying the WAL, which
        // typically goes further into the future than the snapshot.
        let mut maybe_raft_snapshot: Option<Snapshot> = None;
        if wal_existed {
            maybe_raft_snapshot = self.load_snapshot(); // re-establishes peer connections
        }

        let entries = self.replay_wal(maybe_raft_snapshot.as_ref());

        if wal_existed {
            // If we shutdown but didn't manage to flush the state to disk, then it will be the case
            // that we will only sync up to the snapshot. In this case, we can replay the raft
            // entries that we have in saved to replay the blocks back into our chain. We output
            // errors but cannot do much if one occurs, since we can't fork to a different chain
            // and all other nodes in the network have confirmed these blocks
            if maybe_raft_snapshot.is_some() {
                let current_chain_head = self.blockchain.current_block().number_u64();
                let mut empty_entries: Vec<usize> = Vec::new();
                for (idx, entry) in entries.iter().enumerate() {
                    if entry.typ == EntryType::EntryNormal {
                        let data = entry.data.clone().unwrap_or_default();
                        if data.is_empty() {
                            empty_entries.push(idx);
                            continue;
                        }
                        let block: Block = match quorum_rlp::decode(&data) {
                            Ok(b) => b,
                            Err(e) => {
                                log::error!("error decoding block:  err={}", e);
                                continue;
                            }
                        };
                        if let Some(this_block_head) = self.blockchain.get_block_by_hash(&block.hash()) {
                            // check if the block is already existing in the local chain and the
                            // block number is greater than current chain head
                            if this_block_head.number_u64() > current_chain_head {
                                // insert the block only if its already seen
                                let blocks = vec![Arc::new(block.clone())];
                                if let (_, Err(e)) = self.blockchain.insert_chain(&blocks) {
                                    log::error!("error inserting the block into the chain number={} hash={:x} err={}", block.number_u64(), block.hash(), e);
                                }
                            }
                        }
                    }
                }
                if !empty_entries.is_empty() {
                    log::warn!("empty wal entries index={:?}", empty_entries);
                }
            }

            let (hard_state, _) = match self.raft_storage.initial_state() {
                Ok(x) => x,
                Err(e) => panic!("failed to read initial state from raft while restarting: {}", e),
            };
            let last_persisted_committed_index = hard_state.commit;
            if last_persisted_committed_index < last_applied_index {
                log::info!("rolling back applied index to last-durably-committed last applied index={} last persisted index={}", last_applied_index, last_persisted_committed_index);

                // Roll back our applied index. See the logic and explanation around the single
                // call to `pm.applyNewChainHead` for more context.
                last_applied_index = last_persisted_committed_index;
            }

            // fix raft applied index out of range
            let first_index = match self.raft_storage.first_index() {
                Ok(i) => i,
                Err(e) => panic!("failed to read last persisted applied index from raft while restarting: {}", e),
            };
            let last_persisted_applied_index = first_index - 1;
            if last_persisted_applied_index > last_applied_index {
                log::debug!("set lastAppliedIndex to lastPersistedAppliedIndex last persisted applied index={}", last_persisted_applied_index);

                last_applied_index = last_persisted_applied_index;
                self.advance_applied_index(last_applied_index);
            }
        }

        // NOTE: cockroach sets this to false for now until they've "worked out the bugs"
        let enable_pre_vote = true;

        let mut raft_config = RaftConfig::new(self.raft_id as u64, 10, 1, Arc::new(self.raft_storage.clone()));
        raft_config.applied = last_applied_index;
        raft_config.election_tick = 10; // NOTE: cockroach sets this to 15
        raft_config.heartbeat_tick = 1; // NOTE: cockroach sets this to 5
        // NOTE, from cockroach: "PreVote and CheckQuorum are two ways of achieving the same thing.
        // PreVote is more compatible with quiesced ranges, so we want to switch to it once we've
        // worked out the bugs." (Go leaves `PreVote` unset, CheckQuorum is `!enablePreVote`.)
        raft_config.check_quorum = !enable_pre_vote;
        // MaxSizePerMsg controls how many Raft log entries the leader will send to followers in a
        // single MsgApp.
        raft_config.max_size_per_msg = 4096; // NOTE: in cockroachdb this is 16*1024
        // MaxInflightMsgs controls how many in-flight messages Raft will send to a follower
        // without hearing a response.
        raft_config.max_inflight_msgs = 256; // NOTE: in cockroachdb this is 4

        log::info!("startRaft raft ID={}", raft_config.id);

        if wal_existed {
            log::info!("remounting an existing raft log; connecting to peers.");
            self.set_raw_node(restart_node(&raft_config));
        } else if self.join_existing {
            log::info!("newly joining an existing cluster; waiting for connections.");
            self.set_raw_node(start_node(&raft_config, &[]));
        } else {
            let num_peers = self.bootstrap_nodes.len();
            if num_peers == 0 {
                panic!("exiting due to empty raft peers list");
            }
            log::info!("starting a new raft log initial cluster size of={}", num_peers);

            let (raft_peers, peer_addresses, local_address) = self.make_initial_raft_peers();

            self.set_local_address(local_address.expect("the local raft id is not among the bootstrap nodes"));

            // We add all peers up-front even though we will see a ConfChangeAddNode for each
            // shortly. This is because raft's ConfState will contain all of these nodes before we
            // see these log entries, and we always want our snapshots to have all addresses for
            // each of the nodes in the ConfState.
            for peer_address in peer_addresses {
                self.add_peer(peer_address);
            }
            self.set_raw_node(start_node(&raft_config, &raft_peers));
        }
        log::info!("raft node started");

        // serveRaft
        let listener = TcpListener::bind(("0.0.0.0", self.raft_port)).map_err(|e| format!("Failed to listen rafthttp ({})", e))?;
        let handle = transport.serve(listener).map_err(|e| format!("Failed to serve rafthttp ({})", e))?;
        *self.http.lock().unwrap() = Some(handle);

        let pm = self.clone();
        self.spawn("raft-local-proposals", move || pm.serve_local_proposals());
        let pm = self.clone();
        self.spawn("raft-event-loop", move || pm.event_loop());
        let pm = self.clone();
        let roles = self.raw_node().map_err(|e| e.to_string())?.role_chan();
        self.spawn("raft-role", move || pm.handle_role_change(roles));
        Ok(())
    }

    fn set_local_address(&self, addr: Address) {
        let url = self.raft_url(&addr);
        self.mu.write().unwrap().address = Some(addr);
        // By setting `URLs` on the raft transport, we advertise our URL (in an HTTP header) to any
        // recipient. This is necessary for a newcomer to the cluster to be able to accept a
        // snapshot from us to bootstrap them.
        if let Some(t) = self.transport.lock().unwrap().as_ref() {
            t.set_urls(vec![url]);
        }
    }

    fn is_learner(&self, rid: u16) -> bool {
        self.mu.read().unwrap().conf_state.learners.iter().any(|n| *n as u16 == rid)
    }

    pub fn is_learner_node(&self) -> bool {
        self.is_learner(self.raft_id)
    }

    pub fn is_verifier_node(&self) -> bool {
        self.is_verifier(self.raft_id)
    }

    pub fn is_verifier(&self, rid: u16) -> bool {
        self.mu.read().unwrap().conf_state.nodes.iter().any(|n| *n as u16 == rid)
    }

    pub fn is_learner_id(&self, rid: u16) -> bool {
        self.is_learner(rid)
    }

    fn handle_role_change(self: Arc<Self>, role_c: crate::raft::node::RoleChan) {
        loop {
            if self.quit.load(Ordering::SeqCst) {
                return;
            }
            let role = match role_c.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => r,
                Err(true) => continue,
                Err(false) => return,
            };
            let int_role = role as i32;
            if int_role == MINTER_ROLE {
                quorum_log::emit_checkpoint(quorum_log::BECAME_MINTER, vec![]);
                self.minter.start();
            } else {
                // verifier
                if self.is_verifier_node() {
                    quorum_log::emit_checkpoint(quorum_log::BECAME_VERIFIER, vec![]);
                } else {
                    quorum_log::emit_checkpoint(quorum_log::BECAME_LEARNER, vec![]);
                }
                self.minter.stop();
            }
            self.mu.write().unwrap().role = int_role;
        }
    }

    fn mined_broadcast_loop(self: Arc<Self>, rx: Receiver<NewMinedBlockEvent>) {
        // (the subscription is dropped by `stop`, which closes the channel)
        while let Ok(ev) = rx.recv() {
            loop {
                match self.block_proposal_tx.send_timeout_compat(ev.block.clone(), &self.quit) {
                    SendResult::Sent => break,
                    SendResult::Quit => return,
                }
            }
        }
    }

    /// Serve two channels to handle new blocks and raft configuration changes originating locally.
    fn serve_local_proposals(self: Arc<Self>) {
        // TODO: does it matter that this will restart from 0 whenever we restart a cluster?
        let mut conf_change_count: u64 = 0;
        let block_rx = self.block_proposal_rx.lock().unwrap().take().expect("proposal channel");
        let cc_rx = self.conf_change_rx.lock().unwrap().take().expect("conf change channel");
        loop {
            if self.quit.load(Ordering::SeqCst) {
                return;
            }
            match block_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(block) => {
                    let buffer = quorum_rlp::encode(&*block);
                    // blocks until accepted by the raft state machine
                    match self.raw_node() {
                        Ok(n) => {
                            let _ = n.propose(&Context::background(), buffer);
                        }
                        Err(_) => return,
                    }
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    log::info!("error: read from blockProposalC failed");
                    return;
                }
            }
            match cc_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(mut cc) => {
                    conf_change_count += 1;
                    cc.id = conf_change_count;
                    match self.raw_node() {
                        Ok(n) => {
                            let _ = n.propose_conf_change(&Context::background(), &cc);
                        }
                        Err(_) => return,
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    log::info!("error: read from confChangeProposalC failed");
                    return;
                }
            }
        }
    }

    fn entries_to_apply(&self, all_entries: &[Entry]) -> Vec<Entry> {
        if all_entries.is_empty() {
            return Vec::new();
        }
        let first = all_entries[0].index;
        let last_applied = self.mu.read().unwrap().applied_index;

        if first > last_applied + 1 {
            fatalf(format!("first index of committed entry[{}] should <= appliedIndex[{}] + 1", first, last_applied));
        }

        let first_to_apply = (last_applied + 1 - first) as usize;
        if first_to_apply < all_entries.len() {
            all_entries[first_to_apply..].to_vec()
        } else {
            Vec::new()
        }
    }

    /// `raftUrl`
    pub fn raft_url(&self, address: &Address) -> String {
        match parse_ip(&address.hostname) {
            Some(ip) => {
                let is_v4 = ip[..10].iter().all(|b| *b == 0) && ip[10] == 0xff && ip[11] == 0xff;
                if is_v4 {
                    // this is an IPv4 address
                    format!("http://{}.{}.{}.{}:{}", ip[12], ip[13], ip[14], ip[15], address.raft_port)
                } else {
                    // this is an IPv6 address
                    format!("http://[{}]:{}", go_ip_string(&ip), address.raft_port)
                }
            }
            None => format!("http://{}:{}", address.hostname_str(), address.raft_port),
        }
    }

    fn add_peer(&self, address: Address) {
        let raft_id = address.raft_id;

        // Quorum - RAFT - derive pubkey from nodeId
        let node_hex: String = address.node_id.iter().map(|b| format!("{:02x}", b)).collect();
        let pub_key = match enode::hex_pubkey(&node_hex) {
            Ok(k) => k,
            Err(e) => {
                log::error!("error decoding pub key from enodeId enodeId={} err={}", node_hex, e);
                panic!("{}", e);
            }
        };

        let p2p_node = enode::new_v4_hostname(&pub_key, &address.hostname_str(), address.p2p_port, 0, address.raft_port);
        let url = self.raft_url(&address);
        // Go holds `pm.mu` while it asks the p2p server to dial the node and the raft transport
        // to start the peer. Here the peer is recorded first and the requests are made without the
        // lock, so a handshake that consults `peerExist` meanwhile finds the peer and no call out
        // runs under the lock (the visible effect is the same).
        self.mu.write().unwrap().peers.insert(raft_id, Peer { address, p2p_node: p2p_node.clone() });

        // Add P2P connection:
        self.p2p.add_peer(p2p_node);

        // Add raft transport connection:
        if let Some(t) = self.transport.lock().unwrap().as_ref() {
            t.add_peer(raft_id as u64, &[url]);
        }
    }

    fn disconnect_from_peer(&self, raft_id: u16, peer: &Peer) {
        self.p2p.remove_peer(&peer.p2p_node);
        if let Some(t) = self.transport.lock().unwrap().as_ref() {
            if t.has_peer(raft_id as u64) {
                t.remove_peer(raft_id as u64);
            }
        }
    }

    fn remove_peer(&self, raft_id: u16) {
        let removed = self.mu.write().unwrap().peers.remove(&raft_id);
        if let Some(peer) = removed {
            self.disconnect_from_peer(raft_id, &peer);
        }

        // This is only necessary sometimes, but it's idempotent. Also, we *always* do this, and
        // not just when there's still a peer in the map, because we need to do it for our *own*
        // raft ID before we get booted from the cluster so that snapshots are identical on all
        // nodes. It's important for a booted node to have a snapshot identical to every other node
        // because that node can potentially re-enter the cluster with a new raft ID.
        self.mu.write().unwrap().removed_peers.insert(raft_id);
    }

    // -----------------------------------------------------------------------------------------
    // eventLoop

    fn event_loop(self: Arc<Self>) {
        *self.event_loop_thread.lock().unwrap() = Some(thread::current().id());
        let mut exit_after_applying = false;
        let node = match self.raw_node() {
            Ok(n) => n,
            Err(_) => {
                self.close_storage();
                return;
            }
        };
        let mut next_tick = Instant::now() + Duration::from_millis(TICKER_MS);

        'outer: loop {
            if self.quit.load(Ordering::SeqCst) {
                break;
            }
            let wait = next_tick.saturating_duration_since(Instant::now());
            let rd = match node.ready_timeout(Some(wait.max(Duration::from_millis(1)))) {
                Ok(Some(rd)) => Some(rd),
                Ok(None) => break, // stopped
                Err(()) => None,
            };
            if Instant::now() >= next_tick {
                node.tick();
                next_tick += Duration::from_millis(TICKER_MS);
                let now = Instant::now();
                if next_tick < now {
                    next_tick = now + Duration::from_millis(TICKER_MS);
                }
            }
            let rd = match rd {
                Some(rd) => rd,
                None => continue,
            };

            // when the node is first ready it gives us entries to commit and messages to
            // immediately publish
            if let Some(w) = self.wal.lock().unwrap().as_mut() {
                if let Err(e) = w.save(&rd.hard_state, &rd.entries) {
                    log::error!("failed to save to the raft WAL err={}", e);
                }
            }

            if let Some(ss) = &rd.soft_state {
                self.update_leader(ss.lead);
            }

            if !is_empty_snap(&rd.snapshot) {
                if let Err(e) = self.save_raft_snapshot(&rd.snapshot) {
                    log::error!("failed to save the raft snapshot err={}", e);
                }
                self.apply_raft_snapshot(rd.snapshot.clone());
                self.advance_applied_index(rd.snapshot.metadata.index);
            }

            // 1: Write HardState, Entries, and Snapshot to persistent storage if they are not
            // empty.
            if let Err(e) = self.raft_storage.append(&rd.entries) {
                log::error!("failed to append to the raft storage err={}", e);
            }

            // 2: Send all Messages to the nodes named in the To field.
            if let Some(t) = self.transport.lock().unwrap().as_ref() {
                t.send(&rd.messages);
            }

            // 3: Apply Snapshot (if any) and CommittedEntries to the state machine.
            for entry in self.entries_to_apply(&rd.committed_entries) {
                match entry.typ {
                    EntryType::EntryNormal => {
                        let data = entry.data.clone().unwrap_or_default();
                        if data.is_empty() {
                            // (break out of the switch: the applied index still advances)
                        } else {
                            let block: Option<Block> = match quorum_rlp::decode(&data) {
                                Ok(b) => Some(b),
                                Err(e) => {
                                    log::error!("error decoding block err={}", e);
                                    None
                                }
                            };
                            if let Some(block) = block {
                                if self.blockchain.has_block(&block.hash(), block.number_u64()) {
                                    // This can happen:
                                    //
                                    // if (1) we crashed after applying this block to the chain, but
                                    //        before writing appliedIndex to LDB.
                                    // or (2) we crashed in a scenario where we applied further than
                                    //        raft *durably persisted* its committed index (see
                                    //        https://github.com/coreos/etcd/pull/7899). In this
                                    //        scenario, when the node comes back up, we will re-apply
                                    //        a few entries.
                                    let head_block_hash = self.blockchain.current_block().hash();
                                    log::warn!("not applying already-applied block block hash={:x} parent={:x} head={:x}", block.hash(), block.parent_hash(), head_block_hash);
                                } else if !self.apply_new_chain_head(Arc::new(block)) {
                                    // return false only if insert chain is interrupted: stop eventloop
                                    break 'outer;
                                }
                            }
                        }
                    }
                    EntryType::EntryConfChange => {
                        let cc = ConfChange::unmarshal(&entry.data.clone().unwrap_or_default()).unwrap_or_default();
                        let raft_id = cc.node_id as u16;

                        let cs = node.apply_conf_change(&cc);
                        self.mu.write().unwrap().conf_state = cs.clone();
                        log::info!("confChange confState={:?}", cs);
                        let mut force_snapshot = false;

                        match cc.typ {
                            ConfChangeType::ConfChangeAddNode | ConfChangeType::ConfChangeAddLearnerNode => {
                                let name = cc.typ.to_string();
                                log::info!("{} raft id={}", name, raft_id);
                                if self.is_raft_id_removed(raft_id) {
                                    log::info!("ignoring {} for permanently-removed peer raft id={}", name, raft_id);
                                } else if self.is_raft_id_used(raft_id) && raft_id <= self.bootstrap_nodes.len() as u16 {
                                    // See initial cluster logic in startRaft() for more information.
                                    log::info!("ignoring expected {} for initial peer raft id={}", name, raft_id);
                                    // We need a snapshot to exist to reconnect to peers on start-up after a crash.
                                    force_snapshot = true;
                                } else {
                                    // add peer or add learner or promote learner to voter
                                    force_snapshot = true;
                                    // if raft id exists as peer, you are promoting learner to peer
                                    if self.is_raft_id_used(raft_id) {
                                        log::info!("promote learner node to voter node raft id={}", raft_id);
                                    } else {
                                        // if raft id does not exist, you are adding peer/learner
                                        log::info!("add peer/learner -> {} raft id={}", name, raft_id);
                                        match Address::from_bytes(&cc.context.clone().unwrap_or_default()) {
                                            Ok(a) => self.add_peer(a),
                                            Err(e) => fatalf(format!("failed to RLP-decode Address: {}", e)),
                                        }
                                    }
                                }
                            }
                            ConfChangeType::ConfChangeRemoveNode => {
                                if self.is_raft_id_removed(raft_id) {
                                    log::info!("ignoring ConfChangeRemoveNode for already-removed peer raft id={}", raft_id);
                                } else {
                                    log::info!("removing peer due to ConfChangeRemoveNode raft id={}", raft_id);

                                    force_snapshot = true;

                                    if raft_id == self.raft_id {
                                        exit_after_applying = true;
                                    }

                                    self.remove_peer(raft_id);
                                }
                            }
                            ConfChangeType::ConfChangeUpdateNode => {
                                // NOTE: remember to forceSnapshot in this case, if we add support for this.
                                fatalf("not yet handled: ConfChangeUpdateNode".into());
                            }
                            _ => {}
                        }

                        if force_snapshot {
                            // We force a snapshot here to persist our updated confState, so we know
                            // our fellow cluster members when we come back online.
                            //
                            // It is critical here to snapshot *before* writing our applied index in
                            // LevelDB, otherwise a crash while/before snapshotting (after advancing
                            // our applied index) would result in the loss of a cluster member upon
                            // restart: we would re-mount with an old ConfState.
                            self.trigger_snapshot(entry.index);
                        }
                    }
                    _ => {}
                }

                self.advance_applied_index(entry.index);
            }

            self.maybe_trigger_snapshot();

            if exit_after_applying {
                log::warn!("permanently removing self from the cluster");
                self.stop();
                log::warn!("permanently exited the cluster");
                break;
            }

            // 4: Call Node.Advance() to signal readiness for the next batch of updates.
            node.advance();
        }
        // defer pm.wal.Close()
        self.close_storage();
    }

    fn make_initial_raft_peers(&self) -> (Vec<RaftPeer>, Vec<Address>, Option<Address>) {
        let initial_nodes = &self.bootstrap_nodes;
        let mut raft_peers = Vec::with_capacity(initial_nodes.len()); // Entire cluster
        let mut peer_addresses = Vec::new(); // Cluster without *this* node
        let mut local_address = None;

        for (i, node) in initial_nodes.iter().enumerate() {
            let raft_id = (i + 1) as u16;
            // We initially get the raftPort from the enode ID's query string. As an alternative, we
            // can move away from requiring the use of static peers for the initial set, and load
            // them from e.g. another JSON file which contains pairs of enodes and raft ports, or we
            // can get this initial peer list from commandline flags.
            let address = new_address(raft_id, node.raft_port(), node, self.use_dns);
            raft_peers.push(RaftPeer { id: raft_id as u64, context: Some(address.to_bytes()) });

            if raft_id == self.raft_id {
                local_address = Some(address);
            } else {
                peer_addresses.push(address);
            }
        }
        (raft_peers, peer_addresses, local_address)
    }

    fn apply_new_chain_head(&self, block: Arc<Block>) -> bool {
        if !block_extends_chain(&block, &self.blockchain) {
            let head_block = self.blockchain.current_block();

            log::info!("Non-extending block block={:x} parent={:x} head={:x}", block.hash(), block.parent_hash(), head_block.hash());

            let _ = self.minter.invalid_ordering_chan().send(InvalidRaftOrdering { head_block, invalid_block: block });
        } else {
            if self.blockchain.get_block_by_hash(&block.hash()).is_none() {
                if let Err(e) = self.blockchain.validator().validate_body(&block) {
                    panic!("failed to validate block {:x} ({})", block.hash(), e);
                }
            }

            for tx in block.transactions() {
                quorum_log::emit_checkpoint(quorum_log::TX_ACCEPTED, vec![quorum_log::Value::Str("tx".into()), quorum_log::Value::Str(format!("{:#x}", tx.hash()))]);
            }

            let (_, res) = self.blockchain.insert_chain(&[block.clone()]);
            if let Err(e) = res {
                if matches!(e, CoreError::AbortBlocksProcessing) {
                    log::error!("failed to extend chain: {}", e);
                    return false;
                }
                panic!("failed to extend chain: {}", e);
            }

            quorum_log::emit_checkpoint(quorum_log::BLOCK_CREATED, vec![quorum_log::Value::Str("block".into()), quorum_log::Value::Str(format!("{:x}", block.hash()))]);
        }
        true
    }

    /// Sets new appliedIndex in-memory, *and* writes this appliedIndex to LevelDB.
    fn advance_applied_index(&self, index: u64) {
        self.write_applied_index(index);
        self.mu.write().unwrap().applied_index = index;
    }

    fn update_leader(&self, leader: u64) {
        self.mu.write().unwrap().leader = leader as u16;
    }

    /// `LeaderAddress`: the Address for the current leader, or an error if no leader is elected.
    pub fn leader_address(&self) -> Result<Address, PmError> {
        let st = self.mu.read().unwrap();
        if MINTER_ROLE == st.role {
            return st.address.clone().ok_or(PmError::NoLeaderElected);
        } else if let Some(l) = st.peers.get(&st.leader) {
            return Ok(l.address.clone());
        }
        // We expect to reach this if pm.leader is 0, which is how etcd denotes the lack of a leader.
        Err(PmError::NoLeaderElected)
    }

    /// `FetchRaftId`: returns the raft id for a given enodeId
    pub fn fetch_raft_id(&self, enode_id: &str) -> Result<u16, PmError> {
        let node = enode::parse_v4(enode_id).map_err(|e| PmError::Msg(e.to_string()))?;
        let st = self.mu.read().unwrap();
        for (raft_id, peer) in st.peers.iter() {
            if peer.p2p_node.id() == node.id() {
                return Ok(*raft_id);
            }
        }
        err(format!("node not found in the cluster: {}", enode_id))
    }

    /// The transport (for the API's `ActiveSince`).
    pub fn transport(&self) -> Option<Transport> {
        self.transport.lock().unwrap().clone()
    }

    // -----------------------------------------------------------------------------------------
    // wal.go, persistence.go

    fn open_wal(&self, maybe_raft_snapshot: Option<&Snapshot>) -> Wal {
        if !wal::exist(&self.waldir) {
            if let Err(e) = std::fs::create_dir(&self.waldir) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    fatalf(format!("cannot create waldir: {}", e));
                }
            }
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.waldir, std::fs::Permissions::from_mode(0o750));
            }
            match Wal::create(&self.waldir, None) {
                Ok(mut w) => {
                    let _ = w.close();
                }
                Err(e) => fatalf(format!("failed to create waldir: {}", e)),
            }
        }
        let mut walsnap = WalSnapshot::default();
        log::info!("loading WAL term={} index={}", walsnap.term, walsnap.index);
        if let Some(s) = maybe_raft_snapshot {
            walsnap.index = s.metadata.index;
            walsnap.term = s.metadata.term;
        }
        match Wal::open(&self.waldir, walsnap) {
            Ok(w) => w,
            Err(e) => fatalf(format!("error loading WAL: {}", e)),
        }
    }

    fn replay_wal(&self, maybe_raft_snapshot: Option<&Snapshot>) -> Vec<Entry> {
        log::info!("replaying WAL");
        let mut w = self.open_wal(maybe_raft_snapshot);
        let (_, hard_state, entries) = match w.read_all() {
            Ok(x) => x,
            Err(e) => fatalf(format!("failed to read WAL: {}", e)),
        };
        let _ = self.raft_storage.set_hard_state(hard_state);
        let _ = self.raft_storage.append(&entries);
        *self.wal.lock().unwrap() = Some(w);
        entries
    }

    fn load_applied_index(&self) -> u64 {
        let last_applied_index = match self.quorum_raft_db.lock().unwrap().as_ref().map(|d| d.load_applied_index()) {
            Some(Ok(i)) => i,
            Some(Err(e)) => fatalf(format!("loadAppliedIndex error: {}", e)),
            None => 0,
        };
        self.mu.write().unwrap().applied_index = last_applied_index;
        log::info!("loaded the latest applied index lastAppliedIndex={}", last_applied_index);
        last_applied_index
    }

    fn write_applied_index(&self, index: u64) {
        log::info!("persisted the latest applied index index={}", index);
        if let Some(db) = self.quorum_raft_db.lock().unwrap().as_ref() {
            let _ = db.write_applied_index(index);
        }
    }

    // -----------------------------------------------------------------------------------------
    // snapshot.go

    /// `buildSnapshot`
    fn build_snapshot(&self) -> SnapshotPayload {
        let st = self.mu.read().unwrap();
        let mut addresses: Vec<Address> = Vec::new();
        for raw_raft_id in st.conf_state.nodes.iter().chain(st.conf_state.learners.iter()) {
            let raft_id = *raw_raft_id as u16;
            if raft_id == self.raft_id {
                addresses.push(st.address.clone().expect("local address"));
            } else {
                addresses.push(st.peers.get(&raft_id).unwrap_or_else(|| panic!("no peer with raft id {}", raft_id)).address.clone());
            }
        }
        addresses.sort_by_key(|a| a.raft_id);
        let mut removed: Vec<u16> = st.removed_peers.iter().copied().collect();
        removed.sort_unstable();
        SnapshotPayload { addresses, removed_raft_ids: removed, head_block_hash: self.blockchain.current_block().hash().0 }
    }

    /// Note that we do *not* read `pm.appliedIndex` here. We only use the `index` parameter
    /// instead. This is because we need to support a scenario when we snapshot for a future index
    /// that we have not yet recorded in LevelDB. See comments around the use of `forceSnapshot`.
    fn trigger_snapshot(&self, index: u64) {
        let (applied, snapshot_index) = {
            let st = self.mu.read().unwrap();
            (st.applied_index, st.snapshot_index)
        };
        log::info!("start snapshot applied index={} last snapshot index={}", applied, snapshot_index);

        let snap_data = self.build_snapshot().to_bytes();
        let conf_state = self.mu.read().unwrap().conf_state.clone();
        let snap = match self.raft_storage.create_snapshot(index, Some(&conf_state), snap_data) {
            Ok(s) => s,
            Err(e) => panic!("{}", e),
        };
        if let Err(e) = self.save_raft_snapshot(&snap) {
            panic!("{}", e);
        }

        // Discard all log entries prior to index.
        if let Err(e) = self.raft_storage.compact(index) {
            panic!("{}", e);
        }
        log::info!("compacted log index={}", self.mu.read().unwrap().applied_index);

        self.mu.write().unwrap().snapshot_index = index;
    }

    fn update_cluster_membership(&self, new_conf_state: ConfState, addresses: Vec<Address>, removed_raft_ids: Vec<u16>) {
        log::info!("updating cluster membership per raft snapshot");

        let prev_conf_state = self.mu.read().unwrap().conf_state.clone();

        // Update tombstones for permanently removed peers. For simplicity we do not allow the
        // re-use of peer IDs once a peer is removed.
        let removed_peers: HashSet<u16> = removed_raft_ids.into_iter().collect();
        self.mu.write().unwrap().removed_peers = removed_peers;

        // Remove old peers that we're still connected to
        let prev_ids = conf_state_id_set(&prev_conf_state);
        let new_ids = conf_state_id_set(&new_conf_state);
        let mut ids_to_remove: Vec<u16> = prev_ids.difference(&new_ids).copied().collect();
        ids_to_remove.sort_unstable();
        for raft_id in ids_to_remove {
            log::info!("removing old raft peer peer id={}", raft_id);
            self.remove_peer(raft_id);
        }

        // Update local and remote addresses
        for address in addresses {
            if address.raft_id == self.raft_id {
                // If we're a newcomer to an existing cluster, this is where we learn our own Address.
                self.set_local_address(address);
            } else {
                let existing = self.mu.read().unwrap().peers.contains_key(&address.raft_id);
                if !existing {
                    log::info!("adding new raft peer raft id={}", address.raft_id);
                    self.add_peer(address);
                }
            }
        }

        self.mu.write().unwrap().conf_state = new_conf_state;
        log::info!("updated cluster membership");
    }

    fn maybe_trigger_snapshot(&self) {
        let (applied_index, entries_since_last_snap) = {
            let st = self.mu.read().unwrap();
            (st.applied_index, st.applied_index.wrapping_sub(st.snapshot_index))
        };
        if entries_since_last_snap < SNAPSHOT_PERIOD {
            return;
        }
        self.trigger_snapshot(applied_index);
    }

    fn load_snapshot(&self) -> Option<Snapshot> {
        match self.read_raft_snapshot() {
            Some(s) => {
                log::info!("loading snapshot");
                self.apply_raft_snapshot(s.clone());
                Some(s)
            }
            None => {
                log::info!("no snapshot to load");
                None
            }
        }
    }

    /// `saveRaftSnapshot`
    fn save_raft_snapshot(&self, snap: &Snapshot) -> Result<(), String> {
        self.snapshotter.save_snap(snap).map_err(|e| e.to_string())?;
        let wal_snap = WalSnapshot { index: snap.metadata.index, term: snap.metadata.term };
        let mut g = self.wal.lock().unwrap();
        let w = g.as_mut().ok_or("the raft WAL is not open")?;
        w.save_snapshot(wal_snap).map_err(|e| e.to_string())?;
        w.release_lock_to(snap.metadata.index).map_err(|e| e.to_string())
    }

    fn read_raft_snapshot(&self) -> Option<Snapshot> {
        match self.snapshotter.load() {
            Ok(s) => Some(s),
            Err(SnapError::NoSnapshot) => None,
            Err(e) => fatalf(format!("error loading snapshot: {}", e)),
        }
    }

    fn apply_raft_snapshot(&self, raft_snapshot: Snapshot) {
        log::info!("applying snapshot to raft storage");
        if let Err(e) = self.raft_storage.apply_snapshot(raft_snapshot.clone()) {
            fatalf(format!("failed to apply snapshot: {}", e));
        }
        let snapshot = match SnapshotPayload::from_bytes(&raft_snapshot.data.clone().unwrap_or_default()) {
            Ok(s) => s,
            Err(e) => fatalf(format!("failed to RLP-decode Snapshot: {}", e)),
        };
        let latest_block_hash = Hash::from(snapshot.head_block_hash);

        self.update_cluster_membership(raft_snapshot.metadata.conf_state.clone(), snapshot.addresses, snapshot.removed_raft_ids);

        let pre_sync_head = self.blockchain.current_block();
        if self.blockchain.get_block_by_hash(&latest_block_hash).is_none() {
            self.sync_blockchain_until(latest_block_hash);
            self.log_newly_accepted_transactions(&pre_sync_head);

            log::info!("{} hash={:x}", CHAIN_EXTENSION_MESSAGE, self.blockchain.current_block().hash());
        } else {
            // added for permissions changes to indicate node sync up has started
            if let Some(f) = &self.on_sync_status {
                f();
            }
            log::info!("blockchain is caught up; no need to synchronize");
        }

        let snap_meta = &raft_snapshot.metadata;
        let mut st = self.mu.write().unwrap();
        st.conf_state = snap_meta.conf_state.clone();
        st.snapshot_index = snap_meta.index;
    }

    fn sync_blockchain_until(&self, hash: Hash) {
        let peer_map: HashMap<u16, Peer> = self.mu.read().unwrap().peers.clone();

        loop {
            for (peer_id, peer) in peer_map.iter() {
                if self.quit.load(Ordering::SeqCst) {
                    return;
                }
                log::info!("synchronizing with peer peer id={} hash={:x}", peer_id, hash);

                let peer_id = peer.p2p_node.id().to_string();
                if let Err(e) = self.syncer.synchronise(&peer_id, hash) {
                    log::info!("failed to synchronize with peer peer id={} err={}", peer_id, e);
                    thread::sleep(Duration::from_millis(500));
                } else {
                    return;
                }
            }
            if peer_map.is_empty() {
                // Go spins forever here (no peer to synchronise with); do not burn a core
                if self.quit.load(Ordering::SeqCst) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }
        }
    }

    fn log_newly_accepted_transactions(&self, pre_sync_head: &Arc<Block>) {
        let new_head = self.blockchain.current_block();
        let num_blocks = new_head.number_u64().wrapping_sub(pre_sync_head.number_u64()) as usize;
        let mut blocks: Vec<Option<Arc<Block>>> = vec![None; num_blocks];
        let mut curr_block = new_head;
        let mut blocks_seen = 0usize;
        while curr_block.hash() != pre_sync_head.hash() {
            blocks[num_blocks - (1 + blocks_seen)] = Some(curr_block.clone());
            blocks_seen += 1;
            curr_block = self.blockchain.get_block_by_hash(&curr_block.parent_hash()).expect("parent of a synced block");
        }
        for block in blocks.into_iter().flatten() {
            for tx in block.transactions() {
                quorum_log::emit_checkpoint(quorum_log::TX_ACCEPTED, vec![quorum_log::Value::Str("tx".into()), quorum_log::Value::Str(format!("{:#x}", tx.hash()))]);
            }
        }
    }

    /// For tests: the state a restart arrives at.
    pub fn applied_index(&self) -> u64 {
        self.mu.read().unwrap().applied_index
    }
    pub fn snapshot_index(&self) -> u64 {
        self.mu.read().unwrap().snapshot_index
    }
    pub fn conf_state(&self) -> ConfState {
        self.mu.read().unwrap().conf_state.clone()
    }
    pub fn removed_peer_ids(&self) -> Vec<u16> {
        let mut v: Vec<u16> = self.mu.read().unwrap().removed_peers.iter().copied().collect();
        v.sort_unstable();
        v
    }
    pub fn local_address(&self) -> Option<Address> {
        self.mu.read().unwrap().address.clone()
    }
    pub fn role(&self) -> i32 {
        self.mu.read().unwrap().role
    }
}

impl RaftHandler for ProtocolManager {
    fn process(&self, m: Message) -> Result<(), String> {
        let n = self.raw_node().map_err(|e| e.to_string())?;
        n.step(&Context::background(), m).map_err(|e| e.to_string())
    }

    fn is_id_removed(&self, id: u64) -> bool {
        self.is_raft_id_removed(id as u16)
    }

    fn report_unreachable(&self, id: u64) {
        log::info!("peer is currently unreachable peer id={}", id);
        if let Ok(n) = self.raw_node() {
            n.report_unreachable(id);
        }
    }

    fn report_snapshot(&self, id: u64, status: SnapshotStatus) {
        match status {
            SnapshotStatus::Failure => log::info!("failed to send snapshot raft peer={}", id),
            SnapshotStatus::Finish => log::info!("finished sending snapshot raft peer={}", id),
        }
        if let Ok(n) = self.raw_node() {
            n.report_snapshot(id, status);
        }
    }
}

fn block_extends_chain(block: &Block, chain: &BlockChain) -> bool {
    block.parent_hash() == chain.current_block().hash()
}

fn conf_state_id_set(cs: &ConfState) -> HashSet<u16> {
    cs.nodes.iter().chain(cs.learners.iter()).map(|n| *n as u16).collect()
}

fn ip_equal(a: Option<std::net::IpAddr>, b: Option<std::net::IpAddr>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.to_canonical() == b.to_canonical(),
        (None, None) => true,
        _ => false,
    }
}

fn ip_str(ip: Option<std::net::IpAddr>) -> String {
    match ip {
        None => "<nil>".into(),
        Some(std::net::IpAddr::V4(v)) => v.to_string(),
        Some(std::net::IpAddr::V6(v)) => go_ip_string(&v.octets()),
    }
}

/// `newAddress`
pub fn new_address(raft_id: u16, raft_port: u16, node: &EnodeNode, use_dns: bool) -> Address {
    // derive 64 byte nodeID from 128 byte enodeID
    let id = enode::raft_hex_id(&node.enode_id()).unwrap_or_else(|e| panic!("{}", e));
    let hostname = if use_dns && !node.host().is_empty() { node.host() } else { ip_str(node.resolve_ip()) };
    Address { raft_id, node_id: id.0, ip: Vec::new(), p2p_port: node.tcp(), raft_port, hostname: hostname.into_bytes(), rest: Vec::new() }
}

enum SendResult {
    Sent,
    Quit,
}

trait SendTimeoutCompat<T> {
    fn send_timeout_compat(&self, v: T, quit: &AtomicBool) -> SendResult;
}

impl<T: Clone> SendTimeoutCompat<T> for SyncSender<T> {
    /// A blocking send that gives up when the manager quits (`select` on `quitSync`).
    fn send_timeout_compat(&self, v: T, quit: &AtomicBool) -> SendResult {
        let mut v = v;
        loop {
            match self.try_send(v) {
                Ok(()) => return SendResult::Sent,
                Err(std::sync::mpsc::TrySendError::Full(x)) => {
                    if quit.load(Ordering::SeqCst) {
                        return SendResult::Quit;
                    }
                    v = x;
                    thread::sleep(Duration::from_millis(5));
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return SendResult::Quit,
            }
        }
    }
}
