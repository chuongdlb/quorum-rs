//! Port of `core/rawdb/accessors_state.go`.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use quorum_common::Hash;

use super::schema::{code_key, preimage_key, PREIMAGE_COUNTER, PREIMAGE_HIT_COUNTER};
use super::crit;
use crate::{KeyValueReader, KeyValueWriter};

/// Go `ReadPreimage`: retrieves a single preimage of the provided hash (empty if absent).
pub fn read_preimage(db: &dyn KeyValueReader, hash: &Hash) -> Vec<u8> {
    db.get(&preimage_key(hash)).unwrap_or_default()
}

/// Go `WritePreimages`: writes the provided set of preimages to the database.
pub fn write_preimages(db: &dyn KeyValueWriter, preimages: &HashMap<Hash, Vec<u8>>) {
    for (hash, preimage) in preimages {
        if let Err(e) = db.put(&preimage_key(hash), preimage) {
            crit("Failed to store trie preimage", &e);
        }
    }
    PREIMAGE_COUNTER.fetch_add(preimages.len() as i64, Ordering::Relaxed);
    PREIMAGE_HIT_COUNTER.fetch_add(preimages.len() as i64, Ordering::Relaxed);
}

/// Go `ReadCode`: retrieves the contract code of the provided code hash, trying the
/// legacy (unprefixed) scheme first.
pub fn read_code(db: &dyn KeyValueReader, hash: &Hash) -> Vec<u8> {
    match db.get(hash.as_bytes()) {
        Ok(data) if !data.is_empty() => data,
        _ => read_code_with_prefix(db, hash),
    }
}

/// Go `ReadCodeWithPrefix`: only checks the latest (prefixed) scheme.
pub fn read_code_with_prefix(db: &dyn KeyValueReader, hash: &Hash) -> Vec<u8> {
    db.get(&code_key(hash)).unwrap_or_default()
}

/// Go `WriteCode`.
pub fn write_code(db: &dyn KeyValueWriter, hash: &Hash, code: &[u8]) {
    if let Err(e) = db.put(&code_key(hash), code) {
        crit("Failed to store contract code", &e);
    }
}

/// Go `DeleteCode`.
pub fn delete_code(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.delete(&code_key(hash)) {
        crit("Failed to delete contract code", &e);
    }
}

/// Go `ReadTrieNode`: retrieves the trie node of the provided hash (empty if absent).
pub fn read_trie_node(db: &dyn KeyValueReader, hash: &Hash) -> Vec<u8> {
    db.get(hash.as_bytes()).unwrap_or_default()
}

/// Go `WriteTrieNode`.
pub fn write_trie_node(db: &dyn KeyValueWriter, hash: &Hash, node: &[u8]) {
    if let Err(e) = db.put(hash.as_bytes(), node) {
        crit("Failed to store trie node", &e);
    }
}

/// Go `DeleteTrieNode`.
pub fn delete_trie_node(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.delete(hash.as_bytes()) {
        crit("Failed to delete trie node", &e);
    }
}
