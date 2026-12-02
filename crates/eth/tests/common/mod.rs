//! The mock backend of Go's `handler_test.go` / `peer_test.go`: a real chain on an in-memory
//! database wrapped into an `eth` backend that only serves requests.
#![allow(dead_code)]

pub mod geth;
pub mod interop;

use quorum_common::{Address, Hash, U256};
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::blockchain::BlockChain;
use quorum_core::chain_makers::{generate_chain, BlockGen};
use quorum_core::genesis::{Genesis, GenesisAccount};
use quorum_core::tx_pool::{TxPool as CoreTxPool, TxPoolConfig};
use quorum_eth::protocols::eth::*;
use quorum_ethdb::rawdb::new_memory_database;
use quorum_ethdb::Database;
use quorum_p2p::enode::ID;
use quorum_p2p::message::{msg_pipe, Msg, MsgPipeRW, MsgReadWriter, MsgReader, MsgWriter};
use quorum_p2p::peer_error::Result;
use quorum_p2p::util::BoxFuture;
use quorum_params::TEST_CHAIN_CONFIG;
use std::sync::Arc;

pub const TEST_KEY: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";

pub fn test_addr() -> Address {
    quorum_crypto::pubkey_to_address(&quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap().public_key())
}

pub struct TestBackend {
    pub db: Arc<dyn Database>,
    pub chain: Arc<BlockChain>,
    pub txpool: Arc<CoreTxPool>,
}

impl TestBackend {
    pub fn new(blocks: usize) -> Arc<TestBackend> {
        TestBackend::with_generator(blocks, None)
    }

    pub fn with_generator(blocks: usize, generator: Option<&mut dyn FnMut(usize, &mut BlockGen)>) -> Arc<TestBackend> {
        // Create a database pre-initialize with a genesis block
        let db = new_memory_database();
        let config = Arc::new(TEST_CHAIN_CONFIG.clone());
        let mut g = Genesis { config: Some((*config).clone()), ..Default::default() };
        g.alloc.insert(test_addr(), GenesisAccount { balance: U256::from(1_000_000u64), ..Default::default() });
        g.must_commit(&db);

        let engine: Arc<dyn Engine> = Ethash::new_faker();
        let chain = BlockChain::new(db.clone(), None, config.clone(), engine.clone(), Default::default(), None, None, None).expect("chain");
        let (bs, _) = generate_chain(Some(config.clone()), &chain.genesis(), &engine, &db, blocks, generator);
        let (_, r) = chain.insert_chain(&bs);
        r.expect("insert chain");

        let mut txconfig = TxPoolConfig::default();
        txconfig.journal = String::new(); // Don't litter the disk with test journals
        let txpool = CoreTxPool::new(txconfig, config, chain.clone());
        Arc::new(TestBackend { db, chain, txpool })
    }

    pub fn close(&self) {
        self.txpool.stop();
        self.chain.stop();
    }
}

impl Backend for TestBackend {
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
        panic!("data processing tests should be done in the handler package")
    }
    fn run_peer(&self, peer: Arc<Peer>, handler: Handler) -> BoxFuture<'_, Result<()>> {
        // Normally the backend would do peer mainentance and handshakes. All that is omitted
        // and we will just give control back to the handler.
        Box::pin(async move { handler(peer).await })
    }
    fn peer_info(&self, _id: ID) -> Option<serde_json::Value> {
        panic!("not implemented")
    }
    fn handle(&self, _peer: Arc<Peer>, _packet: Packet) -> BoxFuture<'_, Result<()>> {
        panic!("data processing tests should be done in the handler package")
    }
}

/// Go `testPeer`: a simulated peer to allow testing direct network calls.
pub struct TestPeer {
    pub peer: Arc<Peer>,
    /// Application layer reader/writer to simulate the local side.
    pub app: Arc<MsgPipeRW>,
    pub done: tokio::task::JoinHandle<Result<()>>,
}

impl TestPeer {
    /// Go `newTestPeer`: creates a new peer registered at the given data backend.
    pub fn new(name: &str, version: u32, backend: Arc<TestBackend>) -> TestPeer {
        // Create a message pipe to communicate through
        let (app, net) = msg_pipe();
        let (app, net) = (Arc::new(app), Arc::new(net));
        let mut id = ID::default();
        getrandom::fill(&mut id.0).unwrap();
        let p = quorum_p2p::peer::new_peer(id, name, vec![]);
        let peer = Peer::new(version, p, net as Arc<dyn MsgReadWriter>, backend.tx_pool());
        let b: Arc<dyn Backend> = backend;
        let (pc, bc) = (peer.clone(), b.clone());
        let done = tokio::spawn(async move {
            let hb = bc.clone();
            let handler: Handler = Arc::new(move |peer| {
                let hb = hb.clone();
                Box::pin(async move { handle(&hb, peer).await })
            });
            bc.run_peer(pc, handler).await
        });
        TestPeer { peer, app, done }
    }

    /// Go `close`: terminates the local side of the peer, notifying the remote protocol manager
    /// of termination.
    pub fn close(&self) {
        self.peer.close();
        self.app.close();
    }

    pub async fn send<T: quorum_rlp::Encodable + ?Sized>(&self, code: u64, data: &T) {
        quorum_p2p::message::send(&*self.app, code, data).await.expect("send");
    }

    /// Go `p2p.ExpectMsg`: reads one message and checks its code and RLP payload.
    pub async fn expect<T: quorum_rlp::Encodable + ?Sized>(&self, code: u64, content: &T) -> std::result::Result<(), String> {
        let msg: Msg = self.app.read_msg().await.map_err(|e| e.to_string())?;
        if msg.code != code {
            return Err(format!("message code mismatch: got {}, expected {}", msg.code, code));
        }
        let want = quorum_rlp::encode(content);
        if msg.payload != want {
            return Err(format!("message payload mismatch:\n got:  {}\n want: {}", hex::encode(&msg.payload), hex::encode(&want)));
        }
        Ok(())
    }
}

pub fn hash_of(h: &quorum_types::Header) -> Hash {
    h.hash()
}
