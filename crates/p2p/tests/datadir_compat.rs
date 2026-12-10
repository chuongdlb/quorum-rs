//! Rule 10: data directory files shared with Go nodes. Differential tests against the Go
//! oracles (`permcheck` over `permission/core`; `bootnode` for `nodekey`) plus reading/writing
//! the node list files in the layout a Go node uses.

mod common;

use quorum_crypto::{load_ecdsa, save_ecdsa};
use quorum_p2p::datadir::DataDir;
use quorum_p2p::permission;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Deserialize)]
struct Case {
    name: String,
    permissioned: Option<String>,
    disallowed: Option<String>,
    perm_is_dir: bool,
    dis_is_dir: bool,
    node: String,
    expect: String,
}

#[derive(Deserialize)]
struct Fixture {
    ids: HashMap<String, String>,
    cases: Vec<Case>,
}

#[test]
fn permission_files_agree_with_go_core_is_node_permissioned() {
    let fx: Fixture = serde_json::from_str(include_str!("data/permission_go.json")).unwrap();
    assert!(fx.cases.len() >= 16);
    let mut n_panic = 0;
    for c in &fx.cases {
        let dir = common::short_dir("perm");
        if let Some(p) = &c.permissioned {
            std::fs::write(dir.join(permission::PERMISSIONED_CONFIG), p).unwrap();
        }
        if c.perm_is_dir {
            std::fs::create_dir(dir.join(permission::PERMISSIONED_CONFIG)).unwrap();
        }
        if let Some(d) = &c.disallowed {
            std::fs::write(dir.join(permission::DISALLOWED_CONFIG), d).unwrap();
        }
        if c.dis_is_dir {
            std::fs::create_dir(dir.join(permission::DISALLOWED_CONFIG)).unwrap();
        }
        let got = permission::is_node_permissioned(&fx.ids[&c.node], &fx.ids["node2"], dir.to_str().unwrap(), "INCOMING");
        match c.expect.as_str() {
            "true" => assert!(got, "{}: Go allows", c.name),
            "false" => assert!(!got, "{}: Go denies", c.name),
            "panic" => {
                // Go dereferences a nil node and panics; the port fails closed.
                n_panic += 1;
                assert!(!got, "{}: Go panics, the port denies", c.name);
            }
            other => panic!("{other}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert_eq!(n_panic, 1);
}

#[test]
fn permissioned_prefix_file_names() {
    let f = permission::FileBasedPermissioning::with_prefix("abc");
    assert_eq!(f.permission_file, "abc-permissioned-nodes.json");
    assert_eq!(f.disallowed_file, "abc-disallowed-nodes.json");
}

const N1: &str = "enode://ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef@127.0.0.1:21000?discport=0&raftport=50401";
const N2: &str = "enode://0ba6b9f606a43a95edc6247cdb1c1e105145817be7bcafd6b2c0ba15d58145f0dc1a194f70ba73cd6f4cdd6864edc7687f311254c7555cc32e4d45aeb1b80416@127.0.0.1:21001?discport=0&raftport=50402";

#[test]
fn static_and_trusted_nodes_files() {
    let dir = common::short_dir("nodes");
    let dd = DataDir::new(dir.to_str().unwrap(), "geth");
    // No files: nothing.
    assert!(dd.static_nodes().is_empty());
    std::fs::create_dir_all(dir.join("geth")).unwrap();
    // The Go layout: <datadir>/geth/static-nodes.json, a JSON array; blank and invalid entries
    // are skipped.
    std::fs::write(dir.join("geth/static-nodes.json"), format!("[\n  \"{N1}\",\n  \"\",\n  \"enode://bogus\",\n  \"{N2}\"\n]\n")).unwrap();
    std::fs::write(dir.join("geth/trusted-nodes.json"), format!("[\"{N2}\"]")).unwrap();
    let s = dd.static_nodes();
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].tcp(), 21000);
    assert_eq!(s[1].tcp(), 21001);
    let t = dd.trusted_nodes();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].id(), s[1].id());
    // Invalid JSON: Go logs the error and returns nil.
    std::fs::write(dir.join("geth/static-nodes.json"), "not json").unwrap();
    assert!(dd.static_nodes().is_empty());
    // Ephemeral configuration (no datadir) never reads anything.
    let eph = DataDir::new("", "geth");
    assert!(eph.static_nodes().is_empty());
    assert_eq!(eph.node_db(), "");
    // Geth 1.4 layout: a file directly in the datadir wins when the instance is named geth.
    std::fs::write(dir.join("static-nodes.json"), format!("[\"{N1}\"]")).unwrap();
    assert_eq!(dd.static_nodes().len(), 1);
    assert_eq!(dd.resolve_path("static-nodes.json"), dir.join("static-nodes.json"));
    // ... but not for other instance names.
    let other = DataDir::new(dir.to_str().unwrap(), "other");
    assert_eq!(other.resolve_path("static-nodes.json"), dir.join("other/static-nodes.json"));
    assert_eq!(dd.resolve_path("/abs/path"), Path::new("/abs/path"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn node_key_is_created_in_go_layout_and_go_loads_it() {
    if common::skip_without_go_oracle("node_key_is_created_in_go_layout_and_go_loads_it") {
        return;
    }
    let dir = common::short_dir("nodekey");
    let dd = DataDir::new(dir.to_str().unwrap(), "geth");
    let key = dd.node_key();
    let file = dir.join("geth/nodekey");
    assert!(file.exists(), "Go reads <datadir>/geth/nodekey");
    // Persisted: the same key is returned the next time.
    assert_eq!(dd.node_key().public_key(), key.public_key());
    assert_eq!(load_ecdsa(&file).unwrap().public_key(), key.public_key());
    // The Go oracle loads the file written by Rust and derives the same public key.
    let out = std::process::Command::new(common::bootnode_path()).args(["-nodekey", file.to_str().unwrap(), "-writeaddress"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let go_pub = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert_eq!(go_pub, hex::encode(&key.public_key().to_uncompressed()[1..]));
    // And the reverse: a key file written by the Go bootnode is read back by Rust.
    let gofile = dir.join("gokey");
    let o = std::process::Command::new(common::bootnode_path()).args(["-genkey", gofile.to_str().unwrap()]).output().unwrap();
    assert!(o.status.success());
    let gopub = std::process::Command::new(common::bootnode_path()).args(["-nodekey", gofile.to_str().unwrap(), "-writeaddress"]).output().unwrap();
    let rkey = load_ecdsa(&gofile).unwrap();
    assert_eq!(String::from_utf8(gopub.stdout).unwrap().trim(), hex::encode(&rkey.public_key().to_uncompressed()[1..]));
    // A key saved by Rust loads again (round trip through the Go file format).
    let again = dir.join("again");
    save_ecdsa(&again, &rkey).unwrap();
    assert_eq!(std::fs::read(&again).unwrap(), std::fs::read(&gofile).unwrap(), "same bytes as the Go file");
    let _ = std::fs::remove_dir_all(&dir);
}
