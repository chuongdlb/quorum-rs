//! Rule 10 (backward compatibility) for genesis: a `chaindata` written by the real Go `geth`.
//!
//! Set `QUORUM_GO_DATADIR` to the `--datadir` of a Go node (the folder that holds
//! `geth/chaindata`) and `QUORUM_GO_GENESIS` to the genesis JSON it was initialised with
//! (e.g. `acceptance/bench/inputs/gen/genesis-qbft1.json` for the D2 archive of
//! `acceptance/compat/make_datadirs.py`). Without the variables the test is a no-op.

use quorum_core::genesis::{setup_genesis_block, Genesis, SetupError};
use quorum_common::{Hash, U256};
use quorum_ethdb::rawdb;
use std::path::Path;

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == "LOCK" {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

#[test]
fn go_written_chaindata_genesis() {
    let (Ok(datadir), Ok(genesis_file)) = (std::env::var("QUORUM_GO_DATADIR"), std::env::var("QUORUM_GO_GENESIS")) else {
        eprintln!("QUORUM_GO_DATADIR / QUORUM_GO_GENESIS not set: skipping");
        return;
    };
    let work = std::env::current_exe().unwrap().parent().unwrap().join(format!("go-datadir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    copy_tree(&Path::new(&datadir).join("geth").join("chaindata"), &work);
    let db = rawdb::new_level_db_database(&work, 16, 16, "", false).unwrap();

    let stored = rawdb::read_canonical_hash(&*db, 0);
    assert_ne!(stored, Hash::ZERO, "the Go datadir has no genesis block");

    // 1. the genesis JSON of the node reproduces the stored genesis hash (state root, extra data,
    //    header fields, Quorum fields), via `Genesis::from_json` + `to_block`
    let json = std::fs::read(&genesis_file).unwrap();
    let mut g = Genesis::from_json(&json).unwrap();
    assert_eq!(g.to_block(None).hash(), stored, "genesis hash differs from the one Go stored");

    // 2. with no genesis, the config Go stored (including the txnSizeLimit default Go wrote at
    //    `geth init`) and the genesis hash are returned unchanged
    let stored_config = rawdb::read_chain_config(&*db, &stored).expect("Go stored a chain config");
    let r = setup_genesis_block(&db, None);
    assert!(r.err.is_none(), "SetupGenesisBlock(nil) on a Go database: {:?}", r.err);
    assert_eq!(r.hash, stored);
    assert_eq!(serde_json::to_string(&r.config).unwrap(), serde_json::to_string(&stored_config).unwrap(), "chain config differs from the one Go stored");
    assert_eq!(stored_config.transaction_size_limit, 64, "Go init stores the default txnSizeLimit");

    // 3. SetupGenesisBlock with the same genesis JSON: compatible and the same hash. Go returns
    //    the config of the genesis JSON as is (txnSizeLimit 0: the default is only applied when
    //    the genesis block is first written) and stores it.
    let r = setup_genesis_block(&db, Some(&mut g));
    assert!(r.err.is_none(), "SetupGenesisBlock on a Go database: {:?}", r.err);
    assert_eq!(r.hash, stored);
    let mut expect = stored_config.clone();
    expect.transaction_size_limit = 0;
    assert_eq!(serde_json::to_string(&r.config).unwrap(), serde_json::to_string(&expect).unwrap());

    // 4. a different genesis is rejected with a mismatch (as Go does)
    let mut other = Genesis::from_json(&json).unwrap();
    other.gas_limit += 1;
    let r = setup_genesis_block(&db, Some(&mut other));
    assert!(matches!(r.err, Some(SetupError::Mismatch(_))), "expected a genesis mismatch, got {:?}", r.err);
    let _ = U256::ZERO;
    drop(db);
    let _ = std::fs::remove_dir_all(&work);
}
