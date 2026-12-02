//! Rust `eth` node pieces for the live Go interop tests: a chain opened on a copy of a Go
//! datadir, a test backend that does the Go `runEthPeer` handshake and forwards every inbound
//! packet to a channel, and a p2p server hosting `make_protocols` for eth/65 and eth/66.
#![allow(dead_code)]

use quorum_common::{Hash, U256};
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::blockchain::BlockChain;
use quorum_core::forkid;
use quorum_core::genesis::setup_genesis_block;
use quorum_core::tx_pool::{TxPool as CoreTxPool, TxPoolConfig};
use quorum_eth::protocols::eth::*;
use quorum_ethdb::rawdb;
use quorum_ethdb::Database;
use quorum_p2p::enode::ID;
use quorum_p2p::peer_error::{Error, Result};
use quorum_p2p::server::{Config, Server};
use quorum_p2p::util::BoxFuture;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub struct Chain {
    pub db: Arc<dyn Database>,
    pub chain: Arc<BlockChain>,
    pub txpool: Arc<CoreTxPool>,
}

/// Opens the chain stored in `<datadir>/geth/chaindata` (+ `ancient`) as a Rust blockchain. The
/// consensus engine is Ethash's faker: the node only serves/reads here, nothing is inserted.
pub fn open_chain(datadir: &Path) -> Chain {
    let chaindata = datadir.join("geth").join("chaindata");
    let db: Arc<dyn Database> = rawdb::new_level_db_database_with_freezer(&chaindata, 64, 64, chaindata.join("ancient"), "", false).expect("open chaindata");
    let r = setup_genesis_block(&db, None);
    assert!(r.err.is_none(), "SetupGenesisBlock on a Go database: {:?}", r.err);
    let config = Arc::new(r.config);
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    let chain = BlockChain::new(db.clone(), None, config.clone(), engine, Default::default(), None, None, None).expect("blockchain");
    let mut txconfig = TxPoolConfig::default();
    txconfig.journal = String::new();
    let txpool = CoreTxPool::new(txconfig, config, chain.clone());
    Chain { db, chain, txpool }
}

pub struct InteropBackend {
    pub chain: Arc<BlockChain>,
    pub txpool: Arc<CoreTxPool>,
    pub network: u64,
    pub peers: Mutex<HashMap<String, Arc<Peer>>>,
    pub packets: mpsc::UnboundedSender<(String, Packet)>,
    pub registered: tokio::sync::Notify,
    pub handshake_ok: Mutex<Vec<(String, u32, Hash, U256)>>,
    /// errors returned by `run_peer` (handshake failures and the end of a handler loop)
    pub failures: Mutex<Vec<String>>,
    pub departed: tokio::sync::Notify,
}

impl InteropBackend {
    pub fn new(c: &Chain, network: u64) -> (Arc<InteropBackend>, mpsc::UnboundedReceiver<(String, Packet)>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(InteropBackend { chain: c.chain.clone(), txpool: c.txpool.clone(), network, peers: Mutex::new(HashMap::new()), packets: tx, registered: tokio::sync::Notify::new(), handshake_ok: Mutex::new(vec![]), failures: Mutex::new(vec![]), departed: tokio::sync::Notify::new() }),
            rx,
        )
    }

    pub fn peer(&self, version: u32) -> Option<Arc<Peer>> {
        self.peers.lock().unwrap().values().find(|p| p.version() == version).cloned().or_else(|| self.peers.lock().unwrap().values().next().cloned())
    }

    pub async fn wait_peer(&self) -> Arc<Peer> {
        loop {
            let notified = self.registered.notified();
            if let Some(p) = self.peers.lock().unwrap().values().next().cloned() {
                return p;
            }
            notified.await;
        }
    }
}

impl Backend for InteropBackend {
    fn chain(&self) -> Arc<BlockChain> {
        self.chain.clone()
    }
    fn state_bloom(&self) -> Option<Arc<dyn StateBloom>> {
        None
    }
    fn tx_pool(&self) -> Arc<dyn TxPool> {
        self.txpool.clone()
    }
    fn accept_txs(&self) -> bool {
        true
    }
    /// Go `runEthPeer` without the sync machinery: the handshake, registration, and handing
    /// control to the protocol handler.
    fn run_peer(&self, peer: Arc<Peer>, handler: Handler) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let genesis = self.chain.genesis();
            let head = self.chain.current_header();
            let hash = head.hash();
            let number = header_number(&head);
            let td = self.chain.get_td(&hash, number).unwrap_or_default();
            let fork_id = forkid::new_id(self.chain.config(), &genesis.hash(), number);
            let filter = forkid::new_filter(self.chain.clone());
            if let Err(e) = peer.handshake(self.network, td, hash, genesis.hash(), fork_id, &filter).await {
                self.failures.lock().unwrap().push(format!("handshake: {e}"));
                self.departed.notify_waiters();
                return Err(e);
            }
            self.handshake_ok.lock().unwrap().push((peer.id().to_string(), peer.version(), peer.head().0, peer.head().1));
            self.peers.lock().unwrap().insert(peer.id().to_string(), peer.clone());
            self.registered.notify_waiters();
            let id = peer.id().to_string();
            let r = handler(peer).await;
            self.peers.lock().unwrap().remove(&id);
            if let Err(e) = &r {
                self.failures.lock().unwrap().push(format!("handler: {e}"));
            }
            self.departed.notify_waiters();
            r
        })
    }
    fn peer_info(&self, _id: ID) -> Option<serde_json::Value> {
        None
    }
    fn handle(&self, peer: Arc<Peer>, packet: Packet) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.packets.send((peer.id().to_string(), packet)).map_err(|_| Error::msg("closed"))?;
            Ok(())
        })
    }
}

/// A Rust p2p server serving the `eth` protocol (eth/65 and eth/66) of `backend` on 127.0.0.1.
pub async fn start_server(backend: Arc<InteropBackend>, name: &str, versions: &[u32]) -> Arc<Server> {
    let b: Arc<dyn Backend> = backend.clone();
    let srv = Server::new(Config {
        private_key: Some(quorum_crypto::generate_key()),
        max_peers: 10,
        no_discovery: true,
        listen_addr: "127.0.0.1:0".into(),
        name: name.into(),
        protocols: make_protocols(b, backend.network, None).into_iter().filter(|p| versions.contains(&(p.version as u32))).collect(),
        ..Default::default()
    });
    srv.start().await.expect("start Rust server");
    srv
}

/// Waits (bounded) for the next packet satisfying `pick`.
pub async fn next_packet<T>(rx: &mut mpsc::UnboundedReceiver<(String, Packet)>, secs: u64, what: &str, mut pick: impl FnMut(Packet) -> Option<T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(secs), async {
        loop {
            let (_, p) = rx.recv().await.expect("packet channel closed");
            if let Some(v) = pick(p) {
                return v;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out after {secs}s waiting for {what}"))
}
