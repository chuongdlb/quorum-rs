//! Ports of `core/blockchain_cache_provider_test.go` and `core/blockchain_cache_provider_mps_test.go`
//! (children of `blockchain.rs`: they use the database and the state cache of the chain).

use super::blockchain_psm_tests::{hex, test_key, MockPtm, PtmGuard, TEST_GAS};
use super::*;
use crate::chain_makers::{generate_chain, BlockGen};
use crate::genesis::genesis_block_for_testing;
use quorum_common::EncryptedPayloadHash;
use quorum_consensus::ethash::Ethash;
use quorum_ethdb::rawdb::new_memory_database;
use quorum_params::{QUORUM_MPS_TEST_CHAIN_CONFIG, QUORUM_TEST_CHAIN_CONFIG};
use quorum_private::engine::PrivacyGroup;
use quorum_types::{sign_tx, PrivateStateIdentifier, QuorumPrivateTxSigner, Transaction};
use std::collections::HashMap;
use std::time::Duration;

const ACCUMULATOR_BIN: &str = "608060405234801561001057600080fd5b5060405161018a38038061018a8339818101604052602081101561003357600080fd5b8101908080519060200190929190505050806000819055505061012f8061005b6000396000f3fe6080604052348015600f57600080fd5b5060043610603c5760003560e01c80632a1afcd91460415780636d4ce63c14605d578063812600df146079575b600080fd5b604760a4565b6040518082815260200191505060405180910390f35b606360aa565b6040518082815260200191505060405180910390f35b60a260048036036020811015608d57600080fd5b810190808035906020019092919050505060b3565b005b60005481565b60008054905090565b80600054016000819055507fc13aa85405f3616d514cfd2316b12181b047ed7f229bce08ce53c671f6f94f986000546040518082815260200191505060405180910390a15056fea265627a7a723158208fb1390ecdc6d669bf1855aed67a225931aee2c14ac2b8f5cd2ac5a8fb3a21af64736f6c63430005110032";

fn eph(s: &str) -> EncryptedPayloadHash {
    EncryptedPayloadHash::from_bytes(s.as_bytes())
}

fn word(v: u64) -> Vec<u8> {
    let mut w = vec![0u8; 32];
    w[24..].copy_from_slice(&v.to_be_bytes());
    w
}

/// `AccumulatorParsedABI.Pack("", big.NewInt(1))` appended to the binary
fn deploy_accumulator_contract() -> Vec<u8> {
    let mut d = hex(ACCUMULATOR_BIN);
    d.extend_from_slice(&word(1));
    d
}

/// `AccumulatorParsedABI.Pack("inc", big.NewInt(1))`
fn increment_accumulator_contract() -> Vec<u8> {
    let mut d = quorum_crypto::keccak256(b"inc(uint256)").0[..4].to_vec();
    d.extend_from_slice(&word(1));
    d
}

fn psi(s: &str) -> PrivateStateIdentifier {
    PrivateStateIdentifier(s.to_string())
}

fn b64(s: &str) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The chain is generated against a database with the public state written, then the blocks are
/// inserted into a fresh chain over a database that only has the genesis block (snapshots are
/// disabled as in Go).
fn build_chain(n: usize, config: &ChainConfig, quorum_config: Option<QuorumChainConfig>, gen: &mut dyn FnMut(usize, &mut BlockGen)) -> (Vec<Arc<Block>>, Arc<BlockChain>) {
    let (_, test_address) = test_key();
    let testdb = new_memory_database();
    let genesis = Arc::new(genesis_block_for_testing(&testdb, test_address, U256::from(1000000000u64)));
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    let cfg = Arc::new(config.clone());
    let (blocks, _) = generate_chain(Some(cfg.clone()), &genesis, &engine, &testdb, n, Some(gen));

    // recreate the DB so that we don't have the public state written already by the block generation logic
    let testdb = new_memory_database();
    genesis_block_for_testing(&testdb, test_address, U256::from(1000000000u64));

    // disable snapshots
    let testing_cache_config = CacheConfig {
        trie_clean_limit: 256,
        trie_dirty_limit: 256,
        trie_time_limit: Duration::from_secs(5 * 60),
        // TODO - figure out why is the snapshot causing panics when enabled during the test
        snapshot_limit: 0,
        snapshot_wait: true,
        ..CacheConfig::default()
    };
    let blockchain = BlockChain::new(testdb, Some(testing_cache_config), cfg, engine, VmConfig::default(), None, None, quorum_config).expect("new chain");
    (blocks, blockchain)
}

fn signed(tx: Transaction) -> Arc<Transaction> {
    let (key, _) = test_key();
    Arc::new(sign_tx(&tx, &QuorumPrivateTxSigner, &key).unwrap())
}

fn contract1() -> Address {
    quorum_vm::evm::create_address(&test_key().1, 0)
}

fn contract2() -> Address {
    quorum_vm::evm::create_address(&test_key().1, 1)
}

fn hash_of(n: u64) -> Hash {
    let mut h = [0u8; 32];
    h[24..].copy_from_slice(&n.to_be_bytes());
    Hash(h)
}

fn has(bc: &BlockChain, h: &Hash) -> bool {
    bc.db.has(&h.0).unwrap()
}

// ------------------------------------------------------------------------- blockchain_cache_provider_test.go

fn build_cache_provider_test_chain(n: usize, config: &ChainConfig, quorum_config: Option<QuorumChainConfig>) -> (Vec<Arc<Block>>, Arc<BlockChain>) {
    let (_, test_address) = test_key();
    let deploy = eph("deployContract");
    let increment = eph("incContract");
    // The generated chain deploys one Accumulator contracts which is incremented every block
    let mut gen = |i: usize, block: &mut BlockGen| {
        block.set_coinbase(Address::ZERO);
        let tx = if i == 0 {
            Transaction::new_contract_creation(block.tx_nonce(&test_address), U256::ZERO, TEST_GAS, U256::ZERO, deploy.bytes().to_vec())
        } else {
            Transaction::new_transaction(block.tx_nonce(&test_address), contract1(), U256::ZERO, TEST_GAS, U256::ZERO, increment.bytes().to_vec())
        };
        block.add_tx(signed(tx));
    };
    build_chain(n, config, quorum_config, &mut gen)
}

fn build_mock_ptm() -> MockPtm {
    MockPtm {
        rules: vec![
            (eph("deployContract"), vec!["AAA".into()], deploy_accumulator_contract()),
            (eph("incContract"), vec!["AAA".into()], increment_accumulator_contract()),
            (EncryptedPayloadHash::default(), Vec::new(), EncryptedPayloadHash::default().bytes().to_vec()),
        ],
        ..Default::default()
    }
}

#[test]
fn test_segregated_cache_provider() {
    let _g = PtmGuard::install(build_mock_ptm());
    let (_, test_address) = test_key();

    let (blocks, blockchain) = build_cache_provider_test_chain(11, &QUORUM_TEST_CHAIN_CONFIG, None);

    let (count, err) = blockchain.insert_chain(&blocks);

    assert!(err.is_ok(), "{err:?}");
    assert_eq!(blocks.len(), count);

    let last_block = blocks.last().unwrap();

    let (statedb_last, private_state_repo_last) = blockchain.state_at(&last_block.root()).unwrap();

    assert_eq!(blocks.len() as u64, statedb_last.get_nonce(&test_address));
    let private_state = private_state_repo_last.default_state().unwrap();
    let acc_private_state_state_last = private_state.get_state(&contract1(), &Hash::ZERO);
    assert_eq!(hash_of(blocks.len() as u64), acc_private_state_state_last);

    // retrieve the state at block height 1
    let block1 = &blocks[1];

    let (statedb_b1, private_state_repo_b1) = blockchain.state_at(&block1.root()).unwrap();

    assert_eq!(2, statedb_b1.get_nonce(&test_address));
    let private_state = private_state_repo_b1.default_state().unwrap();
    let private_state_root = private_state.intermediate_root(false);
    let acc_private_state_state_b1 = private_state.get_state(&contract1(), &Hash::ZERO);
    assert_eq!(hash_of(2), acc_private_state_state_b1);

    // check that the private state root has already been written to the DB
    assert!(has(&blockchain, &private_state_root));
}

#[test]
fn test_unified_cache_provider() {
    let _g = PtmGuard::install(build_mock_ptm());
    let (_, test_address) = test_key();

    let (blocks, blockchain) = build_cache_provider_test_chain(130, &QUORUM_TEST_CHAIN_CONFIG, Some(QuorumChainConfig::new(false, false, false, true)));

    let (count, err) = blockchain.insert_chain(&blocks[..129]);

    assert!(err.is_ok(), "{err:?}");
    assert_eq!(129, count);

    let last_block = &blocks[128];

    let (statedb, private_state_repo) = blockchain.state_at(&last_block.root()).unwrap();

    assert_eq!(129, statedb.get_nonce(&test_address));
    let private_state = private_state_repo.default_state().unwrap();
    let acc_private_state = private_state.get_state(&contract1(), &Hash::ZERO);
    assert_eq!(hash_of(129), acc_private_state);

    // The following is an attempt to explain the process by which the trie nodes corresponding to
    // privateState are being garbage collected due to the TriesInMemory limit implemented in the
    // blockchain (see the Go test for the explanation).

    // retrieve the state at block height 2
    let block1 = &blocks[1];
    let (statedb_b1, private_state_repo_b1) = blockchain.state_at(&block1.root()).unwrap();

    assert_eq!(2, statedb_b1.get_nonce(&test_address));
    let private_state = private_state_repo_b1.default_state().unwrap();
    let private_state_root = private_state.intermediate_root(false);
    let acc_private_state_b1 = private_state.get_state(&contract1(), &Hash::ZERO);
    assert_eq!(hash_of(2), acc_private_state_b1);

    // check that the roots have NOT been written to the underlying DB
    assert!(!has(&blockchain, &block1.root()));
    assert!(!has(&blockchain, &private_state_root));

    // check that the roots are available in the cache
    let data = blockchain.state_cache().trie_db().node(&block1.root()).expect("block root in the cache");
    assert!(!data.is_empty());
    let data = blockchain.state_cache().trie_db().node(&private_state_root).expect("private state root in the cache");
    assert!(!data.is_empty());

    // Process block 130 and reassess the underlying DB and the cache. When block 130 is processed
    // the "chosen" in blockchain becomes 2 (130 - TriesInMemory) and the public root hash PUB(BL2)
    // is being de-referenced and the private state root is de-referenced with it.
    let (count, err) = blockchain.insert_chain(&blocks[129..]);

    assert!(err.is_ok(), "{err:?}");
    assert_eq!(1, count);

    // check that the roots have NOT been written to the underlying DB
    assert!(!has(&blockchain, &block1.root()));
    assert!(!has(&blockchain, &private_state_root));

    // check that the roots have been garbage collected (removed) from the cache
    assert!(blockchain.state_cache().trie_db().node(&block1.root()).is_err(), "not found");
    assert!(blockchain.state_cache().trie_db().node(&private_state_root).is_err(), "not found");
}

// ------------------------------------------------------------------------- blockchain_cache_provider_mps_test.go

fn build_cache_provider_mps_test_chain(n: usize, config: &ChainConfig, quorum_config: Option<QuorumChainConfig>) -> (Vec<Arc<Block>>, Arc<BlockChain>) {
    let (_, test_address) = test_key();
    let deploy = eph("deployContract");
    let inc_ps1 = eph("incContractPS1");
    let inc_ps1_ps2 = eph("incContractPS1PS2");
    // The generated chain deploys two Accumulator contracts
    // - Accumulator contract 1 is incremented every 1 and 2 blocks for PS1 and PS1&PS2 respectively
    // - Accumulator contract 2 is incremented every block for both PS1 and PS2
    let mut gen = |i: usize, block: &mut BlockGen| {
        block.set_coinbase(Address::ZERO);
        if i == 0 {
            for _ in 0..2 {
                let tx = Transaction::new_contract_creation(block.tx_nonce(&test_address), U256::ZERO, TEST_GAS, U256::ZERO, deploy.bytes().to_vec());
                block.add_tx(signed(tx));
            }
        } else {
            let first = if i % 2 == 1 { &inc_ps1 } else { &inc_ps1_ps2 };
            let tx = Transaction::new_transaction(block.tx_nonce(&test_address), contract1(), U256::ZERO, TEST_GAS, U256::ZERO, first.bytes().to_vec());
            block.add_tx(signed(tx));
            let tx = Transaction::new_transaction(block.tx_nonce(&test_address), contract2(), U256::ZERO, TEST_GAS, U256::ZERO, inc_ps1_ps2.bytes().to_vec());
            block.add_tx(signed(tx));
        }
    };
    build_chain(n, config, quorum_config, &mut gen)
}

fn build_mock_mps_ptm() -> MockPtm {
    let pg = |name: &str, desc: &str, members: &[&str]| PrivacyGroup {
        type_: "RESIDENT".into(),
        name: name.into(),
        privacy_group_id: b64(name),
        description: desc.into(),
        from: String::new(),
        members: Some(members.iter().map(|s| s.to_string()).collect()),
    };
    MockPtm {
        rules: vec![
            (eph("deployContract"), vec!["AAA".into(), "CCC".into()], deploy_accumulator_contract()),
            (eph("incContractPS1"), vec!["AAA".into()], increment_accumulator_contract()),
            (eph("incContractPS1PS2"), vec!["AAA".into(), "CCC".into()], increment_accumulator_contract()),
            (EncryptedPayloadHash::default(), Vec::new(), EncryptedPayloadHash::default().bytes().to_vec()),
        ],
        groups: vec![pg("PS1", "Resident Group 1", &["AAA", "BBB"]), pg("PS2", "Resident Group 2", &["CCC", "DDD"])],
        ..Default::default()
    }
}

#[test]
fn test_segregated_cache_provider_mps() {
    let _g = PtmGuard::install(build_mock_mps_ptm());
    let (_, test_address) = test_key();

    let (blocks, blockchain) = build_cache_provider_mps_test_chain(11, &QUORUM_MPS_TEST_CHAIN_CONFIG, None);

    let (count, err) = blockchain.insert_chain(&blocks);

    assert!(err.is_ok(), "{err:?}");
    assert_eq!(blocks.len(), count);

    let last_block = blocks.last().unwrap();

    let (statedb_last, repo_last) = blockchain.state_at(&last_block.root()).unwrap();

    assert_eq!(2 * blocks.len() as u64, statedb_last.get_nonce(&test_address));
    let ps1 = repo_last.state_psi(&psi("PS1")).unwrap();
    assert_eq!(hash_of(blocks.len() as u64), ps1.get_state(&contract1(), &Hash::ZERO));

    let ps2 = repo_last.state_psi(&psi("PS2")).unwrap();
    // PS2 is incremented every other block - thus the (len(blocks)+1)/2 formula
    assert_eq!(hash_of(((blocks.len() + 1) / 2) as u64), ps2.get_state(&contract1(), &Hash::ZERO));

    // retrieve the state at block height 1
    let block1 = &blocks[1];

    let (statedb_b1, repo_b1) = blockchain.state_at(&block1.root()).unwrap();

    assert_eq!(4, statedb_b1.get_nonce(&test_address));
    let ps1 = repo_b1.state_psi(&psi("PS1")).unwrap();
    let ps1_root = ps1.intermediate_root(false);
    assert_eq!(hash_of(2), ps1.get_state(&contract1(), &Hash::ZERO));

    let ps2 = repo_b1.state_psi(&psi("PS2")).unwrap();
    let ps2_root = ps2.intermediate_root(false);
    assert_eq!(hash_of(1), ps2.get_state(&contract1(), &Hash::ZERO));

    // check that both roots have already been written to the underlying DB
    assert!(has(&blockchain, &ps1_root));
    assert!(has(&blockchain, &ps2_root));
}

#[test]
fn test_unified_cache_provider_mps() {
    let _g = PtmGuard::install(build_mock_mps_ptm());
    let (_, test_address) = test_key();

    let (blocks, blockchain) = build_cache_provider_mps_test_chain(130, &QUORUM_MPS_TEST_CHAIN_CONFIG, Some(QuorumChainConfig::new(true, false, false, true)));

    let (count, err) = blockchain.insert_chain(&blocks[..129]);

    assert!(err.is_ok(), "{err:?}");
    assert_eq!(129, count);

    let last_block = &blocks[128];

    let (statedb, repo) = blockchain.state_at(&last_block.root()).unwrap();

    assert_eq!(258, statedb.get_nonce(&test_address));
    let ps1 = repo.state_psi(&psi("PS1")).unwrap();
    assert_eq!(hash_of(129), ps1.get_state(&contract1(), &Hash::ZERO));

    let ps2 = repo.state_psi(&psi("PS2")).unwrap();
    // PS2 is incremented every other block - thus the (len(blocks)+1)/2 formula
    assert_eq!(hash_of(65), ps2.get_state(&contract1(), &Hash::ZERO));

    // retrieve the state at block height 2
    let block1 = &blocks[1];
    let (statedb_b1, repo_b1) = blockchain.state_at(&block1.root()).unwrap();

    assert_eq!(4, statedb_b1.get_nonce(&test_address));
    let ps1 = repo_b1.state_psi(&psi("PS1")).unwrap();
    let ps1_root = ps1.intermediate_root(false);
    assert_eq!(hash_of(2), ps1.get_state(&contract1(), &Hash::ZERO));

    let ps2 = repo_b1.state_psi(&psi("PS2")).unwrap();
    let ps2_root = ps2.intermediate_root(false);
    assert_eq!(hash_of(1), ps2.get_state(&contract1(), &Hash::ZERO));

    // check that the roots have NOT been written to the underlying DB
    assert!(!has(&blockchain, &block1.root()));
    assert!(!has(&blockchain, &ps1_root));
    assert!(!has(&blockchain, &ps2_root));

    // check that the roots are available in the cache
    for r in [block1.root(), ps1_root, ps2_root] {
        let data = blockchain.state_cache().trie_db().node(&r).expect("root in the cache");
        assert!(!data.is_empty());
    }

    // Process block 130 and reassess the underlying DB and the cache: the public root PUB(BL2) is
    // de-referenced, then the trie of private states and the private state roots PS1(BL2) and
    // PS2(BL2) with it; all nodes without parents are garbage collected from the cache.
    let (count, err) = blockchain.insert_chain(&blocks[129..]);

    assert!(err.is_ok(), "{err:?}");
    assert_eq!(1, count);

    // check that the roots have NOT been written to the underlying DB
    assert!(!has(&blockchain, &block1.root()));
    assert!(!has(&blockchain, &ps1_root));
    assert!(!has(&blockchain, &ps2_root));

    // check that the roots have been garbage collected (removed) from the cache
    for r in [block1.root(), ps1_root, ps2_root] {
        assert!(blockchain.state_cache().trie_db().node(&r).is_err(), "not found");
    }
}

#[allow(dead_code)]
fn _unused(_: HashMap<u8, u8>) {}
