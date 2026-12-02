//! Differentials against the real Go clique engine (`tests/oracle`, which links the GoQuorum
//! tree): random chains with every kind of invalid header, and Go-written chaindata.

use super::chain::*;
use crate::*;
use quorum_common::Hash;
use quorum_consensus::{ChainHeaderReader, Engine};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::Iteratee;
use quorum_params::CliqueConfig;
use quorum_types::Header;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

pub const GO_BIN_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin";
const GOPATH: &str = "/Users/henry/source/quorum-rs-toolchain/gopath";
const GOCACHE: &str = "/Users/henry/source/quorum-rs-toolchain/gocache";

pub fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = std::env::temp_dir().join(format!("clique-go-oracle-{}", std::process::id()));
        let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
        let st = Command::new("go")
            .args(["build", "-o"])
            .arg(&out)
            .arg(".")
            .current_dir(&src)
            .env("PATH", path)
            .env("GOPATH", GOPATH)
            .env("GOCACHE", GOCACHE)
            .env("GOFLAGS", "-mod=mod")
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

pub fn oracle(args: &[&str]) -> Vec<u8> {
    let out = Command::new(oracle_bin()).args(args).stdin(Stdio::null()).output().expect("running the oracle");
    assert!(out.status.success(), "oracle {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    out.stdout
}

fn db_clique_entries(db: &MemoryDb) -> BTreeMap<String, String> {
    let mut it = db.new_iterator(b"clique-", &[]);
    let mut out = BTreeMap::new();
    while it.next() {
        out.insert(hex::encode(it.key()), hex::encode(it.value()));
    }
    out
}

/// Replays a Go generated chain: every header's verification error text, author, seal hash and
/// the snapshot JSON after each accepted header must equal Go's, and the `clique-<hash>`
/// database entries the engine wrote must be byte-identical.
fn replay(args: [&str; 6]) -> (usize, usize) {
    let doc: Value = serde_json::from_slice(&oracle(&["gen", args[0], args[1], args[2], args[3], args[4], args[5]])).unwrap();
    let epoch = doc["epoch"].as_u64().unwrap();
    let period = doc["period"].as_u64().unwrap();
    let genesis: Header = quorum_rlp::decode(&hex::decode(doc["genesis"].as_str().unwrap()).unwrap()).unwrap();
    let cfg = CliqueConfig { period, epoch, allowed_future_block_time: 0 };
    let chain = TestChain::new(cfg, genesis);
    let db = Arc::new(MemoryDb::new());
    let engine = Clique::new(&cfg, db.clone());

    let (mut accepted, mut rejected) = (0, 0);
    for (i, step) in doc["steps"].as_array().unwrap().iter().enumerate() {
        let header: Header = quorum_rlp::decode(&hex::decode(step["header"].as_str().unwrap()).unwrap()).unwrap();
        let ctx = format!("args {:?} step {i} (block {})", args, header_number(&header));
        assert_eq!(seal_hash(&header).to_hex(), step["sealhash"].as_str().unwrap().to_lowercase(), "{ctx}: seal hash");
        match engine.author(&header) {
            Ok(a) => {
                assert_eq!(step["autherr"].as_str().unwrap(), "", "{ctx}: author error");
                assert_eq!(a.to_hex(), step["author"].as_str().unwrap().to_lowercase(), "{ctx}: author");
            }
            Err(e) => assert_eq!(e.to_string(), step["autherr"].as_str().unwrap(), "{ctx}: author error"),
        }
        let res = engine.verify_header(&*chain, &header, true);
        let want_err = step["err"].as_str().unwrap();
        match &res {
            Ok(()) => assert_eq!(want_err, "", "{ctx}: Go rejected the header, Rust accepted it"),
            Err(e) => assert_eq!(e.to_string(), want_err, "{ctx}: verification error"),
        }
        if res.is_ok() {
            accepted += 1;
            chain.insert(Arc::new(header.clone()));
            let snap = engine.snapshot(&*chain, header_number(&header), header.hash(), &[]).unwrap();
            assert_eq!(String::from_utf8(snap.to_json()).unwrap(), step["snap"].as_str().unwrap(), "{ctx}: snapshot JSON");
            // and the RPC encoding is the same text
            assert_eq!(serde_json::to_string(&*snap).unwrap(), step["snap"].as_str().unwrap(), "{ctx}: serde snapshot");
        } else {
            rejected += 1;
        }
    }
    // the stored `clique-<hash>` entries
    let want: BTreeMap<String, String> =
        doc["db"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
    assert_eq!(db_clique_entries(&db), want, "args {:?}: stored snapshots differ", args);
    (accepted, rejected)
}

#[test]
fn random_chains_match_go() {
    let mut accepted = 0;
    let mut rejected = 0;
    // seed, signers, accounts, steps, epoch, period
    for args in [
        ["1", "4", "7", "600", "8", "1"],
        ["2", "1", "3", "300", "5", "0"],
        ["3", "3", "5", "500", "0", "2"],
        ["4", "7", "12", "800", "16", "1"],
        ["5", "2", "4", "400", "3", "1"],
        // enough accepted blocks to cross the 1024 checkpoint interval (stored snapshots)
        ["6", "5", "9", "2600", "200", "1"],
    ] {
        let (a, r) = replay(args);
        accepted += a;
        rejected += r;
    }
    eprintln!("go differential: {accepted} accepted headers, {rejected} rejected headers");
    assert!(accepted > 2000 && rejected > 100);
}

/// The same chains through the batch entry point `VerifyHeaders`.
#[test]
fn verify_headers_batch_matches_single() {
    let doc: Value = serde_json::from_slice(&oracle(&["gen", "9", "4", "6", "500", "10", "1"])).unwrap();
    let cfg = CliqueConfig { period: 1, epoch: 10, allowed_future_block_time: 0 };
    let genesis: Header = quorum_rlp::decode(&hex::decode(doc["genesis"].as_str().unwrap()).unwrap()).unwrap();
    // the accepted headers form the Go chain
    let accepted: Vec<Arc<Header>> = doc["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["err"].as_str().unwrap().is_empty())
        .map(|s| Arc::new(quorum_rlp::decode::<Header>(&hex::decode(s["header"].as_str().unwrap()).unwrap()).unwrap()))
        .collect();
    let chain = TestChain::new(cfg, genesis);
    let engine = Clique::new(&cfg, Arc::new(MemoryDb::new()));
    // in 7 uneven batches
    let mut at: usize = 0;
    for len in [1usize, 63, 2, 100, 50, 150, usize::MAX] {
        let end = accepted.len().min(at.saturating_add(len));
        if at == end {
            break;
        }
        chain.insert_chain(&engine, &accepted[at..end]).unwrap_or_else(|(k, e)| panic!("batch at {at}: header {k}: {e}"));
        at = end;
    }
    assert_eq!(at, accepted.len());
    let head = chain.current_header();
    let want = doc["steps"].as_array().unwrap().iter().rev().find(|s| !s["snap"].as_str().unwrap().is_empty()).unwrap()["snap"]
        .as_str()
        .unwrap()
        .to_string();
    let snap = engine.snapshot(&*chain, header_number(&head), head.hash(), &[]).unwrap();
    assert_eq!(String::from_utf8(snap.to_json()).unwrap(), want);
    let _ = Hash::ZERO;
}
