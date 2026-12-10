//! Port of `eth/protocols/snap/peer.go`.

use super::protocol::*;
use super::tracker::request_tracker;
use quorum_common::Hash;
use quorum_p2p::message::{send, MsgReadWriter};
use quorum_p2p::peer_error::Result;
use std::sync::Arc;

/// Go `Peer`: a collection of relevant information we have about a `snap` peer.
pub struct Peer {
    /// Unique ID for the peer, cached
    id: String,
    /// The embedded P2P package peer
    pub peer: Arc<quorum_p2p::peer::Peer>,
    /// Input/output streams for snap
    pub(crate) rw: Arc<dyn MsgReadWriter>,
    /// Protocol version negotiated
    version: u32,
}

impl Peer {
    /// Go `newPeer`: creates a wrapper for a network connection and negotiated protocol
    /// version.
    pub fn new(version: u32, p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>) -> Arc<Peer> {
        let id = p.id().to_string();
        Arc::new(Peer { id, peer: p, rw, version })
    }

    /// Go `ID`: the peer's unique identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Go `Version`: the peer's negotiated `snap` protocol version.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Go `RequestAccountRange`: fetches a batch of accounts rooted in a specific account
    /// trie, starting with the origin.
    pub async fn request_account_range(&self, id: u64, root: Hash, origin: Hash, limit: Hash, bytes: u64) -> Result<()> {
        quorum_log::trace!("Fetching range of accounts", "reqid" => id, "root" => format!("{root:x}"), "origin" => format!("{origin:x}"), "limit" => format!("{limit:x}"), "bytes" => bytes);
        request_tracker().track(&self.id, self.version, GET_ACCOUNT_RANGE_MSG, ACCOUNT_RANGE_MSG, id);
        send(&*self.rw, GET_ACCOUNT_RANGE_MSG, &GetAccountRangePacket { id, root, origin, limit, bytes }).await
    }

    /// Go `RequestStorageRanges`: fetches a batch of storage slots belonging to one or more
    /// accounts. If slots from only one account is requested, an origin marker may also be
    /// used to retrieve from there.
    pub async fn request_storage_ranges(&self, id: u64, root: Hash, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, bytes: u64) -> Result<()> {
        if accounts.len() == 1 && !origin.is_empty() {
            quorum_log::trace!("Fetching range of large storage slots", "reqid" => id, "root" => format!("{root:x}"), "account" => format!("{:x}", accounts[0]), "bytes" => bytes);
        } else {
            quorum_log::trace!("Fetching ranges of small storage slots", "reqid" => id, "root" => format!("{root:x}"), "accounts" => accounts.len(), "bytes" => bytes);
        }
        request_tracker().track(&self.id, self.version, GET_STORAGE_RANGES_MSG, STORAGE_RANGES_MSG, id);
        send(&*self.rw, GET_STORAGE_RANGES_MSG, &GetStorageRangesPacket { id, root, accounts, origin, limit, bytes }).await
    }

    /// Go `RequestByteCodes`: fetches a batch of bytecodes by hash.
    pub async fn request_byte_codes(&self, id: u64, hashes: Vec<Hash>, bytes: u64) -> Result<()> {
        quorum_log::trace!("Fetching set of byte codes", "reqid" => id, "hashes" => hashes.len(), "bytes" => bytes);
        request_tracker().track(&self.id, self.version, GET_BYTE_CODES_MSG, BYTE_CODES_MSG, id);
        send(&*self.rw, GET_BYTE_CODES_MSG, &GetByteCodesPacket { id, hashes, bytes }).await
    }

    /// Go `RequestTrieNodes`: fetches a batch of account or storage trie nodes rooted in a
    /// specific state trie.
    pub async fn request_trie_nodes(&self, id: u64, root: Hash, paths: Vec<TrieNodePathSet>, bytes: u64) -> Result<()> {
        quorum_log::trace!("Fetching set of trie nodes", "reqid" => id, "root" => format!("{root:x}"), "pathsets" => paths.len(), "bytes" => bytes);
        request_tracker().track(&self.id, self.version, GET_TRIE_NODES_MSG, TRIE_NODES_MSG, id);
        send(&*self.rw, GET_TRIE_NODES_MSG, &GetTrieNodesPacket { id, root, paths, bytes }).await
    }
}
