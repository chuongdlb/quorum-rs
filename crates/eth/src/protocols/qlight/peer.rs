//! Port of `eth/protocols/qlight/peer.go`: the per-peer state of the `qlight` protocol.

use super::protocol::*;
use crate::protocols::eth::{Peer as EthProtoPeer, NewBlockPacket, NEW_BLOCK_MSG};
use quorum_common::{Hash, U256};
use quorum_p2p::message::{send, MsgReadWriter};
use quorum_p2p::peer_error::Result;
use quorum_p2p::util::{BoxFuture, Signal};
use quorum_qlight::BlockPrivateData;
use quorum_types::Block;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// Go `maxKnownBlocks`: the maximum block hashes to keep in the known list before starting to
/// randomly evict them.
pub const MAX_KNOWN_BLOCKS: usize = 1024;

/// Go `maxQueuedBlocks`: the maximum number of block propagations to queue up before dropping
/// broadcasts. There's not much point in queueing stale blocks, so a few that might cover
/// uncles should be enough.
pub const MAX_QUEUED_BLOCKS: usize = 4;

/// Go `blockPropagation`.
pub struct BlockPropagation {
    pub block: Arc<Block>,
    pub td: U256,
    pub block_private_data: Option<BlockPrivateData>,
}

/// Go `QLightPeriodicAuthFunc`: re-checks the peer's token.
pub type PeriodicAuthFunc = Arc<dyn Fn() -> BoxFuture<'static, std::result::Result<(), String>> + Send + Sync>;

/// Go `Peer`: a collection of relevant information we have about a `qlight` peer.
pub struct Peer {
    id: String,
    /// The embedded P2P package peer.
    pub peer: Arc<quorum_p2p::peer::Peer>,
    pub(crate) rw: Arc<dyn MsgReadWriter>,
    /// Protocol version negotiated
    version: u32,

    /// Go `EthPeer`: the `eth/65` peer sharing this connection.
    pub eth_peer: Arc<EthProtoPeer>,

    /// Set of block hashes known to be known by this peer
    known_blocks: Mutex<HashSet<Hash>>,
    /// Queue of blocks to broadcast to the peer
    queued_blocks: mpsc::Sender<BlockPropagation>,

    /// Termination signal to stop the broadcasters
    term: Signal,

    qlight_server: AtomicBool,
    qlight_psi: Mutex<String>,
    qlight_token: Mutex<String>,

    /// Go `QLightPeriodicAuthFunc`
    pub(crate) periodic_auth_func: Mutex<Option<PeriodicAuthFunc>>,
}

impl Peer {
    /// Go `NewPeer`: creates a wrapper for a network connection and negotiated protocol
    /// version. The receiving end of the block queue is returned for the broadcaster.
    pub fn new(version: u32, p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>, eth_peer: Arc<EthProtoPeer>) -> (Arc<Peer>, mpsc::Receiver<BlockPropagation>) {
        let (tx, rx) = mpsc::channel(MAX_QUEUED_BLOCKS);
        let peer = Arc::new(Peer {
            id: p.id().to_string(),
            peer: p,
            rw,
            version,
            eth_peer,
            known_blocks: Mutex::new(HashSet::new()),
            queued_blocks: tx,
            term: Signal::new(),
            qlight_server: AtomicBool::new(false),
            qlight_psi: Mutex::new(String::new()),
            qlight_token: Mutex::new(String::new()),
            periodic_auth_func: Mutex::new(None),
        });
        (peer, rx)
    }

    /// Go `NewPeerWithBlockBroadcast`: also starts the block broadcaster (server side).
    pub fn new_with_block_broadcast(version: u32, p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>, eth_peer: Arc<EthProtoPeer>) -> Arc<Peer> {
        let (peer, rx) = Peer::new(version, p, rw, eth_peer);
        tokio::spawn(peer.clone().broadcast_blocks_qlight_server(rx));
        peer
    }

    /// Go `ID`: the peer's unique identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Go `Version`: the peer's negotiated protocol version.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Go `QLightServer`.
    pub fn qlight_server(&self) -> bool {
        self.qlight_server.load(Ordering::SeqCst)
    }

    /// Go `QLightPSI`.
    pub fn qlight_psi(&self) -> String {
        self.qlight_psi.lock().unwrap().clone()
    }

    /// Go `QLightToken`.
    pub fn qlight_token(&self) -> String {
        self.qlight_token.lock().unwrap().clone()
    }

    pub(crate) fn set_qlight_status(&self, server: bool, psi: String, token: String) {
        self.qlight_server.store(server, Ordering::SeqCst);
        *self.qlight_psi.lock().unwrap() = psi;
        *self.qlight_token.lock().unwrap() = token;
    }

    pub(crate) fn set_qlight_token(&self, token: String) {
        *self.qlight_token.lock().unwrap() = token;
    }

    pub(crate) fn term(&self) -> &Signal {
        &self.term
    }

    /// Go `SendNewAuthToken`.
    pub async fn send_new_auth_token(&self, token: &str) -> Result<()> {
        send(&*self.rw, QLIGHT_TOKEN_UPDATE_MSG, &QLightTokenUpdateData { token: token.to_string() }).await
    }

    fn mark_block(&self, hash: Hash) {
        // Mark all the block hash as known, but ensure we don't overflow our limits
        let mut g = self.known_blocks.lock().unwrap();
        while g.len() >= MAX_KNOWN_BLOCKS {
            let k = *g.iter().next().expect("non-empty");
            g.remove(&k);
        }
        g.insert(hash);
    }

    /// Go `SendNewBlock`: sends the block on this connection's `NewBlock` message.
    pub async fn send_new_block(&self, block: &Arc<Block>, td: U256) -> Result<()> {
        self.mark_block(block.hash());
        send(&*self.rw, NEW_BLOCK_MSG, &NewBlockPacket { block: (**block).clone(), td }).await
    }

    /// Go `SendBlockPrivateData`.
    pub async fn send_block_private_data(&self, data: Vec<BlockPrivateData>) -> Result<()> {
        send(&*self.rw, QLIGHT_NEW_BLOCK_PRIVATE_DATA_MSG, &BlockPrivateDataPacket(data)).await
    }

    /// Go `AsyncSendNewBlock`: queues an entire block for propagation to a remote peer. If the
    /// peer's broadcast queue is full, the event is silently dropped.
    pub fn async_send_new_block(&self, block: Arc<Block>, td: U256, block_private_data: Option<BlockPrivateData>) {
        let hash = block.hash();
        let number = block.number_u64();
        match self.queued_blocks.try_send(BlockPropagation { block, td, block_private_data }) {
            Ok(()) => self.mark_block(hash),
            Err(_) => quorum_log::debug!("Dropping block propagation", "number" => number, "hash" => format!("{:#x}", hash)),
        }
    }

    /// Go `KnownBlock`: whether the peer is known to already have a block.
    pub fn known_block(&self, hash: &Hash) -> bool {
        self.known_blocks.lock().unwrap().contains(hash)
    }

    /// Go `Close`: terminates the broadcasters.
    pub fn close(&self) {
        self.term.fire();
    }
}
