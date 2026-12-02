//! Port of `core/blocks.go`.

use quorum_common::Hash;
use std::collections::HashSet;
use std::sync::{OnceLock, RwLock};

fn set() -> &'static RwLock<HashSet<Hash>> {
    static S: OnceLock<RwLock<HashSet<Hash>>> = OnceLock::new();
    S.get_or_init(|| {
        RwLock::new(
            ["05bef30ef572270f654746da22639a7a0c97dd97a7050b9e252391996aaeb689", "7d05d08cbc596a2e5e4f13b80a743e53e09221b5323c3a61946b20873e58583f"]
                .iter()
                .map(|h| Hash::from_slice(&hex::decode(h).unwrap()))
                .collect(),
        )
    })
}

/// BadHashes represent a set of manually tracked bad hashes (usually hard forks). A snapshot
/// of the set (Go: the `BadHashes` map, which tests modify, see [`set_bad_hash`]).
pub fn bad_hashes() -> HashSet<Hash> {
    set().read().unwrap().clone()
}

/// `BadHashes[h]`
pub fn is_bad_hash(h: &Hash) -> bool {
    set().read().unwrap().contains(h)
}

/// `BadHashes[h] = true` / `delete(BadHashes, h)`, used by the tests.
pub fn set_bad_hash(h: Hash, bad: bool) {
    let mut s = set().write().unwrap();
    if bad {
        s.insert(h);
    } else {
        s.remove(&h);
    }
}
