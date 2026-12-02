//! Port of `core/genesis_test.go`.

use quorum_common::{Address, Hash, U256};
use quorum_core::genesis::*;
use quorum_ethdb::rawdb;
use quorum_params::*;

#[test]
fn test_default_genesis_block() {
    let block = default_genesis_block().to_block(None);
    assert_eq!(block.hash(), *MAINNET_GENESIS_HASH, "wrong mainnet genesis hash");
    let block = default_ropsten_genesis_block().to_block(None);
    assert_eq!(block.hash(), *ROPSTEN_GENESIS_HASH, "wrong ropsten genesis hash");
}

#[test]
fn test_setup_genesis() {
    // Quorum: customized test cases for quorum
    let mut alloc = GenesisAlloc::new();
    let mut a1 = Address::ZERO;
    a1.0[0] = 1;
    let mut k = Hash::ZERO;
    k.0[0] = 1;
    alloc.insert(
        a1,
        GenesisAccount { balance: U256::from(1u8), storage: [(k, k)].into_iter().collect(), ..Default::default() },
    );
    let mut customg = Genesis {
        config: Some(ChainConfig { homestead_block: Some(U256::from(3u8)), is_quorum: true, ..Default::default() }),
        alloc,
        ..Default::default()
    };

    // genesis without ChainConfig
    {
        let db = rawdb::new_memory_database();
        let mut g = Genesis::default();
        let r = setup_genesis_block(&db, Some(&mut g));
        assert_eq!(r.err, Some(SetupError::NoConfig));
        assert_eq!(r.err.unwrap().to_string(), "genesis has no chain configuration");
        assert_eq!(r.config, *ALL_ETHASH_PROTOCOL_CHANGES);
        assert_eq!(r.hash, Hash::ZERO);
    }
    // no block in DB, genesis == nil
    {
        let db = rawdb::new_memory_database();
        let r = setup_genesis_block(&db, None);
        assert!(r.err.is_none(), "{:?}", r.err);
        assert_eq!(r.hash, *MAINNET_GENESIS_HASH);
        // (Go mutates the shared MainnetChainConfig pointer with the default size limit)
        let mut want = MAINNET_CHAIN_CONFIG.clone();
        if want.transaction_size_limit == 0 {
            want.transaction_size_limit = 64;
        }
        assert_eq!(r.config, want);
        let stored = rawdb::read_block(&*db, &r.hash, 0).unwrap();
        assert_eq!(stored.hash(), r.hash);
    }
    // mainnet block in DB, genesis == nil
    {
        let db = rawdb::new_memory_database();
        default_genesis_block().must_commit(&db);
        let r = setup_genesis_block(&db, None);
        assert!(r.err.is_none(), "{:?}", r.err);
        assert_eq!(r.hash, *MAINNET_GENESIS_HASH);
        assert_eq!(r.config, *MAINNET_CHAIN_CONFIG);
        let stored = rawdb::read_block(&*db, &r.hash, 0).unwrap();
        assert_eq!(stored.hash(), r.hash);
    }
    // genesis with incorrect SizeLimit
    {
        let db = rawdb::new_memory_database();
        let c = customg.config.as_mut().unwrap();
        c.transaction_size_limit = 100000;
        c.max_code_size = 32;
        let r = setup_genesis_block(&db, Some(&mut customg));
        assert_eq!(r.err.map(|e| e.to_string()), Some("Genesis transaction size limit must be between 32 and 128".to_string()));
        assert_eq!(Some(&r.config), customg.config.as_ref());
        assert_eq!(r.hash, Hash::ZERO);
    }
    // genesis with incorrect max code size
    {
        let db = rawdb::new_memory_database();
        let c = customg.config.as_mut().unwrap();
        c.transaction_size_limit = 64;
        c.max_code_size = 100000;
        let r = setup_genesis_block(&db, Some(&mut customg));
        assert_eq!(r.err.map(|e| e.to_string()), Some("Genesis max code size must be between 24 and 128".to_string()));
        assert_eq!(Some(&r.config), customg.config.as_ref());
        assert_eq!(r.hash, Hash::ZERO);
    }
}

/// TestGenesisHashes checks the congruity of default genesis data to corresponding hardcoded
/// genesis hash values.
#[test]
fn test_genesis_hashes() {
    let cases: Vec<(Genesis, Hash)> = vec![
        (default_genesis_block(), *MAINNET_GENESIS_HASH),
        (default_goerli_genesis_block(), *GOERLI_GENESIS_HASH),
        (default_ropsten_genesis_block(), *ROPSTEN_GENESIS_HASH),
        (default_rinkeby_genesis_block(), *RINKEBY_GENESIS_HASH),
        (default_yolo_v3_genesis_block(), *YOLO_V3_GENESIS_HASH),
    ];
    for (i, (g, hash)) in cases.iter().enumerate() {
        let b = g.must_commit(&rawdb::new_memory_database());
        assert_eq!(b.hash(), *hash, "case {i}");
    }
}
