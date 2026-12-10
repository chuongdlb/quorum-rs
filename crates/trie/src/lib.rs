//! Port of GoQuorum's `trie` package: Merkle Patricia Tries.

mod committer;
mod database;
mod dirties;
mod encoding;
mod errors;
mod fastcache;
mod hasher;
mod keccak;
mod memcache_metrics;
mod iterator;
mod node;
mod proof;
mod secure_trie;
mod stacktrie;
mod sync;
mod sync_bloom;
mod trie;

pub use database::{Config, Database, NotFoundError, StorageSize, CACHED_NODE_CHILDREN_SIZE, CACHED_NODE_SIZE};
pub use encoding::{
    compact_to_hex, decode_nibbles, has_term, hex_to_compact, hex_to_compact_in_place, hex_to_keybytes,
    keybytes_to_hex, prefix_len,
};
pub use errors::MissingNodeError;
pub use fastcache::{xxhash64, FastCache};
pub use node::DecodeError;
pub use trie::{GetNodeError, LeafCallback, LeafError, Trie, EMPTY_ROOT, EMPTY_STATE};
pub use iterator::{new_difference_iterator, new_union_iterator, Iterator, NodeIterator};
pub use secure_trie::SecureTrie;
pub use stacktrie::{CommitDisabled, StackDb, StackTrie};
pub use proof::{verify_proof, verify_range_proof, ProofError};
pub use sync::{new_sync_path, AfterChildren, SyncCallback, SyncError, SyncPath, SyncResult, TrieSync};
pub use sync_bloom::SyncBloom;

#[cfg(test)]
mod tests;
