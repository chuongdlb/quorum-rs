//! Rule 10 (backward compatibility) for genesis: a `chaindata` written by the real Go `geth`.
//!
//! By default the test unpacks a copy of the auditor's archive `D2-qbft-full-snap.tar.gz`
//! (`/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs`, genesis
//! `acceptance/bench/inputs/gen/genesis-qbft1.json`) and fails when it is missing. The
//! environment variables `QUORUM_GO_DATADIR` / `QUORUM_GO_GENESIS` override the locations;
//! `QUORUM_NO_GO_ORACLE=1` is the only opt-out (printed).

use quorum_core::genesis::{setup_genesis_block, Genesis, SetupError};
use quorum_common::{Hash, U256};
use quorum_ethdb::rawdb;
use std::path::{Path, PathBuf};

const ARCHIVE_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs";

/// Rule 11: the Go datadir of the test is, by default, a fresh unpacked copy of the auditor's
/// archive `D2-qbft-full-snap` (`QUORUM_GO_DATADIR` may point somewhere else). Returns `None`
/// only for the explicit opt-out `QUORUM_NO_GO_ORACLE=1` (printed); a missing archive fails.
fn go_datadir(work: &Path) -> Option<PathBuf> {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("QUORUM_NO_GO_ORACLE=1: SKIPPING the test on the Go datadir (nothing was verified)");
        return None;
    }
    if let Ok(d) = std::env::var("QUORUM_GO_DATADIR") {
        assert!(Path::new(&d).join("geth").join("chaindata").is_dir(), "QUORUM_GO_DATADIR={d} has no geth/chaindata");
        return Some(PathBuf::from(d));
    }
    let dir = std::env::var("QUORUM_GO_DATADIR_ARCHIVES").unwrap_or_else(|_| ARCHIVE_DIR.to_string());
    let archive = Path::new(&dir).join("D2-qbft-full-snap.tar.gz");
    assert!(archive.is_file(), "Go datadir archive {} is missing (set QUORUM_NO_GO_ORACLE=1 to opt out)", archive.display());
    let unpack = work.join("unpacked");
    std::fs::create_dir_all(&unpack).unwrap();
    let st = std::process::Command::new("tar").arg("xzf").arg(&archive).arg("-C").arg(&unpack).status().expect("tar");
    assert!(st.success(), "unpacking {} failed", archive.display());
    let data = unpack.join("D2-qbft-full-snap").join("data");
    assert!(data.join("geth").join("chaindata").is_dir(), "archive layout: no data/geth/chaindata");
    Some(data)
}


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
    let top = std::env::current_exe().unwrap().parent().unwrap().join(format!("go-datadir-top-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    std::fs::create_dir_all(&top).unwrap();
    let Some(datadir) = go_datadir(&top) else { return };
    let genesis_file = std::env::var("QUORUM_GO_GENESIS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../acceptance/bench/inputs/gen/genesis-qbft1.json").to_string());
    assert!(Path::new(&genesis_file).is_file(), "genesis {genesis_file} is missing");
    let work = top.join("work");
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
    let _ = std::fs::remove_dir_all(&top);
}
