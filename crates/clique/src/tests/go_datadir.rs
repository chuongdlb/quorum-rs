//! Rule 10 on a real Go clique data directory (acceptance archive `D1-clique-freezer`: 100,150
//! blocks, ancients populated, 98 stored `clique-<hash>` snapshots).
//!
//! The archive is looked up at its default location (the auditor's `datadirs` folder, checked
//! against `acceptance/compat/ARCHIVES.sha256`) and unpacked into a fresh temporary directory;
//! `QUORUM_GO_CLIQUE_DATADIR` may point at an already extracted `--datadir` instead. A missing
//! archive fails the test; the only opt-out is `QUORUM_NO_GO_ORACLE=1`. The test works on two
//! copies:
//!
//! * the Go-written `clique-` entries are read, parsed and re-encoded by Rust (byte-identical);
//! * Rust deletes them from its copy, verifies **every header of the chain** with
//!   `VerifyHeaders` (signatures, voting, turn-ness, checkpoints through the freezer and the
//!   key-value store) which makes the engine write its own `clique-` entries, and those must
//!   equal Go's byte for byte;
//! * the `clique_getSnapshot`/`clique_getSigners` answers the auditor recorded from the Go node
//!   (`acceptance/compat/expected/D1-clique-freezer.json`) equal the API's;
//! * the Go oracle then opens the Rust-written copy and the untouched copy and must produce
//!   the same snapshot JSON at a set of heights as Rust does.

use super::go_diff::{oracle, oracle_disabled};
use crate::*;
use quorum_common::Hash;
use quorum_consensus::{ChainHeaderReader, Engine};
use quorum_ethdb::rawdb;
use quorum_ethdb::{Closer, Iteratee, KeyValueWriter};
use quorum_params::ChainConfig;
use quorum_types::Header;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

struct DiskChain {
    config: ChainConfig,
    db: Arc<rawdb::FreezerDb>,
}

impl ChainHeaderReader for DiskChain {
    fn config(&self) -> &ChainConfig {
        &self.config
    }
    fn current_header(&self) -> Arc<Header> {
        let h = rawdb::read_head_header_hash(&*self.db);
        self.get_header_by_hash(&h).expect("head header")
    }
    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        rawdb::read_header(&*self.db, hash, number).map(Arc::new)
    }
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        let hash = rawdb::read_canonical_hash(&*self.db, number);
        if hash == Hash::ZERO {
            return None;
        }
        self.get_header(&hash, number)
    }
    fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        let number = rawdb::read_header_number(&*self.db, hash)?;
        self.get_header(hash, number)
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    // APFS clones where possible, plain copy otherwise
    let ok = Command::new("cp").arg("-cR").arg(from).arg(to).status().map(|s| s.success()).unwrap_or(false)
        || Command::new("cp").arg("-R").arg(from).arg(to).status().unwrap().success();
    assert!(ok, "copying {from:?}");
    let _ = std::fs::remove_file(to.join("LOCK"));
}

const ARCHIVE_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs";
/// `acceptance/compat` of this repository.
fn compat_dir() -> std::path::PathBuf {
    let rel = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/compat");
    if rel.exists() {
        rel
    } else {
        Path::new("/Users/henry/source/quorum-rs/acceptance/compat").to_path_buf()
    }
}

const ARCHIVE: &str = "D1-clique-freezer";

/// Unpacks the D1 archive (sha256 checked) below `work` and returns its `data` directory.
fn unpack_archive(work: &Path) -> std::path::PathBuf {
    let tarball = Path::new(ARCHIVE_DIR).join(format!("{ARCHIVE}.tar.gz"));
    assert!(tarball.exists(), "Go datadir archive {tarball:?} is missing");
    let sums = std::fs::read_to_string(compat_dir().join("ARCHIVES.sha256")).unwrap();
    let want = sums
        .lines()
        .find(|l| l.ends_with(&format!("{ARCHIVE}.tar.gz")))
        .and_then(|l| l.split_whitespace().next())
        .expect("archive listed in ARCHIVES.sha256");
    let out = Command::new("shasum").args(["-a", "256"]).arg(&tarball).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with(want), "sha256 of {tarball:?} differs from ARCHIVES.sha256");
    let st = Command::new("tar").arg("xzf").arg(&tarball).arg("-C").arg(work).status().unwrap();
    assert!(st.success(), "unpacking {tarball:?}");
    work.join(ARCHIVE).join("data")
}

fn clique_entries(db: &dyn Iteratee) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut it = db.new_iterator(b"clique-", &[]);
    let mut out = BTreeMap::new();
    while it.next() {
        out.insert(it.key().to_vec(), it.value().to_vec());
    }
    out
}

#[test]
fn go_clique_datadir() {
    if oracle_disabled("go_clique_datadir") {
        return;
    }
    let work = std::env::temp_dir().join(format!("clique-datadir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let datadir = match std::env::var("QUORUM_GO_CLIQUE_DATADIR") {
        Ok(d) => std::path::PathBuf::from(d),
        Err(_) => unpack_archive(&work),
    };
    let src = datadir.join("geth").join("chaindata");
    let (a, b) = (work.join("a"), work.join("b"));
    copy_tree(&src, &a);
    copy_tree(&src, &b);
    let open = |dir: &Path| rawdb::new_level_db_database_with_freezer(dir, 128, 128, dir.join("ancient"), "", false).unwrap();

    // 1. the Go-written entries parse and re-encode byte for byte
    let db_b = open(&b);
    let go_entries = clique_entries(&*db_b);
    assert_eq!(go_entries.len(), 98, "98 stored snapshots expected (genesis + 97 checkpoints)");
    for (k, v) in &go_entries {
        let snap = Snapshot::from_json(v).unwrap();
        assert_eq!(&snap.to_json(), v, "re-encoding of {}", hex::encode(k));
        assert_eq!(k[7..], snap.hash.0, "key is clique-<hash>");
    }

    let genesis = rawdb::read_canonical_hash(&*db_b, 0);
    let config = rawdb::read_chain_config(&*db_b, &genesis).expect("chain config");
    let clique_cfg = config.clique.expect("clique config");
    let chain = Arc::new(DiskChain { config, db: db_b.clone() });
    let head = header_number(&chain.current_header());
    assert_eq!(head, 100150);

    // 2. drop Go's entries from the working copy and let Rust rebuild them while verifying the
    //    whole chain, in InsertChain sized batches
    for k in go_entries.keys() {
        db_b.delete(k).unwrap();
    }
    assert!(clique_entries(&*db_b).is_empty());
    let engine = Clique::new(&clique_cfg, db_b.clone());
    let started = std::time::Instant::now();
    let mut next = 1u64;
    while next <= head {
        let end = (next + 2047).min(head);
        let headers: Vec<Arc<Header>> = (next..=end).map(|n| chain.get_header_by_number(n).expect("canonical header")).collect();
        let (abort, results) = engine.verify_headers(chain.clone(), headers, vec![true; (end - next + 1) as usize]);
        for n in next..=end {
            if let Err(e) = results.recv().unwrap() {
                panic!("Rust rejected block {n} of the Go chain: {e}");
            }
        }
        abort.close();
        next = end + 1;
    }
    eprintln!("verified {head} Go clique headers in {:?}", started.elapsed());
    let rust_entries = clique_entries(&*db_b);
    assert_eq!(rust_entries.len(), go_entries.len());
    assert_eq!(rust_entries, go_entries, "snapshots written by Rust differ from Go's");

    // the answers recorded from the Go node at the head
    let expected: Value = serde_json::from_slice(
        &std::fs::read(compat_dir().join("expected/D1-clique-freezer.json")).unwrap(),
    )
    .unwrap();
    let api = Api::new(chain.clone(), engine.clone());
    let mut checked = 0;
    for entry in expected["answers"].as_array().unwrap() {
        let method = entry[0][0].as_str().unwrap();
        let want = &entry[1]["result"];
        match method {
            "clique_getSnapshot" => {
                assert_eq!(&serde_json::to_value(&*api.get_snapshot(None).unwrap()).unwrap(), want);
                checked += 1;
            }
            "clique_getSigners" => {
                assert_eq!(&serde_json::to_value(api.get_signers(None).unwrap()).unwrap(), want);
                checked += 1;
            }
            _ => {}
        }
    }
    assert_eq!(checked, 2, "expected clique answers not found in D1-clique-freezer.json");

    // snapshots at several heights, from Rust's engine
    let heights: Vec<u64> = vec![0, 1, 7, 1023, 1024, 1025, 5000, 10121, 10122, 10123, 33333, 50000, 99328, 99329, 100000, head];
    let mut rust_snaps = BTreeMap::new();
    for h in &heights {
        let header = chain.get_header_by_number(*h).unwrap();
        let snap = engine.snapshot(&*chain, *h, header.hash(), &[]).unwrap();
        rust_snaps.insert(h.to_string(), String::from_utf8(snap.to_json()).unwrap());
    }
    // the freezer-aware author lookup works on frozen and live blocks alike
    for n in [1u64, 9000, 10122, 60000, head] {
        let hdr = chain.get_header_by_number(n).unwrap();
        let signer = engine.author(&hdr).unwrap();
        let snap = engine.snapshot(&*chain, n - 1, hdr.parent_hash, &[]).unwrap();
        assert!(snap.signers.contains(&signer));
    }
    let _ = db_b.close();
    drop(engine);
    drop(chain);
    drop(db_b);

    // 3. Go reads the Rust written database and the untouched one
    let hs: Vec<String> = heights.iter().map(|h| h.to_string()).collect();
    let run = |dir: &Path| -> BTreeMap<String, String> {
        let ancient = dir.join("ancient");
        let mut args = vec!["chain", dir.to_str().unwrap(), ancient.to_str().unwrap()];
        args.extend(hs.iter().map(|s| s.as_str()));
        let v: Value = serde_json::from_slice(&oracle(&args)).unwrap();
        v.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect()
    };
    let go_on_rust_db = run(&b);
    let go_on_go_db = run(&a);
    for (h, s) in &go_on_go_db {
        assert!(!s.starts_with("error"), "Go failed at {h}: {s}");
    }
    assert_eq!(go_on_rust_db, go_on_go_db, "Go answers differ between the Go-written and the Rust-written snapshots");
    assert_eq!(rust_snaps, go_on_go_db, "Rust and Go compute different snapshots from the same chain");
    let _ = std::fs::remove_dir_all(&work);
}
