//! Errors of the snapshot package (Go `ErrSnapshotStale`, `ErrNotCoveredYet`, ...).

use std::fmt;

/// An error returned by the snapshot accessors. The three sentinel errors of Go compare equal
/// by identity there and by variant here; everything else carries its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Go `ErrSnapshotStale`: the underlying snapshot layer had been invalidated due to the
    /// chain progressing forward far enough to not maintain the layer's original state.
    SnapshotStale,
    /// Go `ErrNotCoveredYet`: the underlying snapshot is being generated currently and the
    /// requested data item is not yet in the range of accounts covered.
    NotCoveredYet,
    /// Go `ErrNotConstructed`: the callers want to iterate the snapshot while the generation
    /// is not finished yet.
    NotConstructed,
    /// Go `errSnapshotCycle`: a snapshot is attempted to be inserted that forms a cycle in the
    /// snapshot tree.
    SnapshotCycle,
    /// Go `errMissingTrie`.
    MissingTrie,
    /// Any other error, by message.
    Other(String),
}

impl Error {
    pub(crate) fn other(msg: impl Into<String>) -> Error {
        Error::Other(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::SnapshotStale => f.write_str("snapshot stale"),
            Error::NotCoveredYet => f.write_str("not covered yet"),
            Error::NotConstructed => f.write_str("snapshot is not constructed"),
            Error::SnapshotCycle => f.write_str("snapshot cycle"),
            Error::MissingTrie => f.write_str("missing trie"),
            Error::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<quorum_ethdb::Error> for Error {
    fn from(e: quorum_ethdb::Error) -> Error {
        Error::Other(e.to_string())
    }
}

impl From<quorum_rlp::Error> for Error {
    fn from(e: quorum_rlp::Error) -> Error {
        Error::Other(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
