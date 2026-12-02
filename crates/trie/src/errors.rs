//! Port of `trie/errors.go`.

use quorum_common::Hash;
use std::fmt;

/// `MissingNodeError` is returned by the trie functions (`try_get`, `try_update`,
/// `try_delete`) in the case where a trie node is not present in the local database.
/// It contains information necessary for retrieving the missing node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingNodeError {
    /// hash of the missing node
    pub node_hash: Hash,
    /// hex-encoded path to the missing node
    pub path: Vec<u8>,
}

impl fmt::Display for MissingNodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "missing trie node {} (path {})", hex::encode(self.node_hash.0), hex::encode(&self.path))
    }
}

impl std::error::Error for MissingNodeError {}
