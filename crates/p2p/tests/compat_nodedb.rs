//! Backward compatibility with data written by the Go node (PORTING.md rule 10): the p2p node
//! database (`geth/nodes`, LevelDB), `geth/nodekey` and the persisted `LocalNode` ENR sequence.
//!
//! * `reads_go_written_fixture` opens a checked-in directory written by GoQuorum's own
//!   `enode.OpenDB`/`crypto.SaveECDSA`/`LocalNode` code (oracle `nodedbgo write`).
//! * `go_rust_go_roundtrip` runs the Go oracle live: Go writes, Rust reads and modifies, Go
//!   reads Rust's changes and writes on top, Rust reads again.

mod common;

use quorum_crypto as crypto;
use quorum_p2p::enode::*;
use quorum_p2p::enr;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const ORACLE: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/nodedbgo";
const PKS: [&str; 4] = [
    "1dd9d65c4552b5eb43d5ad55a2ee3f56c6cbc1c64a5c8d659f51fcd51bace24351232b8d7821617d2b29b54b81cdefb9b3e9c37d7fd5f63270bcc9e1a6f6a439",
    "ff93ff820abacd4351b0f14e47b324bc82ff014c226f3f66a53535734a3c150e7e38ca03ef0964ba55acddc768f5e99cd59dea95ddd4defbab1339c92fa319b2",
    "c2b5eb3f5dde05f815b63777809ee3e7e0cbb20035a6b00ce327191e6eaa8f26a8d461c9112b7ab94698e7361fa19fd647e603e73239002946d76085b6f928d6",
    "c013a50b4d1ebce5c377d8af8cb7114fd933ffc9627f96ad56d90fef5b7253ec736fd07ef9a81dc2955a997e54b7bf50afd0aa9f110595e2bec5bb7ce1657004",
];

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("qrs-p2p-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn node_for(i: usize) -> Node {
    let k = hex_pubkey(PKS[i]).unwrap();
    new_v4(&k, Some(format!("10.0.0.{}", i + 1).parse().unwrap()), 30303 + i as u16, 30303 + i as u16)
}

fn go(args: &[&str]) -> String {
    let out = std::process::Command::new(ORACLE).args(args).output().unwrap_or_else(|e| panic!("cannot run the Go oracle {ORACLE}: {e}"));
    assert!(out.status.success(), "go oracle {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// Checks the first three nodes (written by `nodedbgo write`) against the Go expectation.
fn check_first_three(db: &DB, want: &Value) {
    for (i, w) in want["nodes"].as_array().unwrap().iter().take(3).enumerate() {
        let n = node_for(i);
        assert_eq!(n.id().to_string(), w["id"].as_str().unwrap());
        let stored = db.node(&n.id()).unwrap_or_else(|| panic!("node {i} missing"));
        assert_eq!(stored.to_string(), w["node"].as_str().unwrap());
        assert_eq!(stored, n);
        assert_eq!(db.node_seq(&n.id()), w["seq"].as_u64().unwrap());
        assert_eq!(unix_secs(db.last_pong_received(&n.id(), n.ip())), w["pong"].as_i64().unwrap());
        assert_eq!(unix_secs(db.last_ping_received(&n.id(), n.ip())), w["ping"].as_i64().unwrap());
        assert_eq!(db.find_fails(&n.id(), n.ip()) as i64, w["fails"].as_i64().unwrap());
        assert_eq!(db.find_fails_v5(&n.id(), n.ip()) as i64, w["fails5"].as_i64().unwrap());
    }
}

#[test]
fn reads_go_written_fixture() {
    if common::skip_without_go_oracle("reads_go_written_fixture") {
        return;
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/go_datadir");
    let want: Value = serde_json::from_str(include_str!("data/go_datadir_expected.json")).unwrap();
    let dir = tmpdir("fixture");
    copy_dir(&src, &dir);

    // nodekey: hex file written by Go's SaveECDSA
    let key = crypto::load_ecdsa(dir.join("nodekey")).unwrap();
    let pubhex = hex::encode(&key.public_key().to_uncompressed()[1..]);
    assert_eq!(pubhex, want["pubkey"].as_str().unwrap());
    assert_eq!(pubkey_to_id_v4(&key.public_key()).to_string(), want["id"].as_str().unwrap());

    let db = Arc::new(DB::open(dir.join("nodes").to_str().unwrap()).unwrap());
    check_first_three(&db, &want);
    assert!(db.node(&node_for(3).id()).is_none());

    // The persisted local ENR sequence: Go stored 2, a new LocalNode bumps to 3. Go's own
    // reopened record (signature included) must be reproduced bit for bit.
    let ln = LocalNode::new(db.clone(), key);
    assert_eq!(ln.node().seq(), want["seq_after_open"].as_u64().unwrap());
    assert_eq!(ln.node().to_string(), want["local_record"].as_str().unwrap());

    // Seeds. Go's QuerySeeds skips nodes whose last pong is older than max_age relative to the
    // wall clock, so the window is derived from the pong time recorded in the fixture instead
    // of assuming the fixture is fresh: a window that covers the recorded pong time returns all
    // three nodes, one that is shorter than the fixture's age returns none. Go's own QuerySeeds
    // (live oracle, on a copy of the same files) must agree on both.
    let pong = want["nodes"][0]["pong"].as_i64().unwrap();
    assert!(want["nodes"].as_array().unwrap().iter().take(3).all(|n| n["pong"].as_i64().unwrap() == pong));
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
    let age = now - pong;
    assert!(age >= 2, "fixture pong time {pong} is not in the past (now {now})");
    let wide = Duration::from_secs(age as u64 + 3600);
    let narrow = Duration::from_secs(age as u64 - 1);
    assert_eq!(db.query_seeds(10, wide).len() as u64, want["seeds"].as_u64().unwrap());
    assert_eq!(db.query_seeds(10, narrow).len(), 0, "pong is older than max_age: no seeds");
    db.close();
    drop(db);
    let gocopy = tmpdir("fixture-go-seeds");
    copy_dir(&src, &gocopy);
    let go_seeds = |d: &Path, max_age: Duration| -> usize { go(&["seeds", d.to_str().unwrap(), &max_age.as_secs().to_string()]).trim().parse().unwrap() };
    assert_eq!(go_seeds(&gocopy, wide), 3, "Go QuerySeeds, wide window");
    assert_eq!(go_seeds(&gocopy, narrow), 0, "Go QuerySeeds, narrow window");
    let _ = std::fs::remove_dir_all(&gocopy);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_rust_go_roundtrip() {
    if common::skip_without_go_oracle("go_rust_go_roundtrip") {
        return;
    }
    let dir = tmpdir("roundtrip");
    let d = dir.to_str().unwrap();
    go(&["write", d]);

    // Rust reads what Go wrote (compare with Go's own reading of a copy).
    let copy = tmpdir("roundtrip-copy");
    copy_dir(&dir, &copy);
    let want: Value = serde_json::from_str(&go(&["read", copy.to_str().unwrap()])).unwrap();
    let key = crypto::load_ecdsa(dir.join("nodekey")).unwrap();
    let db = Arc::new(DB::open(dir.join("nodes").to_str().unwrap()).unwrap());
    check_first_three(&db, &want);
    let ln = LocalNode::new(db.clone(), key.clone());
    assert_eq!(ln.node().seq(), 3);
    assert_eq!(ln.node().to_string(), want["local_record"].as_str().unwrap());

    // Rust modifies the database: new node, ping/pong/fails updates, a new local record.
    ln.set(&enr::WithEntry::new("x", 5u64));
    assert_eq!(ln.node().seq(), 4);
    let n3 = node_for(3);
    let now = SystemTime::now();
    db.update_node(&n3).unwrap();
    db.update_last_pong_received(&n3.id(), n3.ip(), now).unwrap();
    db.update_last_ping_received(&n3.id(), n3.ip(), now - Duration::from_secs(5)).unwrap();
    db.update_find_fails(&n3.id(), n3.ip(), 9).unwrap();
    db.update_find_fails_v5(&n3.id(), n3.ip(), 11).unwrap();
    let n0 = node_for(0);
    db.update_find_fails(&n0.id(), n0.ip(), 42).unwrap();
    db.close();
    drop(db);

    // Go reads Rust's changes. Opening a LocalNode in Go bumps the sequence 4 -> 5.
    let copy2 = tmpdir("roundtrip-copy2");
    copy_dir(&dir, &copy2);
    let got: Value = serde_json::from_str(&go(&["read", copy2.to_str().unwrap()])).unwrap();
    assert_eq!(got["seq_after_open"].as_u64().unwrap(), 5);
    let nodes = got["nodes"].as_array().unwrap();
    assert_eq!(nodes[3]["node"].as_str().unwrap(), n3.to_string());
    assert_eq!(nodes[3]["pong"].as_i64().unwrap(), unix_secs(now));
    assert_eq!(nodes[3]["ping"].as_i64().unwrap(), unix_secs(now) - 5);
    assert_eq!(nodes[3]["fails"].as_i64().unwrap(), 9);
    assert_eq!(nodes[3]["fails5"].as_i64().unwrap(), 11);
    assert_eq!(nodes[0]["fails"].as_i64().unwrap(), 42);

    // Go writes on top of Rust's database (a new local record: seq 4 -> 5; the read above ran on a copy), Rust reads it back.
    go(&["update", d]);
    let db = Arc::new(DB::open(dir.join("nodes").to_str().unwrap()).unwrap());
    assert_eq!(db.local_seq(&pubkey_to_id_v4(&key.public_key())), 5);
    assert_eq!(db.find_fails(&n0.id(), n0.ip()), 42);
    assert_eq!(db.node(&n3.id()).unwrap(), n3);
    db.close();
    drop(db);
    for p in [dir, copy, copy2] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn version_mismatch_wipes_like_go() {
    if common::skip_without_go_oracle("version_mismatch_wipes_like_go") {
        return;
    }
    // Go's newPersistentDB: a different "version" key removes the whole database directory.
    let dir = tmpdir("version");
    let d = dir.to_str().unwrap();
    go(&["write", d]);
    {
        use quorum_ethdb::{Closer, KeyValueWriter};
        let lv = quorum_ethdb::leveldb::LevelDb::new(dir.join("nodes"), 16, 16, "", false).unwrap();
        lv.put(b"version", &put_varint(DB_VERSION - 1)).unwrap();
        lv.close().unwrap();
    }
    let db = DB::open(dir.join("nodes").to_str().unwrap()).unwrap();
    assert!(db.node(&node_for(0).id()).is_none(), "database must have been flushed");
    assert_eq!(db.local_seq(&pubkey_to_id_v4(&crypto::load_ecdsa(dir.join("nodekey")).unwrap().public_key())), 0);
    db.close();
    drop(db);
    // and Go sees the same thing on the Rust-recreated (current version) database
    let got: Value = serde_json::from_str(&go(&["read", d])).unwrap();
    assert!(got["nodes"][0].get("node").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nodekey_is_go_format() {
    // Go crypto.SaveECDSA writes 64 hex chars without newline; Rust must produce the same.
    let dir = tmpdir("nodekey");
    let key = crypto::generate_key();
    let f = dir.join("nodekey");
    crypto::save_ecdsa(&f, &key).unwrap();
    let txt = std::fs::read_to_string(&f).unwrap();
    assert_eq!(txt, hex::encode(key.to_bytes()));
    let go_key = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/go_datadir/nodekey")).unwrap();
    assert_eq!(go_key.len(), 64);
    assert!(crypto::hex_to_ecdsa(&go_key).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn persistent_nodes_files() {
    // static-nodes.json / trusted-nodes.json as read by node.Config.parsePersistentNodes
    let dir = tmpdir("static");
    let f = dir.join("static-nodes.json");
    let url0 = format!("enode://{}@127.0.0.1:30303?discport=0", PKS[0]);
    let raft = format!("enode://{}@localhost:30304?discport=0&raftport=50401", PKS[1]);
    std::fs::write(&f, serde_json::to_string_pretty(&vec![url0.clone(), String::new(), "garbage".to_string(), raft.clone()]).unwrap()).unwrap();
    let nodes = parse_persistent_nodes(&f);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].url_v4(), url0);
    assert_eq!(nodes[1].raft_port(), 50401);
    assert_eq!(parse_persistent_nodes(&dir.join("missing.json")).len(), 0);
    std::fs::write(&f, "not json").unwrap();
    assert_eq!(parse_persistent_nodes(&f).len(), 0);
    std::fs::write(&f, "null").unwrap();
    assert_eq!(parse_persistent_nodes(&f).len(), 0);
    // KNOWN-ISSUES #2: a static peer named by DNS keeps its hostname in the parsed record
    // even when the name does not resolve at start-up (the dial scheduler retries it).
    let dns_url = format!("enode://{}@validator-0.invalid.svc.cluster.local:30303?discport=0", PKS[2]);
    std::fs::write(&f, serde_json::to_string(&vec![dns_url.clone()]).unwrap()).unwrap();
    let nodes = parse_persistent_nodes(&f);
    assert_eq!(nodes.len(), 1, "unresolvable static hostname must not be dropped");
    assert_eq!(nodes[0].host(), "validator-0.invalid.svc.cluster.local");
    assert_eq!(nodes[0].tcp(), 30303);
    let _ = std::fs::remove_dir_all(&dir);
}
