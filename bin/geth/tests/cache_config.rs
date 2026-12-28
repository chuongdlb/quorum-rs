//! KNOWN-ISSUES.md issue 1 through the real node configuration: the `CacheConfig` built by the
//! node (`cache_config_from_eth`) must persist the head state for a node that only follows the
//! chain by importing blocks from peers, so a restart without a clean shutdown reopens at the
//! imported tip. The test does not set `persist_head_state` itself.

use quorum_common::Address;
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::blockchain::BlockChain;
use quorum_core::chain_makers::{generate_chain, BlockGen};
use quorum_core::genesis::Genesis;
use quorum_ethdb::rawdb::{self, new_level_db_database_with_freezer};
use quorum_ethdb::{Closer, Database};
use quorum_geth::config::EthConfig;
use quorum_geth::ethereum::cache_config_from_eth;
use quorum_params::TEST_CHAIN_CONFIG;
use std::sync::Arc;

#[test]
fn peer_follow_through_real_node_config_persists_head() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let datadir = std::env::temp_dir().join(format!("quorum-geth-cache-config-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&datadir);
    let open = || -> Arc<dyn Database> { new_level_db_database_with_freezer(&datadir, 16, 16, &datadir, "", false).expect("open persistent db") };

    let config = Arc::new(TEST_CHAIN_CONFIG.clone());
    let engine: Arc<dyn Engine> = Ethash::new_full_faker();
    // The real node's cache configuration comes from its EthConfig; persist_head_state must be
    // enabled by the node config path, not by this test.
    let cache_config = cache_config_from_eth(&EthConfig::default(), datadir.join("triecache").to_str().unwrap().to_string());
    assert!(cache_config.persist_head_state, "the real node config must persist the head state (KNOWN-ISSUES.md issue 1)");

    let db = open();
    let genesis = Arc::new(Genesis::default().must_commit(&db));
    let chain = BlockChain::new(db.clone(), Some(cache_config.clone()), config.clone(), engine.clone(), quorum_vm::Config::default(), None, None, None).expect("create chain");
    let mut g = |_i: usize, b: &mut BlockGen| b.set_coinbase(Address::from([0x01u8; 20]));
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &quorum_ethdb::rawdb::new_memory_database(), 16, Some(&mut g));
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: {e}"));
    let tip = blocks.last().unwrap();
    let (tip_hash, tip_number) = (tip.hash(), tip.number_u64());
    drop(chain);
    let _ = db.close();

    let db2 = open();
    let reopened = BlockChain::new(db2.clone(), Some(cache_config), config, engine, quorum_vm::Config::default(), None, None, None).expect("reopen chain");
    assert_eq!(rawdb::read_head_block_hash(&*db2), tip_hash, "persisted head block marker is stale");
    assert_eq!(rawdb::read_head_header_hash(&*db2), tip_hash, "persisted head header marker is stale");
    assert_eq!(rawdb::read_head_fast_block_hash(&*db2), tip_hash, "persisted head fast block marker is stale");
    assert_eq!(reopened.current_block().hash(), tip_hash, "reopened head block mismatch");
    assert_eq!(reopened.current_header().hash(), tip_hash, "reopened head header mismatch");
    assert_eq!(reopened.current_fast_block().hash(), tip_hash, "reopened head fast block mismatch");
    assert_eq!(reopened.current_block().number_u64(), tip_number);
    reopened.stop();
    let _ = db2.close();
    let _ = std::fs::remove_dir_all(&datadir);
}
