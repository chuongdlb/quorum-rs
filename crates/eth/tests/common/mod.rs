//! The mock backend of Go's `handler_test.go` / `peer_test.go`: a real chain on an in-memory
//! database wrapped into an `eth` backend that only serves requests.
#![allow(dead_code)]

pub mod geth;
pub mod interop;
pub mod node;
pub mod proxy;
pub mod test_handler;
pub mod workload;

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

pub const ACC1_KEY: &str = "8a1f9a8f95be41cd7ccb6168179afb4504aefe388d1e14474d32c45c72ce7b7a";
pub const ACC2_KEY: &str = "49a7b37aa6f6645917e7b807e9d1c00d4fa71f18343b0d4122a4d2df64dd6fee";

pub fn addr_of(key_hex: &str) -> Address {
    quorum_crypto::pubkey_to_address(&quorum_crypto::hex_to_ecdsa(key_hex).unwrap().public_key())
}

/// The block generator of Go's `testGetNodeData`/`testGetBlockReceipts`: simple transfers, a
/// block mined by account 2 and a block with two uncles.
pub fn tx_generator() -> impl FnMut(usize, &mut BlockGen) {
    use quorum_types::{sign_tx, HomesteadSigner, Transaction};
    let (test_key, acc1_key, acc2_key) = (quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap(), quorum_crypto::hex_to_ecdsa(ACC1_KEY).unwrap(), quorum_crypto::hex_to_ecdsa(ACC2_KEY).unwrap());
    let (test_addr, acc1, acc2) = (addr_of(TEST_KEY), addr_of(ACC1_KEY), addr_of(ACC2_KEY));
    let tx = move |nonce: u64, to: Address, amount: u64, key: &quorum_crypto::PrivateKey| {
        let t = Transaction::new_transaction(nonce, to, U256::from(amount), quorum_params::TX_GAS, U256::ZERO, vec![]);
        Arc::new(sign_tx(&t, &HomesteadSigner, key).unwrap())
    };
    move |i: usize, block: &mut BlockGen| match i {
        0 => {
            // In block 1, the test bank sends account #1 some ether.
            let t = tx(block.tx_nonce(&test_addr), acc1, 10000, &test_key);
            block.add_tx(t);
        }
        1 => {
            // In block 2, the test bank sends some more ether to account #1. acc1Addr passes it
            // on to account #2.
            let tx1 = tx(block.tx_nonce(&test_addr), acc1, 1000, &test_key);
            let tx2 = tx(block.tx_nonce(&acc1), acc2, 1000, &acc1_key);
            block.add_tx(tx1);
            block.add_tx(tx2);
        }
        2 => {
            // Block 3 is empty but was mined by account #2.
            block.set_coinbase(acc2);
            block.set_extra(b"yeehaw".to_vec());
        }
        3 => {
            // Block 4 includes blocks 2 and 3 as uncle headers (with modified extra data).
            let mut b2 = block.prev_block(1).header().clone();
            b2.extra = b"foo".to_vec();
            block.add_uncle(b2);
            let mut b3 = block.prev_block(2).header().clone();
            b3.extra = b"foo".to_vec();
            block.add_uncle(b3);
        }
        _ => {}
    }
}
