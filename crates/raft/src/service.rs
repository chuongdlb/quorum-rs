//! Port of `raft/backend.go` (`RaftService`) and the raft part of `cmd/utils/flags.go`
//! (`RegisterRaftService`), plus the real adapters of the handler's p2p and sync interfaces.

use crate::api::PublicRaftApi;
use crate::handler::{ChainSyncer, P2pControl, ProtocolManager, ProtocolManagerConfig};
use crate::minter::{CalcGasLimitFn, Minter, MinterParams};
use quorum_common::{Address, Hash, U256};
use quorum_core::blockchain::BlockChain;
use quorum_core::feed::Feed;
use quorum_core::tx_pool::TxPool;
use quorum_eth::downloader::{Downloader, SyncMode};
use quorum_node::node::{Lifecycle, Node};
use quorum_p2p::enode::{self, Node as EnodeNode};
use quorum_p2p::server::{CheckPeerInRaft, Server};
use quorum_types::Log;
use std::any::Any;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

/// `server.AddPeer` / `RemovePeer` / `SetCheckPeerInRaft` over the async p2p server. Go's
/// `AddPeer`/`RemovePeer` hand the request to the server loop and return, so the futures are
/// spawned on the node's runtime and not awaited.
pub struct ServerP2p {
    server: Arc<Server>,
    handle: tokio::runtime::Handle,
}

impl ServerP2p {
    pub fn new(server: Arc<Server>, handle: tokio::runtime::Handle) -> ServerP2p {
        ServerP2p { server, handle }
    }
}

impl P2pControl for ServerP2p {
    fn add_peer(&self, node: EnodeNode) {
        let s = self.server.clone();
        self.handle.spawn(async move { s.add_peer(node).await });
    }

    fn remove_peer(&self, node: &EnodeNode) {
        let s = self.server.clone();
        let n = node.clone();
        self.handle.spawn(async move { s.remove_peer(&n).await });
    }

    fn set_check_peer_in_raft(&self, f: CheckPeerInRaft) {
        self.server.set_check_peer_in_raft(f);
    }

    /// `enode.MustParse(server.NodeInfo().Enode)`
    fn local_node(&self) -> EnodeNode {
        enode::parse_v4(&self.server.node_info().enode).expect("the local enode URL does not parse")
    }
}

/// `downloader.Synchronise(peerID, hash, big.NewInt(0), downloader.BoundedFullSync)`: runs the
/// async synchronisation on the node's runtime and blocks the calling (raft) thread on a std
/// channel until it ends.
pub struct DownloaderSyncer {
    downloader: Arc<Downloader>,
    handle: tokio::runtime::Handle,
}

impl DownloaderSyncer {
    pub fn new(downloader: Arc<Downloader>, handle: tokio::runtime::Handle) -> DownloaderSyncer {
        DownloaderSyncer { downloader, handle }
    }
}

impl ChainSyncer for DownloaderSyncer {
    fn synchronise(&self, peer_id: &str, hash: Hash) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        let d = self.downloader.clone();
        let id = peer_id.to_string();
        self.handle.spawn(async move {
            let r = d.synchronise(&id, hash, U256::ZERO, SyncMode::BOUNDED_FULL_SYNC).await;
            let _ = tx.send(r.map_err(|e| e.to_string()));
        });
        rx.recv().unwrap_or_else(|_| Err("synchronisation task ended".into()))
    }
}

/// Everything `raft.New` takes from the node and the Ethereum service.
pub struct RaftServiceConfig {
    pub raft_id: u16,
    pub raft_port: u16,
    pub join_existing: bool,
    /// `--raftblocktime`
    pub block_time: Duration,
    pub blockchain: Arc<BlockChain>,
    pub tx_pool: Arc<TxPool>,
    pub downloader: Arc<Downloader>,
    /// `nodeCfg.StaticNodes()`: the initial cluster when starting fresh
    pub start_peers: Vec<EnodeNode>,
    /// `nodeCfg.RaftLogDir`: the datadir unless `--raftlogdir` is given
    pub raft_log_dir: PathBuf,
    /// `--raftdnsenable`
    pub use_dns: bool,
    /// `e.Etherbase()`, the coinbase once the gas price is enabled
    pub etherbase: Address,
    /// `e.CalcGasLimit`: Quorum's gas-limit function with the miner floor and ceiling
    pub calc_gas_limit: CalcGasLimitFn,
    /// `e.ConsensusServicePendingLogsFeed()`
    pub pending_logs: Option<Arc<Feed<Vec<Log>>>>,
    /// permission `SetSyncStatus` (called when the node is caught up with the chain head)
    pub on_sync_status: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// `RaftService`
pub struct RaftService {
    blockchain: Arc<BlockChain>,
    protocol_manager: Arc<ProtocolManager>,
    minter: Arc<Minter>,
}

impl RaftService {
    /// `raft.New`: builds the minter and the protocol manager, registers the `raft` RPC API and
    /// the service itself as a lifecycle on `stack`.
    pub fn new(stack: &Arc<Node>, cfg: RaftServiceConfig) -> Result<Arc<RaftService>, String> {
        let handle = stack.runtime_handle();
        let server = stack.server();
        let minter = Minter::new(MinterParams {
            config: cfg.blockchain.config().clone(),
            chain: cfg.blockchain.clone(),
            tx_pool: cfg.tx_pool.clone(),
            block_time: cfg.block_time,
            coinbase: cfg.etherbase,
            node_key: stack.get_node_key(),
            raft_id: cfg.raft_id,
            calc_gas_limit: cfg.calc_gas_limit,
            pending_logs: cfg.pending_logs,
        });
        let pm = ProtocolManager::new(
            ProtocolManagerConfig {
                raft_id: cfg.raft_id,
                raft_port: cfg.raft_port,
                join_existing: cfg.join_existing,
                bootstrap_nodes: cfg.start_peers,
                raft_log_dir: cfg.raft_log_dir,
                use_dns: cfg.use_dns,
                on_sync_status: cfg.on_sync_status,
            },
            cfg.blockchain.clone(),
            minter.clone(),
            Arc::new(DownloaderSyncer::new(cfg.downloader, handle.clone())),
            Arc::new(ServerP2p::new(server, handle)),
        )?;
        let service = Arc::new(RaftService { blockchain: cfg.blockchain, protocol_manager: pm.clone(), minter });
        stack.register_apis(vec![PublicRaftApi::new(pm).rpc_api()]);
        stack.register_lifecycle(service.clone());
        Ok(service)
    }

    pub fn protocol_manager(&self) -> &Arc<ProtocolManager> {
        &self.protocol_manager
    }

    pub fn minter(&self) -> &Arc<Minter> {
        &self.minter
    }
}

impl Lifecycle for RaftService {
    /// Starts the background data propagation threads of the protocol.
    fn start(&self) -> Result<(), quorum_node::Error> {
        self.protocol_manager.start().map_err(quorum_node::Error::Other)
    }

    /// Stops the background threads of the protocol. As in Go, the blockchain is stopped first;
    /// the chain database is closed by the Ethereum service.
    fn stop(&self) -> Result<(), quorum_node::Error> {
        self.blockchain.stop();
        self.protocol_manager.stop();
        self.minter.shutdown();
        log::info!("Raft stopped");
        Ok(())
    }

    fn type_name(&self) -> String {
        "*raft.RaftService".to_string()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// The flag values `RegisterRaftService` reads.
pub struct RaftFlags {
    /// `--raftblocktime` in milliseconds
    pub block_time_millis: u64,
    /// `--raftjoinexisting`: the raft id to assume (0 when not given)
    pub join_existing_id: u16,
    pub use_dns: bool,
    pub raft_port: u16,
    /// `nodeCfg.RaftLogDir`
    pub raft_log_dir: PathBuf,
}

/// The raft id and the join mode `RegisterRaftService` derives: the id of `--raftjoinexisting`, or
/// the 1-based position of the local enode in static-nodes.json. The `Err` texts are Go's
/// `Fatalf` messages.
pub fn resolve_raft_id(node_key: &quorum_crypto::PrivateKey, peers: &[EnodeNode], join_existing_id: u16) -> Result<(u16, bool), String> {
    let str_id = enode::pubkey_to_id_v4(&node_key.public_key()).to_string();
    if join_existing_id > 0 {
        return Ok((join_existing_id, true));
    }
    if peers.is_empty() {
        return Err(format!("Raft-based consensus requires either (1) an initial peers list (in static-nodes.json) including this enode hash ({}), or (2) the flag --raftjoinexisting RAFT_ID, where RAFT_ID has been issued by an existing cluster member calling `raft.addPeer(ENODE_ID)` with an enode ID containing this node's enode hash.", str_id));
    }
    let mut my_id = 0u16;
    let mut peer_ids = Vec::with_capacity(peers.len());
    for (idx, peer) in peers.iter().enumerate() {
        if !peer.has_raft_port() {
            return Err(format!("raftport querystring parameter not specified in static-node enode ID: {}. please check your static-nodes.json file.", peer));
        }
        let peer_id = peer.id().to_string();
        if peer_id == str_id {
            my_id = idx as u16 + 1;
        }
        peer_ids.push(peer_id);
    }
    if my_id == 0 {
        return Err(format!("failed to find local enode ID ({}) amongst peer IDs: [{}]", str_id, peer_ids.join(" ")));
    }
    Ok((my_id, false))
}

/// `utils.RegisterRaftService`: derives the raft id as Go does and registers the service. `rest`
/// carries what Go takes from the Ethereum service; its `raft_id`, `raft_port`, `join_existing`,
/// `block_time`, `use_dns`, `raft_log_dir` and `start_peers` fields are overwritten from `flags`
/// and `static_nodes`.
pub fn register_raft_service(stack: &Arc<Node>, flags: &RaftFlags, static_nodes: Vec<EnodeNode>, mut rest: RaftServiceConfig) -> Result<Arc<RaftService>, String> {
    let (my_id, join_existing) = resolve_raft_id(&stack.get_node_key(), &static_nodes, flags.join_existing_id)?;
    rest.raft_id = my_id;
    rest.join_existing = join_existing;
    rest.raft_port = flags.raft_port;
    rest.block_time = Duration::from_millis(flags.block_time_millis);
    rest.use_dns = flags.use_dns;
    rest.raft_log_dir = flags.raft_log_dir.clone();
    rest.start_peers = static_nodes;
    let s = RaftService::new(stack, rest).map_err(|e| format!("raft: Failed to register the Raft service: {}", e))?;
    log::info!("raft service registered");
    Ok(s)
}
