//! Go `eth/handler_test.go` and the mock backend of `eth/handler_eth_test.go`: a live protocol
//! manager on an in-memory chain with a mock transaction pool that blindly accepts everything,
//! and a `testEthHandler` backend that turns the inbound network packets into feeds.
#![allow(dead_code)]

use super::*;
use quorum_core::events::NewTxsEvent;
use quorum_core::feed::{Feed, Subscription};
use quorum_eth::downloader::SyncMode;
use quorum_eth::handler::{ConsensusAlgorithm, EthBackend, Handler as Manager, HandlerConfig, TxPool as ManagerTxPool};
use quorum_eth::protocols::eth::{self as ethp, Packet, Peer as EthPeer, TxPool as PeerTxPool};
use quorum_types::Transaction;
use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::sync::Mutex;
use std::time::Duration;

/// Go `testTxPool`: a mock transaction pool that blindly accepts all transactions. Its goal is
/// to get around setting up a valid statedb for the balance and nonce checks.
pub struct MockTxPool {
    pool: Mutex<HashMap<Hash, Arc<Transaction>>>,
    pub feed: Feed<NewTxsEvent>,
}

impl MockTxPool {
    pub fn new() -> Arc<MockTxPool> {
        Arc::new(MockTxPool { pool: Mutex::new(HashMap::new()), feed: Feed::new() })
    }
}

impl MockTxPool {
    /// `AddRemotes` (the trait method of the same name needs the trait in scope).
    pub fn add_remotes_dyn(&self, txs: Vec<Arc<Transaction>>) {
        ManagerTxPool::add_remotes(self, txs);
    }
}

impl ManagerTxPool for MockTxPool {
    fn has(&self, hash: &Hash) -> bool {
        self.pool.lock().unwrap().contains_key(hash)
    }
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>> {
        self.pool.lock().unwrap().get(hash).cloned()
    }
    fn add_remotes(&self, txs: Vec<Arc<Transaction>>) -> Vec<std::result::Result<(), quorum_core::error::Error>> {
        {
            let mut g = self.pool.lock().unwrap();
            for tx in &txs {
                g.insert(tx.hash(), tx.clone());
            }
        }
        let n = txs.len();
        self.feed.send(NewTxsEvent { txs });
        (0..n).map(|_| Ok(())).collect()
    }
    fn pending(&self) -> std::result::Result<HashMap<Address, Vec<Arc<Transaction>>>, quorum_core::error::Error> {
        let mut batches: HashMap<Address, Vec<Arc<Transaction>>> = HashMap::new();
        for tx in self.pool.lock().unwrap().values() {
            let from = quorum_types::sender(&quorum_types::HomesteadSigner, tx).unwrap_or_default();
            batches.entry(from).or_default().push(tx.clone());
        }
        for b in batches.values_mut() {
            b.sort_by_key(|t| t.nonce());
        }
        Ok(batches)
    }
    fn subscribe_new_txs_event(&self) -> Option<(Receiver<NewTxsEvent>, Subscription<NewTxsEvent>)> {
        Some(self.feed.subscribe())
    }
}

impl PeerTxPool for MockTxPool {
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>> {
        self.pool.lock().unwrap().get(hash).cloned()
    }
}

/// Go `testHandler`: a live implementation of the Ethereum protocol handler, just
/// preinitialized with some sane testing defaults and the transaction pool mocked out.
pub struct TestHandler {
    pub backend: Arc<TestBackend>,
    pub txpool: Arc<MockTxPool>,
    pub handler: Arc<Manager>,
}

impl TestHandler {
    /// Go `newTestHandler`: a handler with no blocks.
    pub fn new() -> TestHandler {
        TestHandler::with_blocks(0)
    }

    /// Go `newTestHandlerWithBlocks`: a handler with the given number of initial blocks (fast
    /// sync mode requested, like the Go helper).
    pub fn with_blocks(blocks: usize) -> TestHandler {
        TestHandler::with_config(blocks, SyncMode::FAST_SYNC, |_| {})
    }

    pub fn with_config(blocks: usize, sync: SyncMode, tweak: impl FnOnce(&mut HandlerConfig)) -> TestHandler {
        let backend = TestBackend::new(blocks);
        let txpool = MockTxPool::new();
        let mut config = HandlerConfig {
            database: backend.db.clone(),
            chain: backend.chain.clone(),
            tx_pool: txpool.clone(),
            network: 1,
            sync,
            checkpoint: None,
            authorization_list: HashMap::new(),
            raft_mode: false,
            consensus_handler: None,
            consensus_algorithm: ConsensusAlgorithm::Unknown,
            quorum_protocol: None,
            mined_blocks: None,
            sync_status_hook: None,
        };
        tweak(&mut config);
        let handler = Manager::new(config).expect("handler");
        handler.start(1000);
        TestHandler { backend, txpool, handler }
    }

    /// Go `close`: tears down the handler and all its internal constructs.
    pub async fn close(&self) {
        self.handler.stop().await;
        self.backend.txpool.stop();
        self.backend.chain.stop();
    }

    pub fn chain(&self) -> &Arc<BlockChain> {
        &self.backend.chain
    }

    /// `eth.Handle((*ethHandler)(handler), peer)`.
    pub fn eth_handler(&self) -> ethp::Handler {
        eth_handler_of(&self.handler)
    }

    /// `go handler.runEthPeer(peer, func(peer) { return eth.Handle((*ethHandler)(handler), peer) })`.
    pub fn run_peer(&self, peer: Arc<EthPeer>) -> tokio::task::JoinHandle<Result<()>> {
        let (h, eh) = (self.handler.clone(), self.eth_handler());
        tokio::spawn(async move { h.run_eth_peer(peer, eh).await })
    }

    /// The status packet fields the Go tests hand to `Handshake`.
    pub fn status(&self) -> (U256, Hash, Hash, quorum_core::forkid::ID, quorum_core::forkid::Filter) {
        let chain = &self.backend.chain;
        let (genesis, head) = (chain.genesis(), chain.current_block());
        let td = chain.get_td(&head.hash(), head.number_u64()).unwrap_or_default();
        (td, head.hash(), genesis.hash(), quorum_core::forkid::new_id_with_chain(&**chain), quorum_core::forkid::new_filter(chain.clone()))
    }

    /// `peer.Handshake(1, td, head.Hash(), genesis.Hash(), forkid.NewIDWithChain(chain),
    /// forkid.NewFilter(chain))`: the handshake of the remote side that the tests run locally.
    pub async fn handshake_remote(&self, remote: &EthPeer) -> Result<()> {
        let (td, head, genesis, id, filter) = self.status();
        remote.handshake(1, td, head, genesis, id, &filter).await
    }
}

/// `eth.Handle((*ethHandler)(h), peer)` as a `Handler` closure.
pub fn eth_handler_of(h: &Arc<Manager>) -> ethp::Handler {
    let backend: Arc<dyn Backend> = Arc::new(EthBackend(h.clone()));
    Arc::new(move |peer| {
        let backend = backend.clone();
        Box::pin(async move { ethp::handle(&backend, peer).await })
    })
}

/// Both ends of a message pipe, each wrapped into an `eth` peer (Go: `p2p.MsgPipe()` and two
/// `eth.NewPeer(protocol, p2p.NewPeer(enode.ID{..}, "", nil), pipe, txpool)`).
pub struct PeerPair {
    pub a: Arc<EthPeer>,
    pub b: Arc<EthPeer>,
    pub a_rw: Arc<MsgPipeRW>,
    pub b_rw: Arc<MsgPipeRW>,
}

impl PeerPair {
    /// Peers on the two ends of a pipe; `a` is node id `[ida, 0..]`, `b` is `[idb, 0..]`. The
    /// p2p peers are pipe peers: disconnecting one closes its end of the pipe.
    pub fn new(version: u32, ida: u8, idb: u8, a_pool: Arc<dyn PeerTxPool>, b_pool: Arc<dyn PeerTxPool>) -> PeerPair {
        let (a_rw, b_rw) = msg_pipe();
        let (a_rw, b_rw) = (Arc::new(a_rw), Arc::new(b_rw));
        let (mut ia, mut ib) = (ID::default(), ID::default());
        ia.0[0] = ida;
        ib.0[0] = idb;
        let pa = quorum_p2p::peer::new_peer_pipe(ia, "", vec![], a_rw.clone());
        let pb = quorum_p2p::peer::new_peer_pipe(ib, "", vec![], b_rw.clone());
        let a = EthPeer::new(version, pa, a_rw.clone() as Arc<dyn MsgReadWriter>, a_pool);
        let b = EthPeer::new(version, pb, b_rw.clone() as Arc<dyn MsgReadWriter>, b_pool);
        PeerPair { a, b, a_rw, b_rw }
    }

    pub fn close(&self) {
        self.a.close();
        self.b.close();
        self.a_rw.close();
        self.b_rw.close();
    }
}

/// Go `testEthHandler`: a mock event handler to listen for inbound network requests on the
/// `eth` protocol and convert them into a more easily testable form.
pub struct TestEthHandler {
    pub block_broadcasts: tokio::sync::broadcast::Sender<Arc<ethp::NewBlockPacket>>,
    /// (not in Go, where an announcement panics the test backend) the block announcements
    pub block_announces: tokio::sync::broadcast::Sender<Vec<ethp::NewBlockHash>>,
    pub tx_announces: tokio::sync::broadcast::Sender<Vec<Hash>>,
    pub tx_broadcasts: tokio::sync::broadcast::Sender<Vec<Arc<Transaction>>>,
}

impl TestEthHandler {
    pub fn new() -> Arc<TestEthHandler> {
        Arc::new(TestEthHandler { block_broadcasts: tokio::sync::broadcast::channel(4096).0, block_announces: tokio::sync::broadcast::channel(4096).0, tx_announces: tokio::sync::broadcast::channel(4096).0, tx_broadcasts: tokio::sync::broadcast::channel(4096).0 })
    }

    /// `go eth.Handle(backend, peer)`.
    pub fn handle_peer(self: &Arc<Self>, peer: Arc<EthPeer>) -> tokio::task::JoinHandle<Result<()>> {
        let backend: Arc<dyn Backend> = self.clone();
        tokio::spawn(async move { ethp::handle(&backend, peer).await })
    }
}

impl Backend for TestEthHandler {
    fn chain(&self) -> Arc<BlockChain> {
        panic!("no backing chain")
    }
    fn state_bloom(&self) -> Option<Arc<dyn StateBloom>> {
        panic!("no backing state bloom")
    }
    fn tx_pool(&self) -> Arc<dyn PeerTxPool> {
        panic!("no backing tx pool")
    }
    fn accept_txs(&self) -> bool {
        true
    }
    fn run_peer(&self, _peer: Arc<EthPeer>, _handler: ethp::Handler) -> BoxFuture<'_, Result<()>> {
        panic!("not used in tests")
    }
    fn peer_info(&self, _id: ID) -> Option<serde_json::Value> {
        panic!("not used in tests")
    }
    fn handle(&self, _peer: Arc<EthPeer>, packet: Packet) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match packet {
                Packet::NewBlock(p) => {
                    let _ = self.block_broadcasts.send(p);
                }
                Packet::NewBlockHashes(p) => {
                    let _ = self.block_announces.send(p.0);
                }
                Packet::NewPooledTransactionHashes(p) => {
                    let _ = self.tx_announces.send(p.0);
                }
                Packet::Transactions(p) => {
                    let _ = self.tx_broadcasts.send(p.0);
                }
                Packet::PooledTransactions(p) => {
                    let _ = self.tx_broadcasts.send(p.0);
                }
                other => panic!("unexpected eth packet type in tests: {}", other.name()),
            }
            Ok(())
        })
    }
}

/// Polls a std channel receiver from async code until a value arrives or the time is up.
pub async fn recv_timeout<T>(rx: &Receiver<T>, timeout: Duration) -> Option<T> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match rx.try_recv() {
            Ok(v) => return Some(v),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Waits for a condition to become true.
pub async fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A signed transfer from the test bank (Go: `types.SignTx(types.NewTransaction(nonce,
/// common.Address{}, big.NewInt(0), 100000, big.NewInt(0), data), types.HomesteadSigner{},
/// testKey)`).
pub fn test_tx(nonce: u64, data: Vec<u8>) -> Arc<Transaction> {
    use quorum_types::{sign_tx, HomesteadSigner};
    let key = quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap();
    let t = Transaction::new_transaction(nonce, Address::default(), U256::ZERO, 100000, U256::ZERO, data);
    Arc::new(sign_tx(&t, &HomesteadSigner, &key).unwrap())
}
