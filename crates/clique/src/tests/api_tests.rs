//! Tests of the `clique` API and of the engine's own block production path (Prepare, Seal,
//! Finalize), which Go exercises through the miner and the RPC server.

use super::chain::*;
use crate::*;
use quorum_common::{Address, EMPTY_ROOT_HASH, U256};
use quorum_consensus::{ChainHeaderReader, Engine, Signal};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_params::CliqueConfig;
use quorum_rpc::BlockNumber;
use quorum_types::Header;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;

struct Net {
    accounts: AccountPool,
    signer: Address,
    chain: Arc<TestChain>,
    engine: Clique,
}

/// A one-signer chain whose engine can sign with the signer's key.
fn net(period: u64, epoch: u64) -> Net {
    let mut accounts = AccountPool::default();
    let signer = accounts.address("A");
    let cfg = CliqueConfig { period, epoch, allowed_future_block_time: 0 };
    let mut genesis = genesis_header(&[signer]);
    genesis.time = 1_600_000_000;
    let chain = TestChain::new(cfg, genesis);
    let engine = Clique::new(&cfg, Arc::new(MemoryDb::new()));
    let key = accounts.key("A").clone();
    engine.authorize(
        signer,
        Arc::new(move |addr: &Address, mime: &str, msg: &[u8]| {
            assert_eq!(mime, MIMETYPE_CLIQUE);
            assert_eq!(*addr, quorum_crypto::pubkey_to_address(&key.public_key()));
            Ok(quorum_crypto::sign(&quorum_common::keccak256(msg).0, &key).unwrap().to_vec())
        }),
    );
    Net { accounts, signer, chain, engine }
}

impl Net {
    /// Produces, seals, verifies and inserts one block through Prepare/Seal like the miner.
    fn mine(&self) -> Arc<Header> {
        let parent = self.chain.current_header();
        let mut header = Header {
            parent_hash: parent.hash(),
            number: parent.number + U256::from(1u64),
            gas_limit: parent.gas_limit,
            ..Default::default()
        };
        self.engine.prepare(&*self.chain, &mut header).unwrap();
        let sdb = quorum_state::StateDatabase::new(quorum_ethdb::rawdb::new_memory_database());
        let state = quorum_state::StateDb::new(quorum_common::Hash::ZERO, sdb).unwrap();
        let block = Arc::new(self.engine.finalize_and_assemble(&*self.chain, &mut header, &state, &[], &[], &[]).unwrap());
        let (tx, rx) = channel();
        let stop = Signal::new();
        self.engine.seal(self.chain.clone(), block, tx, stop).unwrap();
        let sealed = rx.recv_timeout(Duration::from_secs(10)).expect("sealed block");
        let header = Arc::new(sealed.header());
        self.engine.verify_header(&*self.chain, &header, true).unwrap();
        self.chain.insert(header.clone());
        header
    }
}

#[test]
fn prepare_seal_verify_and_api() {
    let n = net(1, 0);
    let a = n.signer;
    let h1 = n.mine();
    assert_eq!(h1.difficulty, U256::from(DIFF_IN_TURN));
    assert_eq!(n.engine.author(&h1).unwrap(), a);
    assert_eq!(h1.extra.len(), EXTRA_VANITY + EXTRA_SEAL);
    assert!(h1.time >= 1_600_000_001);
    assert_eq!(n.engine.seal_hash(&h1), seal_hash(&h1));

    let api = Api::new(n.chain.clone(), n.engine.clone());
    // proposals: propose to authorize B, the next block carries the vote
    let b = AccountPool::default().address("B");
    api.propose(b, true);
    assert_eq!(api.proposals().get(&b), Some(&true));
    let h2 = n.mine();
    assert_eq!(h2.coinbase, b);
    assert_eq!(h2.nonce.0, NONCE_AUTH_VOTE);
    // the single signer's vote already reaches the majority: B becomes a signer
    let signers = api.get_signers(None).unwrap();
    assert_eq!(signers.len(), 2);
    assert!(signers.contains(&a) && signers.contains(&b));
    assert!(signers.windows(2).all(|w| w[0] < w[1]), "ascending");
    // a proposal that no longer makes sense is not voted on, and discard removes it
    api.discard(b);
    assert!(api.proposals().is_empty());

    // snapshots by number / hash / latest
    let latest = api.get_snapshot(None).unwrap();
    assert_eq!(latest.number, 2);
    assert_eq!(latest.hash, h2.hash());
    let by_num = api.get_snapshot(Some(BlockNumber(1))).unwrap();
    assert_eq!(by_num.number, 1);
    assert_eq!(by_num.signers().len(), 1);
    let by_hash = api.get_snapshot_at_hash(h1.hash()).unwrap();
    assert_eq!(by_hash.to_json(), by_num.to_json());
    assert_eq!(api.get_signers_at_hash(h2.hash()).unwrap(), signers);
    assert_eq!(api.get_snapshot(Some(BlockNumber(99))).unwrap_err(), err_unknown_block());
    assert_eq!(api.get_signers(Some(BlockNumber(99))).unwrap_err(), err_unknown_block());
    assert_eq!(api.get_snapshot_at_hash(quorum_common::Hash([9; 32])).unwrap_err(), err_unknown_block());
    assert_eq!(serde_json::to_vec(&*latest).unwrap(), latest.to_json());

    // status over blocks 1..=2
    let st = api.status(Some(BlockNumber(1)), Some(BlockNumber(2))).unwrap();
    assert_eq!(st.num_blocks, 1);
    assert_eq!(st.inturn_percent, 100.0);
    assert_eq!(st.signing_status[&a], 1);
    assert_eq!(st.signing_status[&b], 0);
    assert_eq!(api.status(Some(BlockNumber(1)), None).unwrap_err().to_string(), "pass the end block number");
    assert_eq!(api.status(None, Some(BlockNumber(1))).unwrap_err().to_string(), "pass the start block number");
    assert_eq!(
        api.status(Some(BlockNumber(2)), Some(BlockNumber(1))).unwrap_err().to_string(),
        "start block number should be less than end block number"
    );
    assert_eq!(
        api.status(Some(BlockNumber(0)), Some(BlockNumber(7))).unwrap_err().to_string(),
        "end block number should be less than or equal to current block height"
    );
    // the default window: the last 64 blocks, more than the chain has (start = 1)
    let st = api.status(None, None).unwrap();
    assert_eq!(st.num_blocks, 1);

    // the RPC service exposes the eight Go methods
    assert_eq!(api.clone().service().callback_count(), 8);
    let apis = n.engine.apis(n.chain.clone());
    assert_eq!(apis.len(), 1);
    assert_eq!((apis[0].namespace.as_str(), apis[0].version.as_str(), apis[0].public), ("clique", "1.0", false));
    assert_eq!(apis[0].service.callback_count(), 8);
    assert_eq!(n.engine.protocol(), quorum_consensus::clique_protocol());
    let _ = &n.accounts;
}

#[test]
fn seal_refusals() {
    // zero period without transactions: sealing pauses, nothing is sent
    let n = net(0, 0);
    let parent = n.chain.current_header();
    let mut header = Header { parent_hash: parent.hash(), number: U256::from(1u64), ..Default::default() };
    n.engine.prepare(&*n.chain, &mut header).unwrap();
    let (tx, rx) = channel();
    let stop = Signal::new();
    n.engine.seal(n.chain.clone(), Arc::new(quorum_types::Block::new_with_header(&header)), tx, stop).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());

    // sealing the genesis block, and signing without being authorized
    let n = net(1, 0);
    let (tx, _rx) = channel();
    let genesis = n.chain.get_header_by_number(0).unwrap();
    assert_eq!(
        n.engine.seal(n.chain.clone(), Arc::new(quorum_types::Block::new_with_header(&genesis)), tx.clone(), Signal::new()).unwrap_err(),
        err_unknown_block()
    );
    let stranger = Clique::new(&CliqueConfig { period: 1, epoch: 0, allowed_future_block_time: 0 }, Arc::new(MemoryDb::new()));
    stranger.authorize(Address([7; 20]), Arc::new(|_, _, _| Ok(vec![0; 65])));
    let mut header = Header { parent_hash: genesis.hash(), number: U256::from(1u64), ..Default::default() };
    n.engine.prepare(&*n.chain, &mut header).unwrap();
    assert_eq!(
        stranger.seal(n.chain.clone(), Arc::new(quorum_types::Block::new_with_header(&header)), tx, Signal::new()).unwrap_err(),
        err_unauthorized_signer()
    );
}

#[test]
fn seal_stops_when_signalled() {
    let n = net(1, 0);
    let parent = n.chain.current_header();
    let mut header = Header { parent_hash: parent.hash(), number: U256::from(1u64), ..Default::default() };
    n.engine.prepare(&*n.chain, &mut header).unwrap();
    header.time += 3600; // far in the future: the delay is an hour
    let (tx, rx) = channel();
    let stop = Signal::new();
    n.engine.seal(n.chain.clone(), Arc::new(quorum_types::Block::new_with_header(&header)), tx, stop.clone()).unwrap();
    stop.close();
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "a stopped seal must not deliver a block");
}

#[test]
fn finalize_clears_uncles_and_sets_root() {
    let n = net(1, 0);
    let sdb = quorum_state::StateDatabase::new(quorum_ethdb::rawdb::new_memory_database());
    let state = quorum_state::StateDb::new(quorum_common::Hash::ZERO, sdb).unwrap();
    let mut header = Header { uncle_hash: quorum_common::Hash([5; 32]), number: U256::from(1u64), ..Default::default() };
    n.engine.finalize(&*n.chain, &mut header, &state, &[], &[]);
    assert_eq!(header.root, EMPTY_ROOT_HASH);
    assert_eq!(header.uncle_hash, quorum_types::EMPTY_UNCLE_HASH);
    let block = n.engine.finalize_and_assemble(&*n.chain, &mut header, &state, &[], &[], &[]).unwrap();
    assert_eq!(block.uncle_hash(), quorum_types::EMPTY_UNCLE_HASH);
    assert_eq!(block.tx_hash(), EMPTY_ROOT_HASH);
    let uncle = Header::default();
    let with_uncle = quorum_types::Block::new(&header, &[], &[uncle], &[], &mut quorum_trie::StackTrie::new(None));
    assert_eq!(n.engine.verify_uncles(&*n.chain_reader(), &with_uncle).unwrap_err().to_string(), "uncles not allowed");
    assert!(n.engine.verify_uncles(&*n.chain_reader(), &block).is_ok());
}

impl Net {
    fn chain_reader(&self) -> Box<dyn quorum_consensus::ChainReader> {
        struct R(Arc<TestChain>);
        impl ChainHeaderReader for R {
            fn config(&self) -> &quorum_params::ChainConfig {
                self.0.config()
            }
            fn current_header(&self) -> Arc<Header> {
                self.0.current_header()
            }
            fn get_header(&self, h: &quorum_common::Hash, n: u64) -> Option<Arc<Header>> {
                self.0.get_header(h, n)
            }
            fn get_header_by_number(&self, n: u64) -> Option<Arc<Header>> {
                self.0.get_header_by_number(n)
            }
            fn get_header_by_hash(&self, h: &quorum_common::Hash) -> Option<Arc<Header>> {
                self.0.get_header_by_hash(h)
            }
        }
        impl quorum_consensus::ChainReader for R {
            fn get_block(&self, _: &quorum_common::Hash, _: u64) -> Option<Arc<quorum_types::Block>> {
                None
            }
        }
        Box::new(R(self.chain.clone()))
    }
}
