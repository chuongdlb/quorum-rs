//! Port of `eth/downloader`: the manual full chain synchronisation.
//!
//! Ported: the downloader, its queue, result store and peer set, full sync, the raft bounded
//! full sync and fast sync (pivot, receipts, `statesync.go`). Not ported yet: the snap syncer
//! and the downloader's `api.go`; a snap sync request fails with an explicit error.

pub mod api;
pub mod downloader;
pub mod error;
pub mod metrics;
pub mod modes;
pub mod peer;
pub mod queue;
pub mod resultstore;
mod state_sync;
pub mod types;

pub use downloader::*;
pub use error::{ErrKind, Error, Result};
pub use modes::SyncMode;
pub use peer::{LightPeer, Peer, PeerConnection, PeerSet};
pub use types::{DataPack, Event, PeerDropFn};

use std::time::Duration;

/// Amount of blocks to be fetched per retrieval request
pub const MAX_BLOCK_FETCH: usize = 128;
/// Amount of block headers to be fetched per retrieval request
pub const MAX_HEADER_FETCH: usize = 192;
/// Number of header fetches to need for a skeleton assembly
pub const MAX_SKELETON_SIZE: usize = 128;
/// Amount of transaction receipts to allow fetching per request
pub const MAX_RECEIPT_FETCH: usize = 256;
/// Amount of node state values to allow fetching per request
pub const MAX_STATE_FETCH: usize = 384;

/// Minimum round-trip time to target for download requests
pub const RTT_MIN_ESTIMATE: Duration = Duration::from_secs(2);
/// Maximum round-trip time to target for download requests
pub const RTT_MAX_ESTIMATE: Duration = Duration::from_secs(20);
/// Worse confidence factor in our estimated RTT value
pub const RTT_MIN_CONFIDENCE: f64 = 0.1;
/// Constant scaling factor for RTT -> TTL conversion
pub const TTL_SCALING: u32 = 3;
/// Maximum TTL allowance to prevent reaching crazy timeouts
pub const TTL_LIMIT: Duration = Duration::from_secs(60);

/// Number of peers to tune based on (best peers)
pub const QOS_TUNING_PEERS: usize = 5;
/// Number of peers above which not to modify RTT confidence
pub const QOS_CONFIDENCE_CAP: u64 = 10;
/// Impact that a new tuning target has on the previous value
pub const QOS_TUNING_IMPACT: f64 = 0.25;

/// [eth/62] Maximum number of headers to queue for import (DOS protection)
pub const MAX_QUEUED_HEADERS: usize = 32 * 1024;
/// Number of header download results to import at once into the chain
pub const MAX_HEADERS_PROCESS: usize = 2048;
/// Number of content download results to import at once into the chain
pub const MAX_RESULTS_PROCESS: usize = 2048;
/// Maximum chain reorganisation for light sync (`params.LightImmutabilityThreshold`)
pub const LIGHT_MAX_FORK_ANCESTRY: u64 = quorum_params::LIGHT_IMMUTABILITY_THRESHOLD;

/// Threshold number of recent blocks to disable mini reorg protection
pub const REORG_PROT_THRESHOLD: u64 = 48;
/// Number of headers to delay delivering to cover mini reorgs
pub const REORG_PROT_HEADER_DELAY: usize = 2;

/// Verification frequency of the downloaded headers during fast sync
pub const FS_HEADER_CHECK_FREQUENCY: usize = 100;
/// Number of headers to discard in case a chain violation is detected
pub const FS_HEADER_SAFETY_NET: u64 = 2048;
/// Number of headers to verify before and after the pivot to accept it
pub const FS_HEADER_FORCE_VERIFY: u64 = 24;
/// Time interval to check for header continuations during state download
pub const FS_HEADER_CONT_CHECK: Duration = Duration::from_secs(3);
/// Number of blocks to retrieve fully even in fast sync
pub const FS_MIN_FULL_BLOCKS: u64 = 64;
