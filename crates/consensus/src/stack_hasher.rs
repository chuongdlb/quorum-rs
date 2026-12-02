//! `types.TrieHasher` over `quorum_trie::StackTrie` (the trie crate does not depend on
//! `quorum-types`, so the adapter lives here).

use quorum_common::Hash;
use quorum_trie::StackTrie;
use quorum_types::TrieHasher;

pub struct StackTrieHasher(StackTrie);

impl StackTrieHasher {
    /// `trie.NewStackTrie(nil)`
    pub fn new() -> StackTrieHasher {
        StackTrieHasher(StackTrie::new(None))
    }
}

impl Default for StackTrieHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl TrieHasher for StackTrieHasher {
    fn reset(&mut self) {
        self.0.reset()
    }
    fn update(&mut self, key: &[u8], value: &[u8]) {
        self.0.update(key, value)
    }
    fn hash(&mut self) -> Hash {
        self.0.hash()
    }
}
