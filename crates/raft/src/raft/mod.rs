//! A line-by-line port of the Consensys etcd v3.3.13-quorum197 `raft` package (the state
//! machine, log, progress tracking, `MemoryStorage` and the `Node` driver, including the
//! Quorum `RoleChan` addition).

pub mod core;
pub mod log;
pub mod node;
pub mod progress;
pub mod rawnode;
pub mod read_only;
pub mod status;
pub mod storage;
pub mod unstable;
pub mod util;

use std::fmt;

/// `noLimit` is a value for maxSize that effectively means "no limit".
pub const NO_LIMIT: u64 = u64::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RaftError {
    /// `ErrCompacted`
    Compacted,
    /// `ErrSnapOutOfDate`
    SnapOutOfDate,
    /// `ErrUnavailable`
    Unavailable,
    /// `ErrSnapshotTemporarilyUnavailable`
    SnapshotTemporarilyUnavailable,
    /// `ErrProposalDropped`
    ProposalDropped,
    /// `ErrStopped`
    Stopped,
    /// context canceled
    Canceled,
    /// context deadline exceeded
    DeadlineExceeded,
}

impl fmt::Display for RaftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            RaftError::Compacted => "requested index is unavailable due to compaction",
            RaftError::SnapOutOfDate => "requested index is older than the existing snapshot",
            RaftError::Unavailable => "requested entry at index is unavailable",
            RaftError::SnapshotTemporarilyUnavailable => "snapshot is temporarily unavailable",
            RaftError::ProposalDropped => "raft proposal dropped",
            RaftError::Stopped => "raft: stopped",
            RaftError::Canceled => "context canceled",
            RaftError::DeadlineExceeded => "context deadline exceeded",
        };
        f.write_str(s)
    }
}

impl std::error::Error for RaftError {}

pub use self::core::{Config, Raft, SoftState, StateType, NONE};
pub use self::node::{Context, Node, Peer, Ready, Role, RoleChan, SnapshotStatus};
pub use self::rawnode::RawNode;
pub use self::progress::{Progress, ProgressState};
pub use self::read_only::{ReadOnlyOption, ReadState};
pub use self::status::Status;
pub use self::storage::{MemoryStorage, Storage};
