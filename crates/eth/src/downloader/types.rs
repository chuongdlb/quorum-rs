//! Port of `eth/downloader/types.go` and `events.go`.

use quorum_types::{Header, Receipt, Transaction};
use std::sync::Arc;

/// Go `peerDropFn`: a callback type for dropping a peer detected as malicious.
pub type PeerDropFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Go `dataPack`: a data message returned by a peer for some query.
#[derive(Clone, Debug)]
pub enum DataPack {
    /// A batch of block headers returned by a peer.
    Headers { peer_id: String, headers: Vec<Arc<Header>> },
    /// A batch of block bodies returned by a peer.
    Bodies { peer_id: String, transactions: Vec<Vec<Arc<Transaction>>>, uncles: Vec<Vec<Header>> },
    /// A batch of receipts returned by a peer.
    Receipts { peer_id: String, receipts: Vec<Vec<Receipt>> },
    /// A batch of states returned by a peer.
    States { peer_id: String, states: Vec<Vec<u8>> },
}

impl DataPack {
    /// Go `PeerId`.
    pub fn peer_id(&self) -> &str {
        match self {
            DataPack::Headers { peer_id, .. } | DataPack::Bodies { peer_id, .. } | DataPack::Receipts { peer_id, .. } | DataPack::States { peer_id, .. } => peer_id,
        }
    }

    /// Go `Items`.
    pub fn items(&self) -> usize {
        match self {
            DataPack::Headers { headers, .. } => headers.len(),
            DataPack::Bodies { transactions, uncles, .. } => transactions.len().min(uncles.len()),
            DataPack::Receipts { receipts, .. } => receipts.len(),
            DataPack::States { states, .. } => states.len(),
        }
    }

    /// Go `Stats`.
    pub fn stats(&self) -> String {
        match self {
            DataPack::Headers { headers, .. } => format!("{}", headers.len()),
            DataPack::Bodies { transactions, uncles, .. } => format!("{}:{}", transactions.len(), uncles.len()),
            DataPack::Receipts { receipts, .. } => format!("{}", receipts.len()),
            DataPack::States { states, .. } => format!("{}", states.len()),
        }
    }
}

/// Go `StartEvent`, `DoneEvent` and `FailedEvent`, posted on the downloader's feed.
#[derive(Clone, Debug)]
pub enum Event {
    Start,
    /// `DoneEvent`; `latest` is `None` for the raft bounded sync.
    Done { latest: Option<Arc<Header>> },
    Failed { err: String },
}
