//! Port of `core/dao_test.go` (child of `blockchain.rs`: it commits the chain's trie database).

use super::*;
use crate::genesis::Genesis;
use quorum_consensus::ethash::Ethash;
use quorum_ethdb::rawdb::new_memory_database;
use crate::chain_makers::generate_chain;
use quorum_common::U256;
use quorum_params::{dao_fork_extra_range, ChainConfig, TEST_CHAIN_CONFIG};
use quorum_types::Block;
use quorum_vm::Config as VmConfig;

fn faker() -> Arc<dyn Engine> {
    Ethash::new_faker()
}

fn chain_of(db: &Arc<dyn Database>, conf: &ChainConfig) -> Arc<BlockChain> {
    BlockChain::new(db.clone(), None, Arc::new(conf.clone()), faker(), VmConfig::default(), None, None, None).unwrap()
}

/// The reversed `GetBlocksFromHash(head, number)` list (oldest first).
fn chain_blocks(bc: &BlockChain) -> Vec<Arc<Block>> {
    let head = bc.current_block();
    let mut blocks = bc.get_blocks_from_hash(&head.hash(), head.number_u64() as usize);
    blocks.reverse();
    blocks
}

/// Tests that DAO-fork enabled clients can properly filter out fork-commencing blocks based
/// on their extradata fields.
#[test]
fn test_dao_fork_range_extradata() {
    let fork_block = U256::from(32u64);

    // Generate a common prefix for both pro-forkers and non-forkers
    let db = new_memory_database();
    let gspec = Genesis::default();
    let genesis = Arc::new(gspec.must_commit(&db));
    let (prefix, _) = generate_chain(Some(Arc::new(TEST_CHAIN_CONFIG.clone())), &genesis, &faker(), &db, 31, None);

    // Create the concurrent, conflicting two nodes
    let pro_db = new_memory_database();
    gspec.must_commit(&pro_db);

    let mut pro_conf = TEST_CHAIN_CONFIG.clone();
    pro_conf.dao_fork_block = Some(fork_block);
    pro_conf.dao_fork_support = true;

    let pro_bc = chain_of(&pro_db, &pro_conf);

    let con_db = new_memory_database();
    gspec.must_commit(&con_db);

    let mut con_conf = TEST_CHAIN_CONFIG.clone();
    con_conf.dao_fork_block = Some(fork_block);
    con_conf.dao_fork_support = false;

    let con_bc = chain_of(&con_db, &con_conf);

    pro_bc.insert_chain(&prefix).1.unwrap_or_else(|e| panic!("pro-fork: failed to import chain prefix: {e}"));
    con_bc.insert_chain(&prefix).1.unwrap_or_else(|e| panic!("con-fork: failed to import chain prefix: {e}"));

    let gen1 = |conf: &ChainConfig, parent: &Arc<Block>, db: &Arc<dyn Database>| -> Vec<Arc<Block>> {
        generate_chain(Some(Arc::new(conf.clone())), parent, &faker(), db, 1, None).0
    };
    // A fresh chain with the given config, fed with the other camp's full chain and committed.
    let replay = |conf: &ChainConfig, from: &BlockChain, what: &str| -> (Arc<dyn Database>, Arc<BlockChain>) {
        let db = new_memory_database();
        gspec.must_commit(&db);
        let bc = chain_of(&db, conf);
        bc.insert_chain(&chain_blocks(from)).1.unwrap_or_else(|e| panic!("failed to import {what} chain for expansion: {e}"));
        bc.state_cache.trie_db().commit(bc.current_header().root, true, None).unwrap_or_else(|e| panic!("failed to commit {what} head for expansion: {e}"));
        (db, bc)
    };

    // Try to expand both pro-fork and non-fork chains iteratively with other camp's blocks
    let mut keep = Vec::new();
    for _ in 0..dao_fork_extra_range().as_limbs()[0] {
        // Create a pro-fork block, and try to feed into the no-fork chain
        let (db, bc) = replay(&con_conf, &con_bc, "contra-fork");
        let blocks = gen1(&pro_conf, &con_bc.current_block(), &db);
        assert!(con_bc.insert_chain(&blocks).1.is_err(), "contra-fork chain accepted pro-fork block: {:?}", blocks[0].hash());
        // Create a proper no-fork block for the contra-forker
        let blocks = gen1(&con_conf, &con_bc.current_block(), &db);
        con_bc.insert_chain(&blocks).1.unwrap_or_else(|e| panic!("contra-fork chain didn't accepted no-fork block: {e}"));
        keep.push(bc);

        // Create a no-fork block, and try to feed into the pro-fork chain
        let (db, bc) = replay(&pro_conf, &pro_bc, "pro-fork");
        let blocks = gen1(&con_conf, &pro_bc.current_block(), &db);
        assert!(pro_bc.insert_chain(&blocks).1.is_err(), "pro-fork chain accepted contra-fork block: {:?}", blocks[0].hash());
        // Create a proper pro-fork block for the pro-forker
        let blocks = gen1(&pro_conf, &pro_bc.current_block(), &db);
        pro_bc.insert_chain(&blocks).1.unwrap_or_else(|e| panic!("pro-fork chain didn't accepted pro-fork block: {e}"));
        keep.push(bc);
    }
    // Verify that contra-forkers accept pro-fork extra-datas after forking finishes
    let (db, bc) = replay(&con_conf, &con_bc, "contra-fork");
    let blocks = gen1(&pro_conf, &con_bc.current_block(), &db);
    con_bc.insert_chain(&blocks).1.unwrap_or_else(|e| panic!("contra-fork chain didn't accept pro-fork block post-fork: {e}"));
    keep.push(bc);

    // Verify that pro-forkers accept contra-fork extra-datas after forking finishes
    let (db, bc) = replay(&pro_conf, &pro_bc, "pro-fork");
    let blocks = gen1(&con_conf, &pro_bc.current_block(), &db);
    pro_bc.insert_chain(&blocks).1.unwrap_or_else(|e| panic!("pro-fork chain didn't accept contra-fork block post-fork: {e}"));
    keep.push(bc);

    for bc in keep {
        bc.stop();
    }
    pro_bc.stop();
    con_bc.stop();
}
