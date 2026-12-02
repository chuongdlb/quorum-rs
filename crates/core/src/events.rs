//! Port of `core/events.go`.

use quorum_common::Hash;
use quorum_types::{Block, Log, Transaction};
use std::sync::Arc;

/// NewTxsEvent is posted when a batch of transactions enter the transaction pool.
#[derive(Clone, Debug)]
pub struct NewTxsEvent {
    pub txs: Vec<Arc<Transaction>>,
}

/// PendingLogsEvent is posted pre mining and notifies of pending logs.
/// (Deprecated in the Go source: the type does not exist in this version.)
///
/// PendingStateEvent is posted pre mining and notifies of pending state changes.
#[derive(Clone, Copy, Debug, Default)]
pub struct PendingStateEvent;

/// NewMinedBlockEvent is posted when a block has been imported.
#[derive(Clone, Debug)]
pub struct NewMinedBlockEvent {
    pub block: Arc<Block>,
}

/// RemovedLogsEvent is posted when a reorg happens
#[derive(Clone, Debug)]
pub struct RemovedLogsEvent {
    pub logs: Vec<Log>,
}

#[derive(Clone, Debug)]
pub struct ChainEvent {
    pub block: Arc<Block>,
    pub hash: Hash,
    pub logs: Vec<Log>,
}

#[derive(Clone, Debug)]
pub struct ChainSideEvent {
    pub block: Arc<Block>,
}

#[derive(Clone, Debug)]
pub struct ChainHeadEvent {
    pub block: Arc<Block>,
}
