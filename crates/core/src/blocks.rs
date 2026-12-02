//! Port of `core/blocks.go`.

use quorum_common::Hash;
use std::collections::HashSet;
use std::sync::OnceLock;

/// BadHashes represent a set of manually tracked bad hashes (usually hard forks)
pub fn bad_hashes() -> &'static HashSet<Hash> {
    static S: OnceLock<HashSet<Hash>> = OnceLock::new();
    S.get_or_init(|| {
        ["05bef30ef572270f654746da22639a7a0c97dd97a7050b9e252391996aaeb689", "7d05d08cbc596a2e5e4f13b80a743e53e09221b5323c3a61946b20873e58583f"]
            .iter()
            .map(|h| Hash::from_slice(&hex::decode(h).unwrap()))
            .collect()
    })
}

/// `BadHashes[h]`
pub fn is_bad_hash(h: &Hash) -> bool {
    bad_hashes().contains(h)
}
