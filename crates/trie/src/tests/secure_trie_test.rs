//! Port of `trie/secure_trie_test.go`.
use std::collections::HashMap;
use std::sync::Arc;

use quorum_common::Hash;

use super::*;
use crate::database::Database;
use crate::secure_trie::SecureTrie;

fn new_empty_secure() -> SecureTrie {
    SecureTrie::new(Hash::ZERO, mem_db()).unwrap()
}

fn left_pad(b: &[u8], n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n.saturating_sub(b.len())];
    out.extend_from_slice(b);
    out
}

/// Go `makeTestSecureTrie`: creates a large enough secure trie for testing.
fn make_test_secure_trie() -> (Arc<Database>, SecureTrie, HashMap<Vec<u8>, Vec<u8>>) {
    // Create an empty trie
    let triedb = mem_db();
    let mut trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();

    // Fill it with some arbitrary data
    let mut content = HashMap::new();
    for i in 0u8..255 {
        // Map the same data under multiple keys
        let (key, val) = (left_pad(&[1, i], 32), vec![i]);
        content.insert(key.clone(), val.clone());
        trie.update(&key, &val);

        let (key, val) = (left_pad(&[2, i], 32), vec![i]);
        content.insert(key.clone(), val.clone());
        trie.update(&key, &val);

        // Add some other data to inflate the trie
        for j in 3u8..13 {
            let (key, val) = (left_pad(&[j, i], 32), vec![j, i]);
            content.insert(key.clone(), val.clone());
            trie.update(&key, &val);
        }
    }
    trie.commit(None);

    // Return the generated trie
    (triedb, trie, content)
}

#[test]
fn test_secure_delete() {
    let mut trie = new_empty_secure();
    let vals = [
        ("do", "verb"),
        ("ether", "wookiedoo"),
        ("horse", "stallion"),
        ("shaman", "horse"),
        ("doge", "coin"),
        ("ether", ""),
        ("dog", "puppy"),
        ("shaman", ""),
    ];
    for (k, v) in vals {
        if !v.is_empty() {
            trie.update(k.as_bytes(), v.as_bytes());
        } else {
            trie.delete(k.as_bytes());
        }
    }
    let hash = trie.hash();
    let exp = hash_hex("29b235a58c3c25ab83010c327d5932bcf05324b7d6b1185e650798034783ca9d");
    assert_eq!(hash, exp);
}

#[test]
fn test_secure_get_key() {
    let mut trie = new_empty_secure();
    trie.update(b"foo", b"bar");

    let key = b"foo";
    let value = b"bar";
    let seckey = keccak(key);

    assert_eq!(trie.get(key).as_deref(), Some(&value[..]), "Get did not return bar");
    assert_eq!(trie.get_key(&seckey).as_deref(), Some(&key[..]), "GetKey returned wrong key");
}

#[test]
fn test_secure_trie_concurrency() {
    // Create an initial trie and copy if for concurrent access
    let (_, trie, _) = make_test_secure_trie();

    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut tries: Vec<SecureTrie> = (0..threads).map(|_| trie.clone()).collect();
    // Start a batch of threads interacting with the trie
    std::thread::scope(|s| {
        for (index, tr) in tries.iter_mut().enumerate() {
            s.spawn(move || {
                let index = index as u8;
                for j in 0u8..255 {
                    // Map the same data under multiple keys
                    let (key, val) = (left_pad(&[index, 1, j], 32), vec![j]);
                    tr.update(&key, &val);

                    let (key, val) = (left_pad(&[index, 2, j], 32), vec![j]);
                    tr.update(&key, &val);

                    // Add some other data to inflate the trie
                    for k in 3u8..13 {
                        let (key, val) = (left_pad(&[index, k, j], 32), vec![k, j]);
                        tr.update(&key, &val);
                    }
                }
                tr.commit(None);
            });
        }
    });
}
