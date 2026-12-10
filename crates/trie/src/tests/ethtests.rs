//! ethereum/tests `TrieTests` fixtures (copied to `tests/data/TrieTests`, see `SOURCE.txt`).
//!
//! Semantics follow the Go runner of the ethereum tests: a key or value starting with `0x` is hex
//! decoded, any other string is taken as its bytes, a `null` value deletes the key.
use serde_json::Value;

use super::gorand::Rand;
use super::*;
use crate::secure_trie::SecureTrie;
use crate::trie::Trie;
use quorum_common::Hash;

const TRIETEST: &str = include_str!("../../tests/data/TrieTests/trietest.json");
const TRIETEST_SECURE: &str = include_str!("../../tests/data/TrieTests/trietest_secureTrie.json");
const ANYORDER: &str = include_str!("../../tests/data/TrieTests/trieanyorder.json");
const ANYORDER_SECURE: &str = include_str!("../../tests/data/TrieTests/trieanyorder_secureTrie.json");
const HEX_SECURE: &str = include_str!("../../tests/data/TrieTests/hex_encoded_securetrie_test.json");

fn dec(s: &str) -> Vec<u8> {
    match s.strip_prefix("0x") {
        Some(h) => hex::decode(h).unwrap(),
        None => s.as_bytes().to_vec(),
    }
}

fn val(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(dec(s)),
        other => panic!("unexpected value {other}"),
    }
}

/// Pairs of an `in` field, which is a list of `[k, v]` pairs or an object.
fn pairs(input: &Value) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    match input {
        Value::Array(a) => a.iter().map(|p| (dec(p[0].as_str().unwrap()), val(&p[1]))).collect(),
        Value::Object(o) => o.iter().map(|(k, v)| (dec(k), val(v))).collect(),
        other => panic!("unexpected input {other}"),
    }
}

fn root_of(p: &Value) -> Hash {
    hash_hex(p["root"].as_str().unwrap())
}

enum Kind {
    Plain,
    Secure,
}

fn run(pairs: &[(Vec<u8>, Option<Vec<u8>>)], kind: &Kind) -> (Hash, Hash) {
    // Returns (root after hashing, root after commit + reload).
    let db = mem_db();
    match kind {
        Kind::Plain => {
            let mut t = Trie::new(Hash::ZERO, db.clone()).unwrap();
            for (k, v) in pairs {
                match v {
                    Some(v) => t.update(k, v),
                    None => t.delete_key(k),
                }
            }
            let h = t.hash();
            let c = t.commit(None);
            assert_eq!(h, c);
            let mut t2 = Trie::new(c, db).unwrap();
            // all the final values must be readable from the reloaded trie
            let mut expect: std::collections::HashMap<&[u8], Option<&Vec<u8>>> = Default::default();
            for (k, v) in pairs {
                expect.insert(k, v.as_ref());
            }
            for (k, v) in expect {
                let got = t2.get(k);
                match v {
                    Some(v) if !v.is_empty() => assert_eq!(got.as_ref(), Some(v)),
                    _ => assert!(got.is_none()),
                }
            }
            (h, t2.hash())
        }
        Kind::Secure => {
            let mut t = SecureTrie::new(Hash::ZERO, db.clone()).unwrap();
            for (k, v) in pairs {
                match v {
                    Some(v) => t.update(k, v),
                    None => t.delete(k),
                }
            }
            let h = t.hash();
            let c = t.commit(None);
            assert_eq!(h, c);
            let t2 = SecureTrie::new(c, db).unwrap();
            let mut t2 = t2;
            (h, t2.hash())
        }
    }
}

fn run_sequential(json: &str, kind: Kind) -> usize {
    let tests: Value = serde_json::from_str(json).unwrap();
    let mut n = 0;
    for (name, t) in tests.as_object().unwrap() {
        let p = pairs(&t["in"]);
        let (h, h2) = run(&p, &kind);
        assert_eq!(h, root_of(t), "{name}: root mismatch");
        assert_eq!(h2, h, "{name}: reloaded root mismatch");
        n += 1;
    }
    n
}

fn run_any_order(json: &str, kind: Kind, secure_hex: bool) -> usize {
    let tests: Value = serde_json::from_str(json).unwrap();
    let mut rng = Rand::new(99);
    let mut n = 0;
    for (name, t) in tests.as_object().unwrap() {
        let _ = secure_hex;
        let base = pairs(&t["in"]);
        let want = root_of(t);
        let mut orders: Vec<Vec<usize>> = vec![(0..base.len()).collect(), (0..base.len()).rev().collect()];
        for _ in 0..20 {
            orders.push(rng.perm(base.len()));
        }
        for order in orders {
            let p: Vec<_> = order.iter().map(|i| base[*i].clone()).collect();
            let (h, _) = run(&p, &kind);
            assert_eq!(h, want, "{name}: root mismatch for order {order:?}");
        }
        n += 1;
    }
    n
}

#[test]
fn eth_trietest() {
    assert_eq!(run_sequential(TRIETEST, Kind::Plain), 5, "number of fixtures in trietest.json");
}

#[test]
fn eth_trietest_secure() {
    run_sequential(TRIETEST_SECURE, Kind::Secure);
}

#[test]
fn eth_trieanyorder() {
    run_any_order(ANYORDER, Kind::Plain, false);
}

#[test]
fn eth_trieanyorder_secure() {
    run_any_order(ANYORDER_SECURE, Kind::Secure, false);
}

#[test]
fn eth_hex_encoded_securetrie() {
    let n = run_any_order(HEX_SECURE, Kind::Secure, true);
    assert!(n >= 1);
}
