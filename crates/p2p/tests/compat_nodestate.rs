//! PORTING.md rule 10/11: the `nodestate` LevelDB records written by Go's `NodeStateMachine`
//! (`oracle/nsgo`) are read by the Rust port, and records written by Rust are read by Go.

mod common;

use quorum_common::duration::Duration as QDuration;
use quorum_common::mclock::System;
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::{Closer, KeyValueStore};
use quorum_p2p::enode::{sign_null, Node, ID};
use quorum_p2p::enr::Record;
use quorum_p2p::nodestate::{Field, FieldDecode, FieldEncode, FieldValue, Flags, NodeStateMachine, Setup};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const NSGO: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/nsgo";

fn nsgo() -> String {
    std::env::var("QUORUM_NSGO").unwrap_or_else(|_| NSGO.to_string())
}

fn go(args: &[&str]) -> String {
    let out = std::process::Command::new(nsgo()).args(args).output().unwrap_or_else(|e| panic!("cannot run the Go oracle {}: {e}", nsgo()));
    assert!(out.status.success(), "nsgo {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn tmpdir(name: &str) -> PathBuf {
    let d = common::short_dir(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Fields {
    pa: Flags,
    pb: Flags,
    vol: Flags,
    num: Field,
    name: Field,
    mem: Field,
}

fn setup(version: u64) -> (Setup, Fields) {
    let mut s = Setup::new(version);
    let pa = s.new_persistent_flag("persist-a");
    let pb = s.new_persistent_flag("persist-b");
    let vol = s.new_flag("volatile");
    let u64_enc: FieldEncode = Arc::new(|f: &FieldValue| Ok(quorum_rlp::encode(f.downcast_ref::<u64>().ok_or("invalid field type")?)));
    let u64_dec: FieldDecode = Arc::new(|b: &[u8]| quorum_rlp::decode::<u64>(b).map(FieldValue::new).map_err(|e| e.to_string()));
    let str_enc: FieldEncode = Arc::new(|f: &FieldValue| Ok(f.downcast_ref::<String>().ok_or("invalid field type")?.as_bytes().to_vec()));
    let str_dec: FieldDecode = Arc::new(|b: &[u8]| Ok(FieldValue::new(String::from_utf8_lossy(b).into_owned())));
    let num = s.new_persistent_field::<u64>("num", u64_enc, u64_dec);
    let name = s.new_persistent_field::<String>("name", str_enc, str_dec);
    let mem = s.new_field::<String>("mem");
    (s, Fields { pa, pb, vol, num, name, mem })
}

fn node(b: u8) -> Node {
    let mut id = ID::default();
    id.0[0] = b;
    sign_null(&mut Record::new(), id)
}

fn open(dir: &Path) -> Arc<dyn KeyValueStore> {
    Arc::new(LevelDb::new(dir.join("ns"), 16, 16, "", false).unwrap())
}

fn machine(db: &Arc<dyn KeyValueStore>, s: &Setup) -> Arc<NodeStateMachine> {
    NodeStateMachine::new(Some(db.clone()), b"-ns", Arc::new(System), s)
}

/// The Go `nsgo write` scenario.
fn rust_write(dir: &Path) {
    let (s, f) = setup(3);
    let db = open(dir);
    let ns = machine(&db, &s);
    ns.start();
    let none = Flags::default();
    let z = QDuration(0);
    let (n1, n2, n3, n4) = (node(1), node(2), node(3), node(4));
    ns.set_state(&n1, &f.pa.or(&f.vol), &none, z).unwrap();
    ns.set_field(&n1, &f.num, Some(FieldValue::new(100u64))).unwrap();
    ns.set_field(&n1, &f.name, Some(FieldValue::new("alpha".to_string()))).unwrap();
    ns.set_state(&n2, &f.pb, &none, QDuration::MINUTE * 5).unwrap(); // timeout: flag not persisted
    ns.set_field(&n2, &f.name, Some(FieldValue::new("bravo".to_string()))).unwrap();
    ns.set_state(&n3, &f.pa.or(&f.pb), &none, z).unwrap();
    ns.set_field(&n3, &f.num, Some(FieldValue::new(7u64))).unwrap();
    ns.set_field(&n3, &f.mem, Some(FieldValue::new("not persisted".to_string()))).unwrap();
    ns.set_state(&n4, &f.vol, &none, z).unwrap();
    ns.stop();
    db.close().unwrap();
}

/// The Go `nsgo dump` output for the machine over the database in `dir`.
fn rust_dump(dir: &Path, version: u64) -> Value {
    let (s, f) = setup(version);
    let db = open(dir);
    let ns = machine(&db, &s);
    ns.start();
    let mut nodes = Vec::new();
    ns.for_each(&Flags::default(), &Flags::default(), |n, _| nodes.push(n.clone()));
    let mut rows: Vec<Value> = nodes
        .iter()
        .map(|n| {
            let mut r = json!({"id": n.id().to_string(), "state": ns.get_state(n).to_string()});
            if let Some(v) = ns.get_field(n, &f.num) {
                r["num"] = json!(*v.downcast_ref::<u64>().unwrap());
            }
            if let Some(v) = ns.get_field(n, &f.name) {
                r["name"] = json!(v.downcast_ref::<String>().unwrap());
            }
            if let Some(v) = ns.get_field(n, &f.mem) {
                r["mem"] = json!(v.downcast_ref::<String>().unwrap());
            }
            r
        })
        .collect();
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    ns.stop();
    db.close().unwrap();
    Value::Array(rows)
}

fn go_dump(dir: &Path, version: u64) -> Value {
    match serde_json::from_str::<Value>(go(&["dump", dir.to_str().unwrap(), &version.to_string()]).trim()).unwrap() {
        Value::Null => json!([]), // Go marshals a nil slice as null
        v => v,
    }
}

fn expected() -> Value {
    let id = |b: u8| format!("{b:02x}{}", "00".repeat(31));
    json!([
        {"id": id(1), "state": "[persist-a]", "num": 100, "name": "alpha"},
        {"id": id(2), "state": "[]", "name": "bravo"},
        {"id": id(3), "state": "[persist-a, persist-b]", "num": 7},
    ])
}

#[test]
fn go_written_database_is_read_by_rust() {
    if common::skip_without_go_oracle("go_written_database_is_read_by_rust") {
        return;
    }
    let d = tmpdir("nsgo_w");
    go(&["write", d.to_str().unwrap()]);
    assert_eq!(go_dump(&d, 3), expected(), "Go does not read back its own database");
    assert_eq!(rust_dump(&d, 3), expected());
}

#[test]
fn rust_written_database_is_read_by_go() {
    if common::skip_without_go_oracle("rust_written_database_is_read_by_go") {
        return;
    }
    let d = tmpdir("nsrs_w");
    rust_write(&d);
    assert_eq!(go_dump(&d, 3), expected());
    // and Rust still reads it back itself
    assert_eq!(rust_dump(&d, 3), expected());
}

#[test]
fn rust_and_go_records_are_byte_identical() {
    if common::skip_without_go_oracle("rust_and_go_records_are_byte_identical") {
        return;
    }
    let (dg, dr) = (tmpdir("nsgo_b"), tmpdir("nsrs_b"));
    go(&["write", dg.to_str().unwrap()]);
    rust_write(&dr);
    let read_all = |d: &Path| {
        let db = open(d);
        let mut it = db.new_iterator(b"-ns", &[]);
        let mut v = Vec::new();
        while it.next() {
            v.push((it.key().to_vec(), it.value().to_vec()));
        }
        it.release();
        db.close().unwrap();
        v
    };
    let (g, r) = (read_all(&dg), read_all(&dr));
    assert_eq!(g.len(), 3);
    assert_eq!(g, r, "stored nodestate records differ between Go and Rust");
}

#[test]
fn version_mismatch_discards_stored_nodes_like_go() {
    if common::skip_without_go_oracle("version_mismatch_discards_stored_nodes_like_go") {
        return;
    }
    let d = tmpdir("nsgo_v");
    go(&["write", d.to_str().unwrap()]);
    // Rust with another setup version drops every stored node and deletes it from the database
    assert_eq!(rust_dump(&d, 4), json!([]));
    assert_eq!(go_dump(&d, 3), json!([]), "Rust did not delete the stale records");
}
