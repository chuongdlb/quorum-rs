//! Audit 1 probe: Rust twin of the committed Go state oracle's `dump` command
//! (`crates/state/tests/testdata/state_oracle_main.go.txt`), usable on any root of a Go
//! chaindata copy (used for the private state roots of D5/D6, which no worker test dumps).
//! Usage: audit-state-dump CHAINDATA ROOT ADDRFILE   (ADDRFILE: lines "x 0x<address>")
use quorum_common::{Address, Hash};
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::{rawdb, Closer};
use quorum_state::{StateDatabase, StateDb};
use std::fmt::Write as _;
use std::sync::Arc;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut b = hex::decode(a[2].trim_start_matches("0x")).unwrap();
    while b.len() < 32 {
        b.insert(0, 0);
    }
    let root = Hash::from_slice(&b[b.len() - 32..]);
    let script = std::fs::read_to_string(&a[3]).unwrap();
    let kv = Arc::new(LevelDb::new(&a[1], 16, 16, "", true).unwrap());
    let db = rawdb::new_database(kv.clone());
    let st = match StateDb::new(root, StateDatabase::new(db)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let mut out = String::from_utf8(st.dump(false, false, false)).unwrap();
    out.push('\n');
    let mut addrs: Vec<String> = script.lines().filter_map(|l| l.split_whitespace().nth(1)).filter(|w| w.len() == 42).map(String::from).collect();
    addrs.sort();
    addrs.dedup();
    for s in addrs {
        let addr = Address::from_slice(&hex::decode(s.trim_start_matches("0x")).unwrap());
        let (pm, err) = match st.get_privacy_metadata(&addr) {
            Ok(Some(pm)) => (format!("{}/{}", hex::encode(pm.creation_tx_hash.as_bytes()), pm.privacy_flag.0), "<nil>".to_string()),
            Ok(None) => ("nil".to_string(), "<nil>".to_string()),
            Err(e) => ("nil".to_string(), e),
        };
        let (mp, err2) = match st.get_managed_parties(&addr) {
            Ok(v) => (v, "<nil>".to_string()),
            Err(e) => (Vec::new(), e),
        };
        writeln!(out, "extra {} pm={pm} err={err} parties=[{}] err2={err2}", hex::encode(addr.as_bytes()), mp.join(" ")).unwrap();
    }
    print!("{out}");
    drop(st);
    let _ = kv.close();
}
