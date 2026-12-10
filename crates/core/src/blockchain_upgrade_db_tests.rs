//! Port of `core/upgrade_db_test.go` (a child of `blockchain.rs`: it uses the database of the chain).
//!
//! Differences from Go: `UpgradeDB` writes the chain config with `IsMPS` set to the database (the
//! Rust chain config is immutable), the test builds the second chain from a copy of the
//! configuration with `is_mps` set and checks that the stored config says the same.

use super::blockchain_psm_tests::{b64, build_test_chain, MockPtm, PtmGuard};
use super::*;
use crate::mps::upgrade_db;
use quorum_consensus::ethash::Ethash;
use quorum_params::QUORUM_TEST_CHAIN_CONFIG;
use quorum_private::engine::PrivacyGroup;
use quorum_types::PrivateStateIdentifier;

/// 1. Start the chain with isMPS=false and insert 3 blocks that each create a private contract.
/// 2. Iterate over the private receipts and extract each contract address. Verify that the contracts have non empty bytecode.
/// 3. Run mpsdbupbrade and start the chain with isMPS=true.
/// 4. Insert an extra block which adds a new private contract. Verify that all the contracts identified at step 2 are
///    still available in the "private" state and that all of the contracts are available as empty contracts in the empty
///    state.
#[test]
fn test_multiple_psmr_db_upgrade() {
    let private_pg = PrivacyGroup {
        type_: "RESIDENT".into(),
        name: "private".into(),
        privacy_group_id: b64("private"),
        description: "private".into(),
        from: String::new(),
        members: Some(vec!["CCC".into(), "DDD".into()]),
    };
    let _g = PtmGuard::install(MockPtm { parties: vec!["CCC".into()], groups: vec![private_pg], ..Default::default() });

    // DBUpgradeQuorumTestChainConfig
    let config = QUORUM_TEST_CHAIN_CONFIG.clone();
    assert!(!config.is_mps);

    let (blocks, _, blockchain) = build_test_chain(4, &config);
    let db = blockchain.db.clone();

    let (count, err) = blockchain.insert_chain(&blocks[0..3]);
    assert!(err.is_ok(), "{err:?}");
    assert_eq!(3, count);

    let receipts = |i: usize| blockchain.get_receipts_by_hash(&blocks[i].hash()).expect("receipts");
    let c1_address = receipts(0)[0].contract_address;
    let c2_address = receipts(1)[0].contract_address;
    let c3_address = receipts(2)[0].contract_address;
    assert!(c1_address != c2_address && c2_address != c3_address, "three contracts");
    // check that the C3 receipt is a flat receipt (PSReceipts field is nil)
    let c3_receipt = receipts(2)[0].clone();
    assert!(c3_receipt.ps_receipts.as_ref().map_or(true, |m| m.is_empty()));

    let standalone_state_repo = blockchain.private_state_manager().state_repository(&blocks[2].root()).unwrap();

    let standalone_state_db = standalone_state_repo.default_state().unwrap();

    for a in [c1_address, c2_address, c3_address] {
        assert!(standalone_state_db.exist(&a));
        assert_ne!(standalone_state_db.get_code_size(&a), 0);
    }

    // execute mpsdbupgrade
    upgrade_db(db.clone(), &*blockchain).expect("UpgradeDB");
    // UpgradeDB updates the chainconfig isMPS to true (in the database)
    let stored = rawdb::read_chain_config(&*db, &rawdb::read_canonical_hash(&*db, 0)).expect("stored chain config");
    assert!(stored.is_mps);

    blockchain.stop();

    // reinstantiate the blockchain with isMPS enabled
    let mut mps_config = config.clone();
    mps_config.is_mps = true;
    let blockchain = BlockChain::new(db.clone(), None, Arc::new(mps_config), Ethash::new_faker(), VmConfig::default(), None, None, None).expect("new chain");

    let (count, err) = blockchain.insert_chain(&blocks[3..]);
    assert!(err.is_ok(), "{err:?}");
    assert_eq!(1, count);

    let c4_address = blockchain.get_receipts_by_hash(&blocks[3].hash()).unwrap()[0].contract_address;

    let mps_state_repo = blockchain.private_state_manager().state_repository(&blocks[3].root()).unwrap();

    let empty_state_db = mps_state_repo.default_state().unwrap();
    let private_state_db = mps_state_repo.state_psi(&PrivateStateIdentifier::default_psi()).unwrap();

    for a in [c1_address, c2_address, c3_address, c4_address] {
        assert!(private_state_db.exist(&a));
        assert_ne!(private_state_db.get_code_size(&a), 0);
    }
    for a in [c1_address, c2_address, c3_address, c4_address] {
        assert!(empty_state_db.exist(&a));
        assert_eq!(empty_state_db.get_code_size(&a), 0);
    }

    // check the receipts has the PSReceipts field populated (due to the newly applied block)
    let c4_receipt = blockchain.get_receipts_by_hash(&blocks[3].hash()).unwrap()[0].clone();
    let ps = c4_receipt.ps_receipts.as_ref().expect("PSReceipts");
    assert!(ps.contains_key(&PrivateStateIdentifier::default_psi()));
    assert!(ps.contains_key(&PrivateStateIdentifier::empty_psi()));

    // check the block 3 receipts has been upgraded and it has PSReceipts field populated (by the upgrade process)
    let c3_receipt = blockchain.get_receipts_by_hash(&blocks[2].hash()).unwrap()[0].clone();
    let ps = c3_receipt.ps_receipts.as_ref().expect("PSReceipts");
    assert!(ps.contains_key(&PrivateStateIdentifier::default_psi()));
    assert!(ps.contains_key(&PrivateStateIdentifier::empty_psi()));
}
