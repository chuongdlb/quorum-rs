//! A complete Rust `eth` node for the live tests: an in-memory chain created from a genesis
//! file with the engine its chain config selects, the real protocol manager (`Handler`) with the
//! consensus sub-protocols of the engine, and a p2p server serving all of it.
#![allow(dead_code)]

use quorum_common::Hash;
use quorum_consensus::Engine;
use quorum_core::blockchain::BlockChain;
use quorum_core::genesis::{setup_genesis_block, Genesis};
use quorum_core::tx_pool::{TxPool as CoreTxPool, TxPoolConfig};
use quorum_crypto::PrivateKey;
use quorum_eth::downloader::SyncMode;
use quorum_eth::handler::{ConsensusAlgorithm, Handler, HandlerConfig};
use quorum_ethdb::rawdb;
use quorum_ethdb::Database;
use quorum_p2p::server::{Config, Server};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Wraps the istanbul backend as the handler offered the consensus messages and counts them by
/// message code.
pub struct CountingHandler {
    inner: Arc<quorum_istanbul::istanbul_backend::IstanbulBackend>,
    pub counts: std::sync::Mutex<std::collections::BTreeMap<u64, usize>>,
}

impl quorum_consensus::Handler for CountingHandler {
    fn new_chain_head(&self) -> Result<(), quorum_consensus::Error> {
        self.inner.new_chain_head()
    }
    fn handle_msg(&self, address: quorum_common::Address, data: quorum_p2p::message::Msg) -> Result<bool, quorum_consensus::Error> {
        *self.counts.lock().unwrap().entry(data.code).or_default() += 1;
        self.inner.handle_msg(address, data)
    }
    fn set_broadcaster(&self, b: Arc<dyn quorum_consensus::Broadcaster>) {
        self.inner.set_broadcaster(b)
    }
}

/// The `miner.Backend` of the Ethereum service.
struct MinerBackend {
    chain: Arc<BlockChain>,
    pool: Arc<CoreTxPool>,
    db: Arc<dyn Database>,
}

impl quorum_miner::Backend for MinerBackend {
    fn blockchain(&self) -> Arc<BlockChain> {
        self.chain.clone()
    }
    fn tx_pool(&self) -> Arc<CoreTxPool> {
        self.pool.clone()
    }
    fn chain_db(&self) -> Arc<dyn Database> {
        self.db.clone()
    }
}

pub struct RustNode {
    pub miner: Option<Arc<quorum_miner::Miner>>,
    pub counting: Option<Arc<CountingHandler>>,
    pub db: Arc<dyn Database>,
    pub chain: Arc<BlockChain>,
    pub txpool: Arc<CoreTxPool>,
    pub handler: Arc<Handler>,
    pub server: Arc<Server>,
    pub istanbul: Option<Arc<quorum_istanbul::istanbul_backend::IstanbulBackend>>,
    pub key: PrivateKey,
}

/// Creates the node from `genesis_file` (an empty chain) and starts the handler and the server.
/// `max_peers` is the handler's and the server's peer limit.
pub async fn start_rust_node(genesis_file: &str, network: u64, name: &str, key: Option<PrivateKey>, snap: bool) -> RustNode {
    start_node(genesis_file, network, name, key, snap, false, SyncMode::FULL_SYNC).await
}

/// Like [`start_rust_node`] with the given sync mode (`--syncmode`).
pub async fn start_rust_node_with_mode(genesis_file: &str, network: u64, name: &str, key: Option<PrivateKey>, snap: bool, sync: SyncMode) -> RustNode {
    start_node(genesis_file, network, name, key, snap, false, sync).await
}

/// Like [`start_rust_node`] for a clique signer: the node runs the real miner (block creation
/// and sealing by `quorum-miner` with the key as the signer, announced by the protocol manager
/// through the miner's mined-block feed), as `Ethereum.StartMining` does.
pub async fn start_rust_clique_miner(genesis_file: &str, network: u64, name: &str, key: PrivateKey) -> RustNode {
    start_node(genesis_file, network, name, Some(key), false, true, SyncMode::FULL_SYNC).await
}

/// Like [`start_rust_clique_miner`], also serving `snap/1`.
pub async fn start_rust_clique_miner_snap(genesis_file: &str, network: u64, name: &str, key: PrivateKey) -> RustNode {
    start_node(genesis_file, network, name, Some(key), true, true, SyncMode::FULL_SYNC).await
}

/// Like [`start_rust_node_with_mode`] on an existing database (a persistent one, possibly
/// written by Go, or the datadir of an interrupted sync); the genesis is checked against it.
pub async fn start_rust_node_on(genesis_file: &str, network: u64, name: &str, snap: bool, sync: SyncMode, db: Arc<dyn Database>) -> RustNode {
    start_node_with_db(genesis_file, network, name, None, snap, false, sync, db).await
}

async fn start_node(genesis_file: &str, network: u64, name: &str, key: Option<PrivateKey>, snap: bool, mine: bool, sync: SyncMode) -> RustNode {
    start_node_with_db(genesis_file, network, name, key, snap, mine, sync, rawdb::new_memory_database()).await
}

async fn start_node_with_db(genesis_file: &str, network: u64, name: &str, key: Option<PrivateKey>, snap: bool, mine: bool, sync: SyncMode, db: Arc<dyn Database>) -> RustNode {
    let key = key.unwrap_or_else(quorum_crypto::generate_key);
    let raw = std::fs::read(genesis_file).unwrap();
    let mut genesis = Genesis::from_json(&raw).expect("genesis");
    let is_quorum = serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["config"].get("isQuorum").and_then(|b| b.as_bool()).unwrap_or(true);
    genesis.config.as_mut().unwrap().is_quorum = is_quorum;
    // Go's `makeFullNode` passes no genesis for an existing non-mainnet chain: the stored
    // chain config is used (and the head header need not have a number yet, as in the database
    // of an interrupted snap sync)
    let existing = quorum_ethdb::rawdb::read_canonical_hash_kv(&*db, 0) != Hash::ZERO;
    let r = setup_genesis_block(&db, if existing { None } else { Some(&mut genesis) });
    assert!(r.err.is_none(), "genesis: {:?}", r.err);
    let mut config = r.config;

    let mut clique_engine = None;
    let (engine, istanbul, algo): (Arc<dyn Engine>, Option<Arc<quorum_istanbul::istanbul_backend::IstanbulBackend>>, ConsensusAlgorithm) = if let Some(c) = &mut config.clique {
        let clique = quorum_clique::Clique::new(c, db.clone());
        clique_engine = Some(clique.clone());
        (Arc::new(clique), None, ConsensusAlgorithm::Clique)
    } else {
        let icfg = quorum_istanbul::config::from_chain_config(&config, 0).expect("istanbul/ibft/qbft chain config");
        let b = quorum_istanbul::istanbul_backend::IstanbulBackend::new(Arc::new(icfg), key.clone(), db.clone());
        b.set_core_factories(
            Arc::new(|backend, config| quorum_istanbul::ibft_core::new(backend, config) as Arc<dyn quorum_istanbul::Core>),
            Arc::new(|backend, config| quorum_istanbul::qbft_core::new(backend, config) as Arc<dyn quorum_istanbul::Core>),
        );
        (b.clone(), Some(b), ConsensusAlgorithm::Istanbul)
    };
    let config = Arc::new(config);
    let chain = BlockChain::new(db.clone(), None, config.clone(), engine.clone(), Default::default(), None, None, None).expect("blockchain");
    let mut txconfig = TxPoolConfig::default();
    txconfig.journal = String::new();
    let txpool = CoreTxPool::new(txconfig, config, chain.clone());

    // the miner of a signer (Go: created with the Ethereum service, started by StartMining)
    let miner = if mine {
        let signer = quorum_crypto::pubkey_to_address(&key.public_key());
        let mcfg = quorum_miner::Config { etherbase: signer, recommit: Duration::from_secs(1), gas_price: quorum_common::U256::ZERO, ..Default::default() };
        let m = quorum_miner::Miner::new(&MinerBackend { chain: chain.clone(), pool: txpool.clone(), db: db.clone() }, mcfg, chain.config().clone(), quorum_miner::EngineSet::new(engine.clone()), None);
        Some(Arc::new(m))
    } else {
        None
    };
    let counting = istanbul.clone().map(|b| Arc::new(CountingHandler { inner: b, counts: Default::default() }));
    let handler = Handler::new(HandlerConfig {
        database: db.clone(),
        chain: chain.clone(),
        tx_pool: txpool.clone(),
        network,
        sync,
        checkpoint: None,
        authorization_list: HashMap::new(),
        raft_mode: false,
        consensus_handler: counting.clone().map(|c| c as Arc<dyn quorum_consensus::Handler>),
        consensus_algorithm: algo,
        quorum_protocol: Some(engine.protocol()),
        mined_blocks: miner.as_ref().map(|m| m.subscribe_mined_blocks()),
        sync_status_hook: None,
    })
    .expect("handler");
    handler.start(10);
    let server = Server::new(Config {
        private_key: Some(key.clone()),
        max_peers: 10,
        no_discovery: true,
        listen_addr: "127.0.0.1:0".into(),
        name: name.into(),
        protocols: handler.protocols(None, None, snap).expect("protocols"),
        ..Default::default()
    });
    server.start().await.expect("start Rust server");
    if let Some(m) = &miner {
        // the miner follows the downloader's events (Go: the event mux)
        let (rx, sub) = handler.downloader.events.subscribe();
        let m2 = m.clone();
        std::thread::spawn(move || {
            let _sub = sub;
            while let Ok(ev) = rx.recv() {
                m2.post_downloader_event(match ev {
                    quorum_eth::downloader::Event::Start => quorum_miner::DownloaderEvent::Start,
                    quorum_eth::downloader::Event::Done { .. } => quorum_miner::DownloaderEvent::Done,
                    quorum_eth::downloader::Event::Failed { .. } => quorum_miner::DownloaderEvent::Failed,
                });
            }
        });
        // Ethereum.StartMining: authorize the clique signer, accept transactions, start
        let signer = quorum_crypto::pubkey_to_address(&key.public_key());
        let k = key.clone();
        let sign: quorum_clique::SignerFn = Arc::new(move |_addr, _mime, data| quorum_crypto::sign(&quorum_common::keccak256(data).0, &k).map(|s| s.to_vec()).map_err(|e| quorum_consensus::Error::msg(e.to_string())));
        clique_engine.as_ref().expect("clique engine").authorize(signer, sign);
        handler.set_accept_txs();
        m.start(signer);
    }
    RustNode { miner, counting, db, chain, txpool, handler, server, istanbul, key }
}

impl RustNode {
    /// Starts the consensus engine of a validator and drives it like Go's miner worker does:
    /// `NewChainHead` on every chain head event (the node's miner is not part of this test).
    pub fn start_validator_engine(&self) {
        use quorum_consensus::{Handler as _, Istanbul as _};
        let b = self.istanbul.clone().expect("istanbul engine");
        let chain = self.chain.clone();
        let c2 = chain.clone();
        b.start(chain.clone(), Box::new(move || c2.current_block()), Box::new(|_, _| false)).expect("start the engine");
        let (rx, sub) = chain.subscribe_chain_head_event().expect("chain head subscription");
        std::thread::spawn(move || {
            let _sub = sub;
            while rx.recv().is_ok() {
                let _ = b.new_chain_head();
            }
        });
    }

    pub fn consensus_counts(&self) -> std::collections::BTreeMap<u64, usize> {
        self.counting.as_ref().map(|c| c.counts.lock().unwrap().clone()).unwrap_or_default()
    }

    pub fn head(&self) -> u64 {
        self.chain.current_block().number_u64()
    }

    pub fn hash_at(&self, n: u64) -> Hash {
        self.chain.get_block_by_number(n).map(|b| b.hash()).unwrap_or_default()
    }

    /// Stops the node the way `Ethereum.Stop` does (handler and server, then the chain, which
    /// journals the snapshot and commits the recent states) and closes the database.
    pub async fn stop_and_close(&self) {
        self.stop().await;
        self.chain.stop();
        self.db.close().expect("close the database");
    }

    /// Stops the handler and the server (bounded).
    pub async fn stop(&self) {
        // a hang in the handler's shutdown (a peer task that never ends, a broadcast loop that
        // is not woken) is a failure, not something to ignore
        tokio::time::timeout(Duration::from_secs(15), self.handler.stop()).await.expect("Handler::stop did not finish within 15 s");
        tokio::time::timeout(Duration::from_secs(15), self.server.stop()).await.expect("Server::stop did not finish within 15 s");
    }
}

/// Waits until the Rust chain reaches `target`; fails only when its head stops advancing for
/// `stall` (the hard deadlines of the test body and of the watchdog still bound the total).
pub async fn wait_rust_block(node: &RustNode, target: u64, stall: Duration, context: impl Fn() -> String) {
    let mut best = node.head();
    let mut last = std::time::Instant::now();
    while best < target {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let n = node.head();
        if n > best {
            best = n;
            last = std::time::Instant::now();
        } else {
            assert!(last.elapsed() < stall, "Rust node stalled at block {best} of {target} for {stall:?}; {}", context());
        }
    }
}
