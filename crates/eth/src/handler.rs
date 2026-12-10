//! Port of `eth/handler.go`, `eth/handler_snap.go` and `eth/quorum_protocol.go`: the protocol
//! manager (Go `handler`) of the `eth` service, including Quorum's consensus sub-protocols.
//!
//! Differences to Go that are not in the type system:
//!
//! * the engine is injected twice (`HandlerConfig::engine` is `chain.engine()` in Go): Go
//!   type-switches `h.engine.(consensus.Handler)` / `consensus.Istanbul` / `*clique.Clique`,
//!   which a `dyn Engine` cannot do, so the node builder passes the `consensus::Handler`
//!   (if any) and the algorithm name explicitly;
//! * `core.SetSyncStatus` (the permission hook) is `HandlerConfig::sync_status_hook`;
//! * Go's `eventMux` is replaced by the miner's feed (`HandlerConfig::mined_blocks`);
//! * the Quorum light client (qlight) is not ported, `ethPeer.qlight` does not exist;
//! * fast sync and snap sync (the snap syncer) are ported in the downloader.

use crate::downloader::{self, Downloader, SyncMode};
use crate::fetcher::{BlockFetcher, BlockFetcherCallbacks, TxFetcher};
use crate::peerset::{big_json, PeerSet, PeerSetError};
use crate::protocols::eth::{self as ethp, Backend as EthBackendTrait, Handler as EthRunHandler, Packet, Peer as EthProtoPeer, StateBloom, TxPool as PeerTxPool};
use crate::protocols::snap;
use quorum_common::{Address, Hash, U256};
use quorum_consensus::{Broadcaster, Engine, Handler as ConsensusHandler};
use quorum_core::blockchain::BlockChain;
use quorum_core::events::{NewMinedBlockEvent, NewTxsEvent};
use quorum_core::feed::Subscription;
use quorum_core::forkid;
use quorum_ethdb::Database;
use quorum_p2p::enode::{NodeIterator, ID};
use quorum_p2p::message::{Msg, MsgReadWriter};
use quorum_p2p::peer_error::{DiscReason, Error, Result};
use quorum_p2p::protocol::{run_fn, Protocol};
use quorum_p2p::util::{BoxFuture, Signal};
use quorum_params::TrustedCheckpoint;
use quorum_types::{Block, Transaction};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, Notify};

/// Go `protocolMaxMsgSize`: maximum cap on the size of a protocol message (Quorum).
pub const PROTOCOL_MAX_MSG_SIZE: u32 = 10 * 1024 * 1024;

/// Go `errMsgTooLarge` (Quorum).
pub const ERR_MSG_TOO_LARGE: &str = "message too long";

/// Go `errEthPeerNil`: no eth peer is found to be associated with a p2p peer.
pub const ERR_ETH_PEER_NIL: &str = "eth peer was nil";

/// Go `errEthPeerNotRegistered`.
pub const ERR_ETH_PEER_NOT_REGISTERED: &str = "eth peer was not registered";

/// Go `syncChallengeTimeout`: time allowance for a node to reply to the sync progress
/// challenge. (A variable in Go that the tests lower: see [`Handler::set_sync_challenge_timeout`].)
pub const SYNC_CHALLENGE_TIMEOUT: Duration = Duration::from_secs(15);

/// Go `txPool`: the methods needed from a transaction pool implementation to support all the
/// operations needed by the Ethereum chain protocols.
pub trait TxPool: Send + Sync {
    /// Go `Has`: whether the pool has a transaction cached with the given hash.
    fn has(&self, hash: &Hash) -> bool;
    /// Go `Get`: retrieves the transaction from the local pool.
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>>;
    /// Go `AddRemotes`.
    fn add_remotes(&self, txs: Vec<Arc<Transaction>>) -> Vec<std::result::Result<(), quorum_core::error::Error>>;
    /// Go `Pending`.
    fn pending(&self) -> std::result::Result<HashMap<Address, Vec<Arc<Transaction>>>, quorum_core::error::Error>;
    /// Go `SubscribeNewTxsEvent`.
    fn subscribe_new_txs_event(&self) -> Option<(Receiver<NewTxsEvent>, Subscription<NewTxsEvent>)>;
}

impl TxPool for quorum_core::tx_pool::TxPool {
    fn has(&self, hash: &Hash) -> bool {
        quorum_core::tx_pool::TxPool::has(self, hash)
    }
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>> {
        quorum_core::tx_pool::TxPool::get(self, hash)
    }
    fn add_remotes(&self, txs: Vec<Arc<Transaction>>) -> Vec<std::result::Result<(), quorum_core::error::Error>> {
        quorum_core::tx_pool::TxPool::add_remotes(self, txs)
    }
    fn pending(&self) -> std::result::Result<HashMap<Address, Vec<Arc<Transaction>>>, quorum_core::error::Error> {
        quorum_core::tx_pool::TxPool::pending(self)
    }
    fn subscribe_new_txs_event(&self) -> Option<(Receiver<NewTxsEvent>, Subscription<NewTxsEvent>)> {
        quorum_core::tx_pool::TxPool::subscribe_new_txs_event(self)
    }
}

/// The `eth.TxPool` view (only `Get`) of a handler transaction pool.
struct PeerTxPoolAdapter(Arc<dyn TxPool>);

impl PeerTxPool for PeerTxPoolAdapter {
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>> {
        self.0.get(hash)
    }
}

/// The consensus algorithm in use, for `getConsensusAlgorithm` (the Go type switch on the
/// engine).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ConsensusAlgorithm {
    Istanbul,
    Clique,
    Ethash,
    #[default]
    Unknown,
}

/// Go `handlerConfig`: the collection of initialization parameters to create a full node
/// network handler.
pub struct HandlerConfig {
    /// Database for direct sync insertions
    pub database: Arc<dyn Database>,
    /// Blockchain to serve data from
    pub chain: Arc<BlockChain>,
    /// Transaction pool to propagate from
    pub tx_pool: Arc<dyn TxPool>,
    /// Network identifier to advertise
    pub network: u64,
    /// Whether to fast or full sync
    pub sync: SyncMode,
    /// Hard coded checkpoint for sync challenges
    pub checkpoint: Option<TrustedCheckpoint>,
    /// Quorum: hard coded authorization list for sync challenges
    pub authorization_list: HashMap<u64, Hash>,
    /// Quorum: raft mode (no fetcher/downloader driven sync)
    pub raft_mode: bool,
    /// Quorum: `h.engine.(consensus.Handler)`, if the engine is one
    pub consensus_handler: Option<Arc<dyn ConsensusHandler>>,
    /// Quorum: the engine type for `NodeInfo().Consensus`
    pub consensus_algorithm: ConsensusAlgorithm,
    /// Quorum: `engine.Protocol()` (Go's `quorumConsensusProtocolName/Versions/Lengths`);
    /// `None` or a protocol named `eth` means no additional consensus sub-protocol.
    pub quorum_protocol: Option<quorum_consensus::Protocol>,
    /// The blocks the local miner sealed (Go: `eventMux.Subscribe(core.NewMinedBlockEvent{})`)
    pub mined_blocks: Option<(Receiver<NewMinedBlockEvent>, Subscription<NewMinedBlockEvent>)>,
    /// Quorum: `core.SetSyncStatus`, called when a sync cycle is about to start
    pub sync_status_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// A Go `sync.WaitGroup` with a guard.
#[derive(Default)]
pub(crate) struct WaitGroup {
    n: AtomicUsize,
    notify: Notify,
}

pub(crate) struct WaitGuard(Arc<WaitGroup>);

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if self.0.n.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.notify.notify_waiters();
        }
    }
}

impl WaitGroup {
    pub(crate) fn add(self: &Arc<Self>) -> WaitGuard {
        self.n.fetch_add(1, Ordering::SeqCst);
        WaitGuard(self.clone())
    }

    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.n.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// Go `txsync`: the pending initial transaction sync of a legacy (eth/64) peer.
pub(crate) struct TxSync {
    pub(crate) p: Arc<EthProtoPeer>,
    pub(crate) txs: Vec<Arc<Transaction>>,
}

/// Go `handler`: the protocol manager of the `eth` service.
pub struct Handler {
    pub(crate) network_id: u64,
    /// Fork ID filter, constant across the lifetime of the node
    pub(crate) fork_filter: forkid::Filter,

    /// Flag whether fast sync is enabled (gets disabled if we already have blocks)
    pub(crate) fast_sync: Arc<AtomicU32>,
    /// Flag whether fast sync should operate on top of the snap protocol
    pub(crate) snap_sync: AtomicU32,
    /// Flag whether we're considered synchronised (enables transaction processing)
    pub(crate) accept_txs: Arc<AtomicU32>,
    /// Not in Go: the number of blocks the block fetcher imported (propagated blocks)
    pub(crate) fetcher_imports: Arc<AtomicU64>,
    /// Not in Go: the number of sync cycles (`doSync` calls) run so far
    pub(crate) sync_cycles: AtomicU64,

    /// Block number for the sync progress validator to cross reference
    pub(crate) checkpoint_number: u64,
    /// Block hash for the sync progress validator to cross reference
    pub(crate) checkpoint_hash: Hash,
    /// Go `syncChallengeTimeout` (a package variable in Go), in milliseconds
    pub(crate) sync_challenge_timeout_ms: AtomicU64,

    pub(crate) database: Arc<dyn Database>,
    pub(crate) txpool: Arc<dyn TxPool>,
    pub(crate) peer_txpool: Arc<dyn PeerTxPool>,
    pub(crate) chain: Arc<BlockChain>,
    pub(crate) max_peers: AtomicUsize,

    pub downloader: Arc<Downloader>,
    pub(crate) block_fetcher: Arc<BlockFetcher>,
    pub(crate) tx_fetcher: Arc<TxFetcher>,
    pub peers: PeerSet,

    pub(crate) txs_sub: Mutex<Option<Subscription<NewTxsEvent>>>,
    mined_blocks: Mutex<Option<(Receiver<NewMinedBlockEvent>, Subscription<NewMinedBlockEvent>)>>,
    mined_sub: Mutex<Option<Subscription<NewMinedBlockEvent>>>,

    pub(crate) authorization_list: HashMap<u64, Hash>,

    // channels for fetcher, syncer, txsyncLoop
    pub(crate) txsync_tx: mpsc::Sender<TxSync>,
    pub(crate) txsync_rx: Mutex<Option<mpsc::Receiver<TxSync>>>,
    pub(crate) quit_sync: Signal,

    pub(crate) peer_event_tx: mpsc::Sender<()>,
    pub(crate) peer_event_rx: Mutex<Option<mpsc::Receiver<()>>>,

    pub(crate) tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    pub(crate) peer_wg: Arc<WaitGroup>,

    // Quorum
    pub(crate) raft_mode: bool,
    pub(crate) engine: Arc<dyn Engine>,
    consensus_handler: Option<Arc<dyn ConsensusHandler>>,
    consensus_algorithm: ConsensusAlgorithm,
    quorum_protocol: Option<quorum_consensus::Protocol>,
    pub(crate) sync_status_hook: Option<Arc<dyn Fn() + Send + Sync>>,

    /// Quorum qlight: set when this handler is the qlight client's (`newQLightClientHandler`)
    pub(crate) qlight_client: std::sync::OnceLock<crate::handler_qlight::QLightClient>,
    /// Quorum qlight: set when this handler is the qlight server's (`newQLightServerHandler`)
    pub(crate) qlight_server: std::sync::OnceLock<crate::handler_qlight::QLightServer>,

    pub(crate) rt: Handle,
}

impl Handler {
    /// Go `newHandler`: returns a handler for all Ethereum chain management protocol. Must be
    /// called from within a tokio runtime (the downloader starts its QoS tuner).
    pub fn new(config: HandlerConfig) -> Result<Arc<Handler>> {
        let rt = Handle::current();
        let h = Arc::new_cyclic(|weak: &Weak<Handler>| {
            let fast_sync = Arc::new(AtomicU32::new(0));
            let accept_txs = Arc::new(AtomicU32::new(0));
            let fetcher_imports = Arc::new(AtomicU64::new(0));
            let mut snap_sync = 0;

            if config.sync == SyncMode::FULL_SYNC {
                // The database seems empty as the current block is the genesis. Yet the fast
                // block is ahead, so fast sync was enabled for this node at a certain point.
                // The scenarios where this can happen is
                // * if the user manually (or via a bad block) rolled back a fast sync node
                //   below the sync point.
                // * the last fast sync is not finished while user specifies a full sync this
                //   time. But we don't have any recent state for full sync.
                // In these cases however it's safe to reenable fast sync.
                let (full_block, fast_block) = (config.chain.current_block(), config.chain.current_fast_block());
                if full_block.number_u64() == 0 && fast_block.number_u64() > 0 {
                    fast_sync.store(1, Ordering::SeqCst);
                    quorum_log::warn!("Switch sync mode from full sync to fast sync");
                }
            } else if config.chain.current_block().number_u64() > 0 {
                // Print warning log if database is not empty to run fast sync.
                quorum_log::warn!("Switch sync mode from fast sync to full sync");
            } else {
                // If fast sync was requested and our database is empty, grant it
                fast_sync.store(1, Ordering::SeqCst);
                if config.sync == SyncMode::SNAP_SYNC {
                    snap_sync = 1;
                }
            }
            // If we have trusted checkpoints, enforce them on the chain
            let (mut checkpoint_number, mut checkpoint_hash) = (0, Hash::default());
            if let Some(cp) = &config.checkpoint {
                checkpoint_number = (cp.section_index + 1) * quorum_params::CHT_FREQUENCY - 1;
                checkpoint_hash = cp.section_head;
            }
            // Construct the downloader (long sync). The state bloom of Go's fast sync is not
            // ported together with the state sync.
            let drop_peer: downloader::PeerDropFn = {
                let (w, rt) = (weak.clone(), rt.clone());
                Arc::new(move |id: &str| {
                    if let Some(h) = w.upgrade() {
                        let id = id.to_string();
                        rt.spawn(async move { h.remove_peer(&id).await });
                    }
                })
            };
            let downloader = match &config.sync_status_hook {
                Some(hook) => Downloader::new_with_sync_status_hook(checkpoint_number, config.database.clone(), None, config.chain.clone(), Some(drop_peer), hook.clone()),
                None => Downloader::new(checkpoint_number, config.database.clone(), None, config.chain.clone(), Some(drop_peer)),
            };

            // Construct the fetcher (short sync)
            let chain = config.chain.clone();
            let validator = {
                let chain = chain.clone();
                Arc::new(move |header: &quorum_types::Header| chain.engine().verify_header(&*chain, header, true))
            };
            let heighter = {
                let chain = chain.clone();
                Arc::new(move || chain.current_block().number_u64())
            };
            let inserter = {
                let (chain, fast_sync, accept_txs, fetcher_imports) = (chain.clone(), fast_sync.clone(), accept_txs.clone(), fetcher_imports.clone());
                Arc::new(move |blocks: Vec<Arc<Block>>| {
                    // If sync hasn't reached the checkpoint yet, deny importing weird blocks.
                    //
                    // Ideally we would also compare the head block's timestamp and similarly
                    // reject the propagated block if the head is too old. Unfortunately there
                    // is a corner case when starting new networks, where the genesis might be
                    // ancient (0 unix) which would prevent full nodes from accepting it.
                    if chain.current_block().number_u64() < checkpoint_number {
                        quorum_log::warn!("Unsynced yet, discarded propagated block", "number" => blocks[0].number_u64(), "hash" => format!("{:#x}", blocks[0].hash()));
                        return (0, Ok(()));
                    }
                    // If fast sync is running, deny importing weird blocks. This is a
                    // problematic clause when starting up a new network, because fast-syncing
                    // miners might not accept each others' blocks until a restart.
                    // Unfortunately we haven't figured out a way yet where nodes can decide
                    // unilaterally whether the network is new or not. This should be fixed if
                    // we figure out a solution.
                    if fast_sync.load(Ordering::SeqCst) == 1 {
                        quorum_log::warn!("Fast syncing, discarded propagated block", "number" => blocks[0].number_u64(), "hash" => format!("{:#x}", blocks[0].hash()));
                        return (0, Ok(()));
                    }
                    let (n, r) = chain.insert_chain(&blocks);
                    match r {
                        Ok(()) => {
                            accept_txs.store(1, Ordering::SeqCst); // Mark initial sync done on any fetcher import
                            fetcher_imports.fetch_add(n as u64, Ordering::SeqCst);
                            (n, Ok(()))
                        }
                        Err(e) => (n, Err(e.to_string())),
                    }
                })
            };
            let cb = BlockFetcherCallbacks {
                // Go passes nil: only the light fetcher uses it
                get_header: Arc::new(|_| None),
                get_block: { let chain = chain.clone(); Arc::new(move |hash: &Hash| chain.get_block_by_hash(hash)) },
                verify_header: validator,
                broadcast_block: { let w = weak.clone(); Arc::new(move |block, propagate| if let Some(h) = w.upgrade() { h.broadcast_block(&block, propagate) }) },
                chain_height: heighter,
                // Go passes nil: only the light fetcher uses it
                insert_headers: Arc::new(|_| (0, Err("light fetcher is not supported".to_string()))),
                insert_chain: inserter,
                drop_peer: { let w = weak.clone(); let rt = rt.clone(); Arc::new(move |id: &str| if let Some(h) = w.upgrade() { let id = id.to_string(); rt.spawn(async move { h.remove_peer(&id).await }); }) },
            };
            let block_fetcher = BlockFetcher::new(false, cb);

            let fetch_tx = {
                let w = weak.clone();
                Arc::new(move |peer: &str, hashes: Vec<Hash>| -> BoxFuture<'static, std::result::Result<(), String>> {
                    let p = w.upgrade().and_then(|h| h.peers.peer(peer));
                    Box::pin(async move {
                        match p {
                            None => Err("unknown peer".to_string()),
                            Some(p) => p.peer.request_txs(hashes).await.map_err(|e| e.to_string()),
                        }
                    })
                })
            };
            let tx_fetcher = {
                let (has, add) = (config.tx_pool.clone(), config.tx_pool.clone());
                TxFetcher::new(Arc::new(move |h: &Hash| has.has(h)), Arc::new(move |txs| add.add_remotes(txs)), fetch_tx)
            };

            let (txsync_tx, txsync_rx) = mpsc::channel(1);
            let (peer_event_tx, peer_event_rx) = mpsc::channel(1);
            Handler {
                network_id: config.network,
                fork_filter: forkid::new_filter(config.chain.clone()),
                fast_sync,
                snap_sync: AtomicU32::new(snap_sync),
                accept_txs,
                fetcher_imports,
                sync_cycles: AtomicU64::new(0),
                checkpoint_number,
                checkpoint_hash,
                sync_challenge_timeout_ms: AtomicU64::new(SYNC_CHALLENGE_TIMEOUT.as_millis() as u64),
                database: config.database.clone(),
                peer_txpool: Arc::new(PeerTxPoolAdapter(config.tx_pool.clone())),
                txpool: config.tx_pool.clone(),
                chain: config.chain.clone(),
                max_peers: AtomicUsize::new(0),
                downloader,
                block_fetcher,
                tx_fetcher,
                peers: PeerSet::new(),
                txs_sub: Mutex::new(None),
                mined_blocks: Mutex::new(config.mined_blocks),
                mined_sub: Mutex::new(None),
                authorization_list: config.authorization_list,
                txsync_tx,
                txsync_rx: Mutex::new(Some(txsync_rx)),
                quit_sync: Signal::new(),
                peer_event_tx,
                peer_event_rx: Mutex::new(Some(peer_event_rx)),
                tasks: Mutex::new(Vec::new()),
                peer_wg: Arc::new(WaitGroup::default()),
                raft_mode: config.raft_mode,
                engine: config.chain.engine().clone(),
                consensus_handler: config.consensus_handler,
                consensus_algorithm: config.consensus_algorithm,
                quorum_protocol: config.quorum_protocol,
                sync_status_hook: config.sync_status_hook,
                qlight_client: std::sync::OnceLock::new(),
                qlight_server: std::sync::OnceLock::new(),
                rt: rt.clone(),
            }
        });
        // Quorum
        if let Some(handler) = &h.consensus_handler {
            handler.set_broadcaster(Arc::new(HandlerBroadcaster { handler: Arc::downgrade(&h), rt: h.rt.clone() }));
        }
        Ok(h)
    }

    /// Go `ethHandler.AcceptTxs`.
    pub fn accept_txs(&self) -> bool {
        self.accept_txs.load(Ordering::SeqCst) == 1
    }

    /// Not in Go: the number of blocks imported through the block fetcher, i.e. blocks that
    /// arrived by propagation or announcement rather than through the downloader.
    pub fn fetcher_imports(&self) -> u64 {
        self.fetcher_imports.load(Ordering::SeqCst)
    }

    /// Not in Go: the number of sync cycles (`doSync` calls) started so far.
    pub fn sync_cycles(&self) -> u64 {
        self.sync_cycles.load(Ordering::SeqCst)
    }

    /// Go `atomic.StoreUint32(&h.acceptTxs, 1)`: marks the handler as synchronised so that it
    /// processes incoming transactions. `Ethereum.StartMining` does this when the miner was not
    /// running (a validator that has not imported a block from a peer yet would otherwise drop
    /// gossiped txs).
    pub fn set_accept_txs(&self) {
        self.accept_txs.store(1, Ordering::SeqCst);
    }

    /// Go `syncChallengeTimeout = d` (the checkpoint challenge test lowers it).
    pub fn set_sync_challenge_timeout(&self, d: Duration) {
        self.sync_challenge_timeout_ms.store(d.as_millis() as u64, Ordering::SeqCst);
    }

    /// Go `h.engine`.
    pub fn engine(&self) -> &Arc<dyn Engine> {
        &self.engine
    }

    /// Go `h.chain`.
    pub fn chain(&self) -> &Arc<BlockChain> {
        &self.chain
    }

    /// Whether fast sync is (still) enabled.
    pub fn fast_sync_enabled(&self) -> bool {
        self.fast_sync.load(Ordering::SeqCst) == 1
    }

    /// Go `runEthPeer`: registers an eth peer into the joint eth/snap peerset, adds it to
    /// various subsistems and starts handling messages.
    pub async fn run_eth_peer(self: &Arc<Self>, peer: Arc<EthProtoPeer>, handler: EthRunHandler) -> Result<()> {
        // If the peer has a `snap` extension, wait for it to connect so we can have a uniform
        // initialization/teardown mechanism
        let snap = match self.peers.wait_snap_extension(&peer).await {
            Ok(s) => s,
            Err(e) => {
                quorum_log::error!("Snapshot extension barrier failed", "peer" => short_id(peer.id()), "err" => e.to_string());
                return Err(e.into());
            }
        };
        // TODO(karalabe): Not sure why this is needed
        if !self.handle_peer_event().await {
            return Err(Error::Disc(DiscReason::DiscQuitting));
        }
        let _peer_wg = self.peer_wg.add();

        // Execute the Ethereum handshake
        let genesis = self.chain.genesis();
        let head = self.chain.current_header();
        let hash = head.hash();
        let number = ethp::header_number(&head);
        let td = self.chain.get_td(&hash, number).unwrap_or_default();
        let fork_id = forkid::new_id(self.chain.config(), &genesis.hash(), ethp::header_number(&self.chain.current_header()));
        if let Err(e) = peer.handshake(self.network_id, td, hash, genesis.hash(), fork_id, &self.fork_filter).await {
            quorum_log::debug!("Ethereum handshake failed", "peer" => short_id(peer.id()), "err" => e.to_string());

            // Quorum
            // When the Handshake() returns an error, the Run method corresponding to `eth`
            // protocol returns with the error, causing the peer to drop, signal subprotocol as
            // well to exit the `Run` method.
            // (Go blocks on the send; the channel has room for one value, a second value can
            // only be there if `Disconnect` already signalled, in which case Go would hang the
            // peer forever. Here the send never blocks.)
            peer.peer.eth_peer_disconnected.try_send();
            // End Quorum
            return Err(e);
        }
        let mut reject = false; // reserved peer slots
        if self.snap_sync.load(Ordering::SeqCst) == 1 && snap.is_none() {
            // If we are running snap-sync, we want to reserve roughly half the peer slots for
            // peers supporting the snap protocol. The logic here is; we only allow up to 5 more
            // non-snap peers than snap-peers.
            let (all, snp) = (self.peers.len(), self.peers.snap_len());
            if all > snp + 5 + snp {
                reject = true;
            }
        }
        // Ignore maxPeers if this is a trusted peer
        if !peer.peer.info().network.trusted && (reject || self.peers.len() >= self.max_peers.load(Ordering::SeqCst)) {
            return Err(Error::Disc(DiscReason::DiscTooManyPeers));
        }
        quorum_log::debug!("Ethereum peer connected", "peer" => short_id(peer.id()), "name" => peer.peer.name());

        // Register the peer locally
        if let Err(e) = self.peers.register_peer(peer.clone(), snap.clone()) {
            quorum_log::error!("Ethereum peer registration failed", "peer" => short_id(peer.id()), "err" => e.to_string());

            // Quorum
            // When the Register() returns an error, the Run method corresponding to `eth`
            // protocol returns with the error, causing the peer to drop, signal subprotocol as
            // well to exit the `Run` method
            peer.peer.eth_peer_disconnected.try_send();
            // End Quorum
            return Err(e.into());
        }
        // Quorum: changed by https://github.com/bnb-chain/bsc/pull/856
        struct Unregister(Arc<Handler>, String);
        impl Drop for Unregister {
            fn drop(&mut self) {
                self.0.unregister_peer(&self.1);
            }
        }
        let _unregister = Unregister(self.clone(), peer.id().to_string());

        let p = match self.peers.peer(peer.id()) {
            Some(p) => p,
            None => return Err(Error::msg("peer dropped during handling")),
        };
        // Register the peer in the downloader. If the downloader considers it banned, we
        // disconnect
        if let Err(e) = self.downloader.register_peer(peer.id(), peer.version(), peer.clone()) {
            quorum_log::error!("Failed to register peer in eth syncer", "peer" => short_id(peer.id()), "err" => e.to_string());
            return Err(Error::msg(e.to_string()));
        }
        if let Some(snap) = &snap {
            if let Err(e) = self.downloader.snap_syncer.register(snap.clone()) {
                quorum_log::error!("Failed to register peer in snap syncer", "peer" => short_id(peer.id()), "err" => e.as_str());
                return Err(Error::msg(e));
            }
        }
        self.handle_peer_event().await;

        // Propagate existing transactions. new transactions appearing after this will be sent
        // via broadcasts.
        self.sync_transactions(&peer).await;

        // If we have a trusted CHT, reject all peers below that (avoid fast sync eclipse)
        struct StopSyncDrop(Arc<crate::peerset::EthPeer>);
        impl Drop for StopSyncDrop {
            fn drop(&mut self) {
                self.0.stop_sync_drop();
            }
        }
        let mut _sync_drop_guard = None;
        if self.checkpoint_hash != Hash::default() {
            // Request the peer's checkpoint header for chain height/weight validation
            peer.request_headers_by_number(self.checkpoint_number, 1, 0, false).await?;
            // Start a timer to disconnect if the peer doesn't reply in time
            let (h, id, ep) = (self.clone(), peer.id().to_string(), peer.clone());
            p.set_sync_drop(crate::peerset::SyncDrop::start(Duration::from_millis(self.sync_challenge_timeout_ms.load(Ordering::SeqCst)), async move {
                quorum_log::warn!("Checkpoint challenge timed out, dropping", "peer" => short_id(&id), "addr" => format!("{:?}", ep.peer.remote_addr()), "type" => ep.peer.name());
                h.remove_peer(&id).await;
            }));
            // Make sure it's cleaned up if the peer dies off
            _sync_drop_guard = Some(StopSyncDrop(p.clone()));
        }
        // If we have any explicit authorized block hashes, request them
        for number in self.authorization_list.keys() {
            peer.request_headers_by_number(*number, 1, 0, false).await?;
        }

        // Quorum notify other subprotocols that the eth peer is ready, and has been added to
        // the peerset.
        peer.peer.eth_peer_registered.try_send();
        // Quorum

        // Handle incoming messages until the connection is torn down
        handler(peer).await
    }

    /// Go `runSnapExtension`: registers a `snap` peer into the joint eth/snap peerset and
    /// starts handling inbound messages. As `snap` is only a satellite protocol to `eth`, all
    /// subsystem registrations and lifecycle management will be done by the main `eth` handler
    /// to prevent strange races.
    pub async fn run_snap_extension(self: &Arc<Self>, peer: Arc<snap::Peer>, handler: snap::Handler) -> Result<()> {
        let _peer_wg = self.peer_wg.add();

        if let Err(e) = self.peers.register_snap_extension(peer.clone()) {
            quorum_log::error!("Snapshot extension registration failed", "peer" => short_id(peer.id()), "err" => e.to_string());
            return Err(e.into());
        }
        handler(peer).await
    }

    /// Go `removePeer`: requests disconnection of a peer.
    pub async fn remove_peer(&self, id: &str) {
        if let Some(peer) = self.peers.peer(id) {
            // Hard disconnect at the networking layer. Handler will get an EOF and terminate
            // the peer. defer unregisterPeer will do the cleanup task after then.
            peer.peer.peer.disconnect(DiscReason::DiscUselessPeer).await;
        }
    }

    /// Go `unregisterPeer`: removes a peer from the downloader, fetchers and main peer set.
    pub fn unregister_peer(&self, id: &str) {
        // Abort if the peer does not exist
        let peer = match self.peers.peer(id) {
            Some(p) => p,
            None => {
                quorum_log::error!("Ethereum peer removal failed", "peer" => short_id(id), "err" => PeerSetError::NotRegistered.to_string());
                return;
            }
        };
        // Remove the `eth` peer if it exists
        quorum_log::debug!("Removing Ethereum peer", "peer" => short_id(id), "snap" => peer.snap_ext.is_some());

        // Remove the `snap` extension if it exists
        if peer.snap_ext.is_some() {
            let _ = self.downloader.snap_syncer.unregister(id);
        }
        let _ = self.downloader.unregister_peer(id);
        let _ = self.tx_fetcher.drop_peer(id);

        if let Err(e) = self.peers.unregister_peer(id) {
            quorum_log::error!("Ethereum peer removal failed", "peer" => short_id(id), "err" => e.to_string());
        }
    }

    /// Go `Start`.
    pub fn start(self: &Arc<Self>, max_peers: usize) {
        self.max_peers.store(max_peers, Ordering::SeqCst);
        let mut tasks = self.tasks.lock().unwrap();

        // broadcast transactions
        if let Some((rx, sub)) = self.txpool.subscribe_new_txs_event() {
            *self.txs_sub.lock().unwrap() = Some(sub);
            let h = self.clone();
            tasks.push(tokio::task::spawn_blocking(move || h.tx_broadcast_loop(rx)));
        }

        // Quorum
        if !self.raft_mode {
            // broadcast mined blocks
            if let Some((rx, sub)) = self.mined_blocks.lock().unwrap().take() {
                *self.mined_sub.lock().unwrap() = Some(sub);
                let h = self.clone();
                tasks.push(tokio::task::spawn_blocking(move || h.mined_broadcast_loop(rx)));
            }
        } else {
            // We set this immediately in raft mode to make sure the miner never drops incoming
            // txes. Raft mode doesn't use the fetcher or downloader, and so this would never be
            // set otherwise.
            self.accept_txs.store(1, Ordering::SeqCst);
        }
        // End Quorum

        // start sync handlers
        let (h1, h2) = (self.clone(), self.clone());
        let rx = self.peer_event_rx.lock().unwrap().take().expect("handler started twice");
        tasks.push(tokio::spawn(async move { h1.chain_sync_loop(rx).await }));
        let rx = self.txsync_rx.lock().unwrap().take().expect("handler started twice");
        tasks.push(tokio::spawn(async move { h2.txsync_loop64(rx).await }));
    }

    /// Go `Stop`.
    pub async fn stop(self: &Arc<Self>) {
        // quits txBroadcastLoop
        if let Some(s) = self.txs_sub.lock().unwrap().take() {
            s.unsubscribe();
        }
        // quorum - ensure raft stops cleanly: quits blockBroadcastLoop
        if let Some(s) = self.mined_sub.lock().unwrap().take() {
            s.unsubscribe();
        }
        // Quorum qlight server: quits newBlockBroadcastLoop
        if let Some(q) = self.qlight_server.get() {
            q.unsubscribe_head();
        }

        // Quit chainSync and txsync64. After this is done, no new peers will be accepted.
        self.quit_sync.fire();
        let tasks: Vec<_> = std::mem::take(&mut *self.tasks.lock().unwrap());
        for t in tasks {
            let _ = t.await;
        }
        // Disconnect existing sessions. This also closes the gate for any new registrations on
        // the peer set. sessions which are already established but not added to h.peers yet
        // will exit when they try to register.
        self.peers.close().await;
        self.peer_wg.wait().await;

        quorum_log::info!("Ethereum protocol stopped");
    }

    /// Go `Enqueue` (Quorum).
    pub fn enqueue(&self, id: &str, block: Arc<Block>) {
        let _ = self.block_fetcher.enqueue(id, block);
    }

    /// Go `BroadcastBlock`: will either propagate a block to a subset of its peers, or will
    /// only announce its availability (depending what's requested).
    pub fn broadcast_block(&self, block: &Arc<Block>, propagate: bool) {
        // Quorum qlight client: Go's `BroadcastBlockQLightClient` does nothing
        if self.qlight_client.get().is_some() {
            return;
        }
        let hash = block.hash();
        let peers = self.peers.peers_without_block(&hash);

        // If propagation is requested, send to a subset of the peer
        if propagate {
            // Calculate the TD of the block (it's not imported yet, so block.Td is not valid)
            let td = match block.number_u64().checked_sub(1).and_then(|n| self.chain.get_block(&block.parent_hash(), n).map(|_| n)) {
                Some(n) => block.difficulty() + self.chain.get_td(&block.parent_hash(), n).unwrap_or_default(),
                None => {
                    quorum_log::error!("Propagating dangling block", "number" => block.number_u64(), "hash" => format!("{:#x}", hash));
                    return;
                }
            };
            // Send the block to a subset of our peers
            let n = (peers.len() as f64).sqrt() as usize;
            for peer in &peers[..n] {
                peer.peer.async_send_new_block(block.clone(), td);
            }
            quorum_log::trace!("Propagated block", "hash" => format!("{:#x}", hash), "recipients" => n);
            return;
        }
        // Otherwise if the block is indeed in out own chain, announce it
        if self.chain.has_block(&hash, block.number_u64()) {
            for peer in &peers {
                peer.peer.async_send_new_block_hash(block.clone());
            }
            quorum_log::trace!("Announced block", "hash" => format!("{:#x}", hash), "recipients" => peers.len());
        }
    }

    /// Go `BroadcastTransactions`: will propagate a batch of transactions to all peers which
    /// are not known to already have the given transaction (Quorum: to all peers, not a square
    /// root of them). Go loops over the resulting set twice (a Quorum merge leftover), which
    /// is reproduced.
    pub async fn broadcast_transactions(&self, txs: &[Arc<Transaction>]) {
        let (mut anno_count, mut anno_peers, mut direct_count, mut direct_peers) = (0usize, 0usize, 0usize, 0usize);

        // Set peer->hash to transfer directly (in first-seen peer order)
        let mut txset: Vec<(Arc<crate::peerset::EthPeer>, Vec<Hash>)> = Vec::new();
        let annos: Vec<(Arc<crate::peerset::EthPeer>, Vec<Hash>)> = Vec::new();

        // Broadcast transactions to a batch of peers not knowing about it
        // NOTE: Raft-based consensus currently assumes that geth broadcasts transactions to
        // all peers in the network.
        for tx in txs {
            let hash = tx.hash();
            let peers = self.peers.peers_without_transaction(&hash);
            // Quorum changes for broadcasting to all peers not only Sqrt
            for peer in &peers {
                match txset.iter_mut().find(|(p, _)| p.id() == peer.id()) {
                    Some((_, hashes)) => hashes.push(hash),
                    None => txset.push((peer.clone(), vec![hash])),
                }
            }
            quorum_log::trace!("Broadcast transaction", "hash" => format!("{:#x}", hash), "recipients" => peers.len());
        }
        for (peer, hashes) in &txset {
            direct_peers += 1;
            direct_count += hashes.len();
            peer.peer.async_send_transactions(hashes.clone()).await;
        }
        for (peer, hashes) in &txset {
            direct_peers += 1;
            direct_count += hashes.len();
            peer.peer.async_send_transactions(hashes.clone()).await;
        }
        for (peer, hashes) in &annos {
            anno_peers += 1;
            anno_count += hashes.len();
            peer.peer.async_send_pooled_transaction_hashes(hashes.clone()).await;
        }
        quorum_log::debug!("Transaction broadcast", "txs" => txs.len(), "announce packs" => anno_peers, "announced hashes" => anno_count, "tx packs" => direct_peers, "broadcast txs" => direct_count);
    }

    /// Go `minedBroadcastLoop`: sends mined blocks to connected peers.
    fn mined_broadcast_loop(self: Arc<Self>, rx: Receiver<NewMinedBlockEvent>) {
        while let Ok(ev) = rx.recv() {
            self.broadcast_block(&ev.block, true); // First propagate block to peers
            self.broadcast_block(&ev.block, false); // Only then announce to the rest
        }
    }

    /// Go `txBroadcastLoop`: announces new transactions to connected peers.
    pub(crate) fn tx_broadcast_loop(self: Arc<Self>, rx: Receiver<NewTxsEvent>) {
        while let Ok(ev) = rx.recv() {
            self.rt.block_on(self.broadcast_transactions(&ev.txs));
        }
    }

    /// Go `NodeInfo`: retrieves some protocol metadata about the running host node.
    pub fn node_info(&self) -> serde_json::Value {
        let current_block = self.chain.current_block();
        // Quorum: changes done to fetch maxCodeSize dynamically based on the maxCodeSizeConfig
        // changes. (Go mutates the shared chain config; here a copy is reported.)
        let mut chain_config = (**self.chain.config()).clone();
        chain_config.max_code_size = (chain_config.get_max_code_size(&U256::from(current_block.number_u64())) / 1024) as u64;

        serde_json::json!({
            "network": self.network_id,
            "difficulty": big_json(&self.chain.get_td(&current_block.hash(), current_block.number_u64()).unwrap_or_default()),
            "genesis": format!("{:#x}", self.chain.genesis().hash()),
            "config": serde_json::to_value(&chain_config).unwrap_or(serde_json::Value::Null),
            "head": format!("{:#x}", current_block.hash()),
            "consensus": self.get_consensus_algorithm(),
        })
    }

    /// Go `getConsensusAlgorithm` (Quorum).
    pub fn get_consensus_algorithm(&self) -> &'static str {
        if self.raft_mode {
            // raft does not use consensus interface
            return "raft";
        }
        match self.consensus_algorithm {
            ConsensusAlgorithm::Istanbul => "istanbul",
            ConsensusAlgorithm::Clique => "clique",
            ConsensusAlgorithm::Ethash => "ethash",
            ConsensusAlgorithm::Unknown => "unknown",
        }
    }

    /// Go `FindPeers` (Quorum): retrieves the connected peers whose node address is a target.
    pub fn find_peers(&self, targets: &HashMap<Address, bool>) -> HashMap<Address, Arc<dyn quorum_consensus::Peer>> {
        let mut m: HashMap<Address, Arc<dyn quorum_consensus::Peer>> = HashMap::new();
        for p in self.peers.all() {
            // Go dereferences the public key unchecked; a node without one is skipped here
            let Some(pub_key) = p.peer.peer.node().pubkey() else { continue };
            let addr = quorum_crypto::pubkey_to_address(&pub_key);
            if targets.get(&addr).copied().unwrap_or(false) {
                m.insert(addr, Arc::new(ConsensusPeer { peer: p.peer.clone(), rt: self.rt.clone() }));
            }
        }
        m
    }

    /// Go `Ethereum.Protocols` (without the qlight client): the `eth` protocols, `snap` if
    /// enabled, and the Quorum consensus sub-protocol if the engine has one other than `eth`.
    pub fn protocols(self: &Arc<Self>, dnsdisc: Option<Arc<dyn NodeIterator>>, snap_dnsdisc: Option<Box<dyn NodeIterator>>, snap_enabled: bool) -> Result<Vec<Protocol>> {
        let backend: Arc<dyn EthBackendTrait> = Arc::new(EthBackend(self.clone()));
        let mut protos = ethp::make_protocols(backend.clone(), self.network_id, dnsdisc.clone());
        if snap_enabled {
            protos.extend(snap::make_protocols(Arc::new(SnapBackend(self.clone())), snap_dnsdisc));
        }
        // /Quorum
        // add additional quorum consensus protocol if set and if not set to "eth", e.g. istanbul
        if let Some(qp) = self.quorum_protocol.clone() {
            if !qp.name.is_empty() && qp.name != ethp::PROTOCOL_NAME {
                protos.extend(self.quorum_consensus_protocols(&qp, backend, self.network_id, dnsdisc)?);
            }
        }
        // /end Quorum
        Ok(protos)
    }

    /// Go `quorumConsensusProtocols`. Where Go panics on a missing length, this returns an
    /// error.
    pub fn quorum_consensus_protocols(self: &Arc<Self>, qp: &quorum_consensus::Protocol, backend: Arc<dyn EthBackendTrait>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>) -> Result<Vec<Protocol>> {
        let mut protos = Vec::with_capacity(qp.versions.len());
        for &vsn in &qp.versions {
            let Some(&length) = qp.lengths.get(&vsn) else {
                return Err(Error::msg(if is_legacy_protocol(&qp.name, vsn) { "makeProtocol for unknown version" } else { "makeQuorumConsensusProtocol for unknown version" }));
            };
            // if we have a legacy protocol, e.g. istanbul/99, istanbul/64 then the protocol
            // handler is will be the "eth" protocol handler, and the subprotocol "eth" will not
            // be used, but rather the legacy subprotocol will handle both eth messages and
            // consensus messages.
            if is_legacy_protocol(&qp.name, vsn) {
                protos.push(self.make_legacy_protocol(&qp.name, vsn, length, backend.clone(), network, dnsdisc.clone()));
            } else {
                protos.push(self.make_quorum_consensus_protocol(&qp.name, vsn, length, backend.clone(), network, dnsdisc.clone()));
            }
        }
        Ok(protos)
    }

    fn finish_protocol(&self, mut proto: Protocol, backend: &Arc<dyn EthBackendTrait>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>) -> Protocol {
        let b = backend.clone();
        proto.node_info = Some(Arc::new(move || ethp::node_info(&b.chain(), network)));
        let b = backend.clone();
        proto.peer_info = Some(Arc::new(move |id| b.peer_info(id)));
        proto.attributes = vec![Arc::new(ethp::discovery::current_enr_entry(&backend.chain()))];
        proto.dial_candidates = dnsdisc;
        proto
    }

    /// Go `makeQuorumConsensusProtocol`: similar to `eth.makeProtocol`. Returns the supported
    /// subprotocol to the p2p server. The Run method starts the protocol and is called by the
    /// p2p server. The quorum consensus subprotocol, leverages the peer created and managed by
    /// the "eth" subprotocol. The quorum consensus protocol requires that the "eth" protocol is
    /// running as well.
    pub fn make_quorum_consensus_protocol(self: &Arc<Self>, proto_name: &str, version: u64, length: u64, backend: Arc<dyn EthBackendTrait>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>) -> Protocol {
        quorum_log::debug!("registering qouorum protocol ", "protoName" => proto_name, "version" => version);

        let h = self.clone();
        let name = proto_name.to_string();
        let run = run_fn(move |p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>| {
            let (h, name) = (h.clone(), name.clone());
            // no new peer created, uses the "eth" peer, so no peer management needed.
            //
            // 1. wait for the eth protocol to create and register an eth peer.
            // 2. get the associate eth peer that was registered by he "eth" protocol.
            // 3. add the rw protocol for the quorum subprotocol to the eth peer.
            // 4. start listening for incoming messages.
            // 5. the incoming message will be sent on the quorum specific subprotocol, e.g.
            //    "istanbul/100".
            // 6. send messages to the consensus engine handler.
            // 7. messages to other to other peers listening to the subprotocol can be sent
            //    using the (eth)peer.ConsensusSend() which will write to the protoRW.
            async move {
                // wait for the "eth" protocol to create and register the peer (added to peerset)
                tokio::select! {
                    _ = p.eth_peer_registered.recv() => {
                        // the ethpeer should be registered, try to retrieve it and start the
                        // consensus handler.
                        let id_bytes = p.id().0;
                        let mut p2p_peer_id = hex::encode(&id_bytes[..8]);
                        let mut eth_peer = h.peers.peer(&p2p_peer_id);
                        if eth_peer.is_none() {
                            p2p_peer_id = hex::encode(id_bytes);
                            eth_peer = h.peers.peer(&p2p_peer_id);
                            quorum_log::warn!("full p2p peer", "id" => p2p_peer_id.clone(), "ethPeer" => eth_peer.is_some());
                        }
                        match eth_peer {
                            Some(eth_peer) => {
                                quorum_log::debug!("consensus subprotocol retrieved eth peer from peerset", "ethPeer.id" => p2p_peer_id, "ProtoName" => name);
                                // add the rw protocol for the quorum subprotocol to the eth peer.
                                eth_peer.peer.add_consensus_proto_rw(rw.clone());
                                let peer = EthProtoPeer::new(version as u32, p.clone(), rw.clone(), h.peer_txpool.clone());
                                let r = h.handle_consensus_loop(peer.clone(), rw, None).await;
                                peer.close();
                                r
                            }
                            None => {
                                quorum_log::error!("consensus subprotocol retrieved nil eth peer from peerset", "ethPeer.id" => p2p_peer_id);
                                Err(Error::msg(ERR_ETH_PEER_NIL))
                            }
                        }
                    }
                    _ = p.eth_peer_disconnected.recv() => Err(Error::msg(ERR_ETH_PEER_NOT_REGISTERED)),
                }
            }
        });
        self.finish_protocol(Protocol::new(proto_name, version, length, run), &backend, network, dnsdisc)
    }

    /// Go `makeLegacyProtocol`: basically a copy of the eth makeProtocol, but for legacy
    /// subprotocols, e.g. "istanbul/99" "istabnul/64". If using a legacy protocol then the
    /// "eth" subprotocol should not be available.
    pub fn make_legacy_protocol(self: &Arc<Self>, proto_name: &str, version: u64, length: u64, backend: Arc<dyn EthBackendTrait>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>) -> Protocol {
        quorum_log::debug!("registering a legacy protocol ", "protoName" => proto_name, "version" => version);

        let h = self.clone();
        let b = backend.clone();
        let run = run_fn(move |p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>| {
            let (h, b) = (h.clone(), b.clone());
            async move {
                let peer = EthProtoPeer::new(version as u32, p, rw.clone(), h.peer_txpool.clone());
                let (h2, rw2) = (h.clone(), rw.clone());
                let handler: EthRunHandler = Arc::new(move |peer| {
                    // We pass through the backend so that we can 'handle' messages that we
                    // can't handle
                    let (h, rw, b) = (h2.clone(), rw2.clone(), b.clone());
                    Box::pin(async move { h.handle_consensus_loop(peer, rw, Some(b)).await })
                });
                let r = h.run_eth_peer(peer.clone(), handler).await;
                peer.close();
                r
            }
        });
        self.finish_protocol(Protocol::new(proto_name, version, length, run), &backend, network, dnsdisc)
    }

    /// Go `handleConsensusLoop`.
    pub async fn handle_consensus_loop(self: &Arc<Self>, p: Arc<EthProtoPeer>, proto_rw: Arc<dyn MsgReadWriter>, fall_through_backend: Option<Arc<dyn EthBackendTrait>>) -> Result<()> {
        // Handle incoming messages until the connection is torn down
        loop {
            if let Err(err) = self.handle_consensus(&p, &*proto_rw, fall_through_backend.as_ref()).await {
                // allow the P2P connection to remain active during sync (when the engine is
                // stopped)
                if let ConsensusError::Engine(e) = &err {
                    if *e == quorum_istanbul::errors::ERR_STOPPED_ENGINE() && self.downloader.synchronising() {
                        quorum_log::debug!("Ignoring `stopped engine` consensus error due to active sync.");
                        continue;
                    }
                }
                quorum_log::debug!("Ethereum quorum message handling failed", "err" => err.to_string());
                return Err(err.into());
            }
        }
    }

    /// Go `handleConsensus`.
    async fn handle_consensus(self: &Arc<Self>, p: &Arc<EthProtoPeer>, proto_rw: &dyn MsgReadWriter, fall_through_backend: Option<&Arc<dyn EthBackendTrait>>) -> std::result::Result<(), ConsensusError> {
        // Read the next message from the remote peer (in protoRW), and ensure it's fully
        // consumed
        let msg = proto_rw.read_msg().await?;
        if msg.size > PROTOCOL_MAX_MSG_SIZE {
            return Err(Error::msg(format!("{ERR_MSG_TOO_LARGE}: {} > {}", msg.size, PROTOCOL_MAX_MSG_SIZE)).into());
        }
        let _ = msg.discard();

        // See if the consensus engine protocol can handle this message, e.g. istanbul will
        // check for message is istanbulMsg = 0x11, and NewBlockMsg = 0x07.
        let code = msg.code;
        let handled = self.handle_consensus_msg(p, msg.clone())?;
        if handled {
            quorum_log::debug!("consensus message was handled by consensus engine", "msg" => code);
            return Ok(());
        }

        if let Some(backend) = fall_through_backend {
            quorum_log::trace!("Message not handled by legacy sub-protocol", "msg" => code);
            if let Some(r) = ethp::handle_eth65(backend, p, msg).await {
                quorum_log::debug!("Found eth handler for msg", "msg" => code);
                return r.map_err(Into::into);
            }
        }
        Ok(())
    }

    /// Go `handleConsensusMsg`: offers the message to the engine's `consensus.Handler`.
    fn handle_consensus_msg(&self, p: &Arc<EthProtoPeer>, msg: Msg) -> std::result::Result<bool, ConsensusError> {
        let Some(handler) = &self.consensus_handler else { return Ok(false) };
        // Go dereferences the public key unchecked
        let pub_key = p.peer.node().pubkey().ok_or_else(|| ConsensusError::P2p(Error::msg("peer has no public key")))?;
        let addr = quorum_crypto::pubkey_to_address(&pub_key);
        // an error always comes with handled == true
        handler.handle_msg(addr, msg).map_err(ConsensusError::Engine)
    }
}

/// The error of the consensus message path: the engine's error (compared by identity with the
/// istanbul sentinels) or a p2p error.
#[derive(Debug)]
pub enum ConsensusError {
    Engine(quorum_consensus::Error),
    P2p(Error),
}

impl std::fmt::Display for ConsensusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConsensusError::Engine(e) => e.fmt(f),
            ConsensusError::P2p(e) => e.fmt(f),
        }
    }
}

impl From<Error> for ConsensusError {
    fn from(e: Error) -> Self {
        ConsensusError::P2p(e)
    }
}

impl From<ConsensusError> for Error {
    fn from(e: ConsensusError) -> Error {
        match e {
            ConsensusError::P2p(e) => e,
            ConsensusError::Engine(e) => Error::msg(e.to_string()),
        }
    }
}

/// Go `isLegacyProtocol`: istanbul/64, istanbul/99, clique/63, clique/64 all override the
/// "eth" subprotocol.
pub fn is_legacy_protocol(name: &str, version: u64) -> bool {
    match name {
        "istanbul" => version == 64 || version == 99,
        "clique" => version == 63 || version == 64,
        _ => false,
    }
}

/// Go `short id` of the loggers: `id[:8]`, or the whole id when it is shorter than 16.
pub(crate) fn short_id(id: &str) -> String {
    if id.len() < 16 { id.to_string() } else { id[..8].to_string() }
}

/// Runs a future to completion from a synchronous caller, which is either a plain thread or a
/// worker of the multi-thread runtime.
pub(crate) fn block_on_sync<F: std::future::Future>(rt: &Handle, f: F) -> F::Output {
    if Handle::try_current().is_ok() {
        tokio::task::block_in_place(|| rt.block_on(f))
    } else {
        rt.block_on(f)
    }
}

/// Go `*ethPeer` as a `consensus.Peer` (Quorum): sends the consensus messages of the engine.
pub struct ConsensusPeer {
    peer: Arc<EthProtoPeer>,
    rt: Handle,
}

impl ConsensusPeer {
    pub fn new(peer: Arc<EthProtoPeer>, rt: Handle) -> ConsensusPeer {
        ConsensusPeer { peer, rt }
    }
}

impl quorum_consensus::Peer for ConsensusPeer {
    fn send(&self, _msgcode: u64, _data: &dyn quorum_rlp::Encodable) -> std::result::Result<(), quorum_consensus::Error> {
        // Go: `panic("implement me")`
        Err(quorum_consensus::Error::msg("implement me"))
    }

    fn send_consensus(&self, msgcode: u64, data: &dyn quorum_rlp::Encodable) -> std::result::Result<(), quorum_consensus::Error> {
        block_on_sync(&self.rt, self.peer.send_consensus(msgcode, data)).map_err(|e| quorum_consensus::Error::msg(e.to_string()))
    }

    fn send_qbft_consensus(&self, msgcode: u64, payload: &[u8]) -> std::result::Result<(), quorum_consensus::Error> {
        block_on_sync(&self.rt, self.peer.send_qbft_consensus(msgcode, payload)).map_err(|e| quorum_consensus::Error::msg(e.to_string()))
    }
}

/// Go `handler` as a `consensus.Broadcaster` (Quorum). Holds the handler weakly: the engine and
/// the handler reference each other.
pub struct HandlerBroadcaster {
    handler: Weak<Handler>,
    #[allow(dead_code)]
    rt: Handle,
}

impl HandlerBroadcaster {
    pub fn new(handler: &Arc<Handler>) -> HandlerBroadcaster {
        HandlerBroadcaster { handler: Arc::downgrade(handler), rt: handler.rt.clone() }
    }
}

impl Broadcaster for HandlerBroadcaster {
    fn enqueue(&self, id: &str, block: Arc<Block>) {
        if let Some(h) = self.handler.upgrade() {
            h.enqueue(id, block);
        }
    }

    fn find_peers(&self, addrs: &HashMap<Address, bool>) -> HashMap<Address, Arc<dyn quorum_consensus::Peer>> {
        match self.handler.upgrade() {
            Some(h) => h.find_peers(addrs),
            None => HashMap::new(),
        }
    }
}

/// Go `ethHandler`: the `eth.Backend` of the handler.
#[derive(Clone)]
pub struct EthBackend(pub Arc<Handler>);

impl EthBackendTrait for EthBackend {
    fn chain(&self) -> Arc<BlockChain> {
        self.0.chain.clone()
    }

    fn state_bloom(&self) -> Option<Arc<dyn StateBloom>> {
        None
    }

    fn tx_pool(&self) -> Arc<dyn PeerTxPool> {
        self.0.peer_txpool.clone()
    }

    fn accept_txs(&self) -> bool {
        self.0.accept_txs()
    }

    fn run_peer(&self, peer: Arc<EthProtoPeer>, handler: EthRunHandler) -> BoxFuture<'_, Result<()>> {
        let h = self.0.clone();
        Box::pin(async move { h.run_eth_peer(peer, handler).await })
    }

    fn peer_info(&self, id: ID) -> Option<serde_json::Value> {
        self.0.peers.peer(&id.to_string()).map(|p| p.info().to_json())
    }

    fn handle(&self, peer: Arc<EthProtoPeer>, packet: Packet) -> BoxFuture<'_, Result<()>> {
        let h = self.0.clone();
        Box::pin(async move { h.handle_packet(peer, packet).await })
    }
}

/// Go `snapHandler`: the `snap.Backend` of the handler.
#[derive(Clone)]
pub struct SnapBackend(pub Arc<Handler>);

impl snap::Backend for SnapBackend {
    fn chain(&self) -> Arc<BlockChain> {
        self.0.chain.clone()
    }

    fn run_peer(&self, peer: Arc<snap::Peer>, handler: snap::Handler) -> BoxFuture<'_, Result<()>> {
        let h = self.0.clone();
        Box::pin(async move { h.run_snap_extension(peer, handler).await })
    }

    fn peer_info(&self, id: ID) -> Option<serde_json::Value> {
        self.0.peers.peer(&id.to_string()).and_then(|p| p.snap_ext.as_ref().map(|s| s.info()))
    }

    fn handle(&self, peer: Arc<snap::Peer>, packet: snap::Packet) -> BoxFuture<'_, Result<()>> {
        // Go: `h.downloader.DeliverSnapPacket(peer, packet)`
        Box::pin(async move { self.0.downloader.deliver_snap_packet(&peer, packet).map_err(Error::msg) })
    }
}

impl downloader::LightPeer for EthProtoPeer {
    fn head(&self) -> (Hash, U256) {
        EthProtoPeer::head(self)
    }

    fn request_headers_by_hash(&self, hash: Hash, amount: usize, skip: usize, reverse: bool) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move { EthProtoPeer::request_headers_by_hash(self, hash, amount, skip, reverse).await.map_err(|e| e.to_string()) })
    }

    fn request_headers_by_number(&self, number: u64, amount: usize, skip: usize, reverse: bool) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move { EthProtoPeer::request_headers_by_number(self, number, amount, skip, reverse).await.map_err(|e| e.to_string()) })
    }
}

impl downloader::Peer for EthProtoPeer {
    fn request_bodies(&self, hashes: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move { EthProtoPeer::request_bodies(self, hashes).await.map_err(|e| e.to_string()) })
    }

    fn request_receipts(&self, hashes: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move { EthProtoPeer::request_receipts(self, hashes).await.map_err(|e| e.to_string()) })
    }

    fn request_node_data(&self, hashes: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move { EthProtoPeer::request_node_data(self, hashes).await.map_err(|e| e.to_string()) })
    }
}
