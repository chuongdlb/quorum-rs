//! Port of `eth/protocols/eth/peer.go` and `qlight_deps.go`: the per-peer state of the `eth`
//! protocol (known sets, broadcast queues, request helpers).

use super::protocol::*;
use super::tracker::request_tracker;
use quorum_common::{Hash, U256};
use quorum_p2p::message::{send, send_with_no_encoding, MsgReadWriter};
use quorum_p2p::peer_error::Result;
use quorum_p2p::util::Signal;
use quorum_types::{Block, Header, Transaction};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// The maximum transactions hashes to keep in the known list before starting to randomly
/// evict them.
pub const MAX_KNOWN_TXS: usize = 32768;
/// The maximum block hashes to keep in the known list before starting to randomly evict them.
pub const MAX_KNOWN_BLOCKS: usize = 1024;
/// The maximum number of transactions to queue up before dropping older broadcasts.
pub const MAX_QUEUED_TXS: usize = 4096;
/// The maximum number of transaction announcements to queue up before dropping older
/// announcements.
pub const MAX_QUEUED_TX_ANNS: usize = 4096;
/// The maximum number of block propagations to queue up before dropping broadcasts. There's
/// not much point in queueing stale blocks, so a few that might cover uncles should be enough.
pub const MAX_QUEUED_BLOCKS: usize = 4;
/// The maximum number of block announcements to queue up before dropping announcements.
pub const MAX_QUEUED_BLOCK_ANNS: usize = 4;

/// Defines the methods needed by the protocol handler to serve transactions.
pub trait TxPool: Send + Sync {
    /// Retrieves the transaction from the local txpool with the given hash.
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>>;
}

/// A block propagation event, waiting for its turn in the broadcast queue.
pub struct BlockPropagation {
    pub block: Arc<Block>,
    pub td: U256,
}

/// A set of hashes that evicts an arbitrary element when full (Go `mapset.Pop`).
#[derive(Default)]
struct KnownSet(HashSet<Hash>);

impl KnownSet {
    /// Removes arbitrary elements until `len() <= limit`.
    fn shrink_to(&mut self, limit: usize) {
        while self.0.len() > limit {
            let k = *self.0.iter().next().expect("non-empty");
            self.0.remove(&k);
        }
    }

    /// Go's `for Cardinality() >= max { Pop() }; Add(hash)`.
    fn mark(&mut self, hash: Hash, max: usize) {
        if max > 0 {
            self.shrink_to(max - 1);
        }
        self.0.insert(hash);
    }

    /// Go's `for Cardinality() > max(0, max-len(hashes)) { Pop() }; Add(hashes...)`.
    fn mark_all(&mut self, hashes: &[Hash], max: usize) {
        self.shrink_to(max.saturating_sub(hashes.len()));
        self.0.extend(hashes.iter().copied());
    }
}

/// The receiving ends of a peer's broadcast queues.
pub struct BroadcastQueues {
    queued_blocks: mpsc::Receiver<BlockPropagation>,
    queued_block_anns: mpsc::Receiver<Arc<Block>>,
    tx_broadcast: mpsc::Receiver<Vec<Hash>>,
    tx_announce: mpsc::Receiver<Vec<Hash>>,
}

/// A collection of relevant information we have about a `eth` peer.
pub struct Peer {
    id: String,
    /// The embedded P2P package peer.
    pub peer: Arc<quorum_p2p::peer::Peer>,
    /// Input/output streams for the protocol.
    pub(crate) rw: Arc<dyn MsgReadWriter>,
    version: u32,

    head: Mutex<(Hash, U256)>,

    known_blocks: Mutex<KnownSet>,
    queued_blocks: mpsc::Sender<BlockPropagation>,
    queued_block_anns: mpsc::Sender<Arc<Block>>,

    pub(crate) txpool: Arc<dyn TxPool>,
    known_txs: Mutex<KnownSet>,
    tx_broadcast: mpsc::Sender<Vec<Hash>>,
    tx_announce: mpsc::Sender<Vec<Hash>>,

    /// Termination signal to stop the broadcasters.
    term: Signal,

    /// Quorum: the RW for the consensus devp2p protocol, e.g. "istanbul/100".
    consensus_rw: Mutex<Option<Arc<dyn MsgReadWriter>>>,
}

impl Peer {
    /// Go `NewPeerNoBroadcast`: a wrapper for a network connection and negotiated protocol
    /// version without any broadcast loops running. The queues are returned to be run by the
    /// caller (see [`Peer::new`]).
    pub fn new_no_broadcast(version: u32, p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>, txpool: Arc<dyn TxPool>) -> (Arc<Peer>, BroadcastQueues) {
        let (qb_tx, qb_rx) = mpsc::channel(MAX_QUEUED_BLOCKS);
        let (qa_tx, qa_rx) = mpsc::channel(MAX_QUEUED_BLOCK_ANNS);
        // Go's tx channels are unbuffered: a send completes when the broadcaster takes it.
        let (tb_tx, tb_rx) = mpsc::channel(1);
        let (ta_tx, ta_rx) = mpsc::channel(1);
        let peer = Arc::new(Peer {
            id: p.id().to_string(),
            peer: p,
            rw,
            version,
            head: Mutex::new((Hash::default(), U256::ZERO)),
            known_blocks: Mutex::new(KnownSet::default()),
            queued_blocks: qb_tx,
            queued_block_anns: qa_tx,
            txpool,
            known_txs: Mutex::new(KnownSet::default()),
            tx_broadcast: tb_tx,
            tx_announce: ta_tx,
            term: Signal::new(),
            consensus_rw: Mutex::new(None),
        });
        (peer, BroadcastQueues { queued_blocks: qb_rx, queued_block_anns: qa_rx, tx_broadcast: tb_rx, tx_announce: ta_rx })
    }

    /// Go `NewPeerWithTxBroadcast`: starts the transaction broadcasters only.
    pub fn new_with_tx_broadcast(version: u32, p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>, txpool: Arc<dyn TxPool>) -> Arc<Peer> {
        let (peer, q) = Peer::new_no_broadcast(version, p, rw, txpool);
        tokio::spawn(peer.clone().broadcast_transactions(q.tx_broadcast));
        if version >= ETH65 {
            tokio::spawn(peer.clone().announce_transactions(q.tx_announce));
        }
        peer
    }

    /// Go `NewPeer`: a wrapper for a network connection and negotiated protocol version. All
    /// the broadcasters are started.
    pub fn new(version: u32, p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>, txpool: Arc<dyn TxPool>) -> Arc<Peer> {
        let (peer, q) = Peer::new_no_broadcast(version, p, rw, txpool);
        tokio::spawn(peer.clone().broadcast_blocks(q.queued_blocks, q.queued_block_anns));
        tokio::spawn(peer.clone().broadcast_transactions(q.tx_broadcast));
        if version >= ETH65 {
            tokio::spawn(peer.clone().announce_transactions(q.tx_announce));
        }
        peer
    }

    /// Go `Close`: signals the broadcast tasks to terminate. Only ever call this if you
    /// created the peer yourself via `new`.
    pub fn close(&self) {
        self.term.fire();
    }

    pub(crate) fn term(&self) -> &Signal {
        &self.term
    }

    /// Go `ID`: the peer's unique identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Go `Version`: the peer's negotiated `eth` protocol version.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Go `Head`: the current head hash and total difficulty of the peer.
    pub fn head(&self) -> (Hash, U256) {
        *self.head.lock().unwrap()
    }

    /// Go `SetHead`: updates the head hash and total difficulty of the peer.
    pub fn set_head(&self, hash: Hash, td: U256) {
        *self.head.lock().unwrap() = (hash, td);
    }

    /// Go `KnownBlock`: whether the peer is known to already have a block.
    pub fn known_block(&self, hash: &Hash) -> bool {
        self.known_blocks.lock().unwrap().0.contains(hash)
    }

    /// Go `KnownTransaction`: whether the peer is known to already have a transaction.
    pub fn known_transaction(&self, hash: &Hash) -> bool {
        self.known_txs.lock().unwrap().0.contains(hash)
    }

    /// Go `markBlock` / `MarkBlock`: marks a block as known for the peer, ensuring that the
    /// block will never be propagated to this particular peer.
    pub fn mark_block(&self, hash: Hash) {
        self.known_blocks.lock().unwrap().mark(hash, MAX_KNOWN_BLOCKS);
    }

    /// Go `markTransaction` / `MarkTransaction`.
    pub fn mark_transaction(&self, hash: Hash) {
        self.known_txs.lock().unwrap().mark(hash, MAX_KNOWN_TXS);
    }

    fn mark_txs(&self, hashes: &[Hash]) {
        self.known_txs.lock().unwrap().mark_all(hashes, MAX_KNOWN_TXS);
    }

    fn mark_blocks(&self, hashes: &[Hash]) {
        self.known_blocks.lock().unwrap().mark_all(hashes, MAX_KNOWN_BLOCKS);
    }

    /// Go `SendTransactions`: sends transactions to the peer and includes the hashes in its
    /// transaction hash set for future reference.
    ///
    /// This method is a helper used by the async transaction sender. Don't call it directly
    /// as the queueing (memory) and transmission (bandwidth) costs should not be managed
    /// directly.
    pub async fn send_transactions(&self, txs: &[Arc<Transaction>]) -> Result<()> {
        let hashes: Vec<Hash> = txs.iter().map(|t| t.hash()).collect();
        self.mark_txs(&hashes);
        send(&*self.rw, TRANSACTIONS_MSG, &TransactionsPacket(txs.to_vec())).await
    }

    /// Go `AsyncSendTransactions`: queues a list of transactions (by hash) to eventually
    /// propagate to a remote peer. The number of pending sends are capped (new ones will force
    /// old sends to be dropped).
    pub async fn async_send_transactions(&self, hashes: Vec<Hash>) {
        tokio::select! {
            r = self.tx_broadcast.send(hashes.clone()) => {
                if r.is_ok() {
                    self.mark_txs(&hashes);
                }
            }
            _ = self.term.wait() => {
                quorum_log::debug!("Dropping transaction propagation", "count" => hashes.len());
            }
        }
    }

    /// Go `sendPooledTransactionHashes`: sends transaction hashes to the peer and includes
    /// them in its transaction hash set for future reference.
    pub(crate) async fn send_pooled_transaction_hashes(&self, hashes: &[Hash]) -> Result<()> {
        self.mark_txs(hashes);
        send(&*self.rw, NEW_POOLED_TRANSACTION_HASHES_MSG, &NewPooledTransactionHashesPacket(hashes.to_vec())).await
    }

    /// Go `AsyncSendPooledTransactionHashes`: queues a list of transactions hashes to
    /// eventually announce to a remote peer.
    pub async fn async_send_pooled_transaction_hashes(&self, hashes: Vec<Hash>) {
        tokio::select! {
            r = self.tx_announce.send(hashes.clone()) => {
                if r.is_ok() {
                    self.mark_txs(&hashes);
                }
            }
            _ = self.term.wait() => {
                quorum_log::debug!("Dropping transaction announcement", "count" => hashes.len());
            }
        }
    }

    /// Go `SendPooledTransactionsRLP`: sends requested transactions to the peer and adds the
    /// hashes in its transaction hash set for future reference.
    ///
    /// Note, the method assumes the hashes are correct and correspond to the list of
    /// transactions being sent.
    pub async fn send_pooled_transactions_rlp(&self, hashes: &[Hash], txs: Vec<Vec<u8>>) -> Result<()> {
        self.mark_txs(hashes);
        send(&*self.rw, POOLED_TRANSACTIONS_MSG, &RawList(txs)).await
    }

    /// Go `ReplyPooledTransactionsRLP`: the eth/66 version of `send_pooled_transactions_rlp`.
    pub async fn reply_pooled_transactions_rlp(&self, id: u64, hashes: &[Hash], txs: Vec<Vec<u8>>) -> Result<()> {
        self.mark_txs(hashes);
        send(&*self.rw, POOLED_TRANSACTIONS_MSG, &Packet66 { request_id: id, packet: RawList(txs) }).await
    }

    /// Go `SendNewBlockHashes`: announces the availability of a number of blocks through a
    /// hash notification.
    pub async fn send_new_block_hashes(&self, hashes: &[Hash], numbers: &[u64]) -> Result<()> {
        self.mark_blocks(hashes);
        let request = NewBlockHashesPacket(hashes.iter().zip(numbers).map(|(h, n)| NewBlockHash { hash: *h, number: *n }).collect());
        send(&*self.rw, NEW_BLOCK_HASHES_MSG, &request).await
    }

    /// Go `AsyncSendNewBlockHash`: queues the availability of a block for propagation to a
    /// remote peer. If the peer's broadcast queue is full, the event is silently dropped.
    pub fn async_send_new_block_hash(&self, block: Arc<Block>) {
        let hash = block.hash();
        let number = block.number_u64();
        if self.queued_block_anns.try_send(block).is_ok() {
            self.known_blocks.lock().unwrap().mark(hash, MAX_KNOWN_BLOCKS);
        } else {
            quorum_log::debug!("Dropping block announcement", "number" => number, "hash" => format!("{hash:x}"));
        }
    }

    /// Go `SendNewBlock`: propagates an entire block to a remote peer.
    pub async fn send_new_block(&self, block: &Arc<Block>, td: U256) -> Result<()> {
        self.known_blocks.lock().unwrap().mark(block.hash(), MAX_KNOWN_BLOCKS);
        send(&*self.rw, NEW_BLOCK_MSG, &NewBlockPacket { block: (**block).clone(), td }).await
    }

    /// Go `AsyncSendNewBlock`: queues an entire block for propagation to a remote peer. If the
    /// peer's broadcast queue is full, the event is silently dropped.
    pub fn async_send_new_block(&self, block: Arc<Block>, td: U256) {
        let hash = block.hash();
        let number = block.number_u64();
        if self.queued_blocks.try_send(BlockPropagation { block, td }).is_ok() {
            self.known_blocks.lock().unwrap().mark(hash, MAX_KNOWN_BLOCKS);
        } else {
            quorum_log::debug!("Dropping block propagation", "number" => number, "hash" => format!("{hash:x}"));
        }
    }

    /// Go `SendBlockHeaders`: sends a batch of block headers to the remote peer.
    pub async fn send_block_headers(&self, headers: &[Arc<Header>]) -> Result<()> {
        send(&*self.rw, BLOCK_HEADERS_MSG, &HeaderRefs(headers)).await
    }

    /// Go `ReplyBlockHeaders`: the eth/66 version of `send_block_headers`.
    pub async fn reply_block_headers(&self, id: u64, headers: &[Arc<Header>]) -> Result<()> {
        send(&*self.rw, BLOCK_HEADERS_MSG, &Packet66 { request_id: id, packet: HeaderRefs(headers) }).await
    }

    /// Go `SendBlockBodiesRLP`: sends a batch of block contents to the remote peer from an
    /// already RLP encoded format.
    pub async fn send_block_bodies_rlp(&self, bodies: Vec<Vec<u8>>) -> Result<()> {
        send(&*self.rw, BLOCK_BODIES_MSG, &RawList(bodies)).await
    }

    /// Go `ReplyBlockBodiesRLP`: the eth/66 version of `send_block_bodies_rlp`.
    pub async fn reply_block_bodies_rlp(&self, id: u64, bodies: Vec<Vec<u8>>) -> Result<()> {
        send(&*self.rw, BLOCK_BODIES_MSG, &Packet66 { request_id: id, packet: RawList(bodies) }).await
    }

    /// Go `SendNodeData`: sends a batch of arbitrary internal data, corresponding to the
    /// hashes requested.
    pub async fn send_node_data(&self, data: Vec<Vec<u8>>) -> Result<()> {
        send(&*self.rw, NODE_DATA_MSG, &NodeDataPacket(data)).await
    }

    /// Go `ReplyNodeData`: the eth/66 response to GetNodeData.
    pub async fn reply_node_data(&self, id: u64, data: Vec<Vec<u8>>) -> Result<()> {
        send(&*self.rw, NODE_DATA_MSG, &Packet66 { request_id: id, packet: NodeDataPacket(data) }).await
    }

    /// Go `SendReceiptsRLP`: sends a batch of transaction receipts, corresponding to the ones
    /// requested from an already RLP encoded format.
    pub async fn send_receipts_rlp(&self, receipts: Vec<Vec<u8>>) -> Result<()> {
        send(&*self.rw, RECEIPTS_MSG, &RawList(receipts)).await
    }

    /// Go `ReplyReceiptsRLP`: the eth/66 response to GetReceipts.
    pub async fn reply_receipts_rlp(&self, id: u64, receipts: Vec<Vec<u8>>) -> Result<()> {
        send(&*self.rw, RECEIPTS_MSG, &Packet66 { request_id: id, packet: RawList(receipts) }).await
    }

    async fn send_header_query(&self, query: GetBlockHeadersPacket) -> Result<()> {
        if let Err(e) = query.origin.check() {
            return Err(quorum_p2p::peer_error::Error::msg(e));
        }
        if self.version >= ETH66 {
            let id = rand_u64();
            request_tracker().track(&self.id, self.version, GET_BLOCK_HEADERS_MSG, BLOCK_HEADERS_MSG, id);
            return send(&*self.rw, GET_BLOCK_HEADERS_MSG, &Packet66 { request_id: id, packet: query }).await;
        }
        send(&*self.rw, GET_BLOCK_HEADERS_MSG, &query).await
    }

    /// Go `RequestOneHeader`: a wrapper around the header query functions to fetch a single
    /// header. It is used solely by the fetcher.
    pub async fn request_one_header(&self, hash: Hash) -> Result<()> {
        quorum_log::debug!("Fetching single header", "hash" => format!("{hash:x}"));
        self.send_header_query(GetBlockHeadersPacket { origin: HashOrNumber { hash, number: 0 }, amount: 1, skip: 0, reverse: false }).await
    }

    /// Go `RequestHeadersByHash`: fetches a batch of blocks' headers corresponding to the
    /// specified header query, based on the hash of an origin block.
    pub async fn request_headers_by_hash(&self, origin: Hash, amount: usize, skip: usize, reverse: bool) -> Result<()> {
        quorum_log::debug!("Fetching batch of headers", "count" => amount, "fromhash" => format!("{origin:x}"), "skip" => skip, "reverse" => reverse);
        self.send_header_query(GetBlockHeadersPacket { origin: HashOrNumber { hash: origin, number: 0 }, amount: amount as u64, skip: skip as u64, reverse }).await
    }

    /// Go `RequestHeadersByNumber`: fetches a batch of blocks' headers corresponding to the
    /// specified header query, based on the number of an origin block.
    pub async fn request_headers_by_number(&self, origin: u64, amount: usize, skip: usize, reverse: bool) -> Result<()> {
        quorum_log::debug!("Fetching batch of headers", "count" => amount, "fromnum" => origin, "skip" => skip, "reverse" => reverse);
        self.send_header_query(GetBlockHeadersPacket { origin: HashOrNumber { hash: Hash::default(), number: origin }, amount: amount as u64, skip: skip as u64, reverse }).await
    }

    /// Go `RequestBodies`: fetches a batch of blocks' bodies corresponding to the hashes
    /// specified.
    pub async fn request_bodies(&self, hashes: Vec<Hash>) -> Result<()> {
        quorum_log::debug!("Fetching batch of block bodies", "count" => hashes.len());
        if self.version >= ETH66 {
            let id = rand_u64();
            request_tracker().track(&self.id, self.version, GET_BLOCK_BODIES_MSG, BLOCK_BODIES_MSG, id);
            return send(&*self.rw, GET_BLOCK_BODIES_MSG, &Packet66 { request_id: id, packet: GetBlockBodiesPacket(hashes) }).await;
        }
        send(&*self.rw, GET_BLOCK_BODIES_MSG, &GetBlockBodiesPacket(hashes)).await
    }

    /// Go `RequestNodeData`: fetches a batch of arbitrary data from a node's known state
    /// data, corresponding to the specified hashes.
    pub async fn request_node_data(&self, hashes: Vec<Hash>) -> Result<()> {
        quorum_log::debug!("Fetching batch of state data", "count" => hashes.len());
        if self.version >= ETH66 {
            let id = rand_u64();
            request_tracker().track(&self.id, self.version, GET_NODE_DATA_MSG, NODE_DATA_MSG, id);
            return send(&*self.rw, GET_NODE_DATA_MSG, &Packet66 { request_id: id, packet: GetNodeDataPacket(hashes) }).await;
        }
        send(&*self.rw, GET_NODE_DATA_MSG, &GetNodeDataPacket(hashes)).await
    }

    /// Go `RequestReceipts`: fetches a batch of transaction receipts from a remote node.
    pub async fn request_receipts(&self, hashes: Vec<Hash>) -> Result<()> {
        quorum_log::debug!("Fetching batch of receipts", "count" => hashes.len());
        if self.version >= ETH66 {
            let id = rand_u64();
            request_tracker().track(&self.id, self.version, GET_RECEIPTS_MSG, RECEIPTS_MSG, id);
            return send(&*self.rw, GET_RECEIPTS_MSG, &Packet66 { request_id: id, packet: GetReceiptsPacket(hashes) }).await;
        }
        send(&*self.rw, GET_RECEIPTS_MSG, &GetReceiptsPacket(hashes)).await
    }

    /// Go `RequestTxs`: fetches a batch of transactions from a remote node.
    pub async fn request_txs(&self, hashes: Vec<Hash>) -> Result<()> {
        quorum_log::debug!("Fetching batch of transactions", "count" => hashes.len());
        if self.version >= ETH66 {
            let id = rand_u64();
            request_tracker().track(&self.id, self.version, GET_POOLED_TRANSACTIONS_MSG, POOLED_TRANSACTIONS_MSG, id);
            return send(&*self.rw, GET_POOLED_TRANSACTIONS_MSG, &Packet66 { request_id: id, packet: GetPooledTransactionsPacket(hashes) }).await;
        }
        send(&*self.rw, GET_POOLED_TRANSACTIONS_MSG, &GetPooledTransactionsPacket(hashes)).await
    }

    // Quorum

    /// Go `SendConsensus`: sends consensus subprotocol messages from an "eth" peer, e.g.
    /// "istanbul/100" subprotocol messages. A peer without a consensus protocol ignores them.
    pub async fn send_consensus<T: quorum_rlp::Encodable + ?Sized>(&self, msgcode: u64, data: &T) -> Result<()> {
        let rw = self.consensus_rw.lock().unwrap().clone();
        match rw {
            None => Ok(()),
            Some(rw) => send(&*rw, msgcode, data).await,
        }
    }

    /// Go `SendQBFTConsensus`: like `send_consensus` without encoding the payload.
    pub async fn send_qbft_consensus(&self, msgcode: u64, payload: &[u8]) -> Result<()> {
        let rw = self.consensus_rw.lock().unwrap().clone();
        match rw {
            None => Ok(()),
            Some(rw) => send_with_no_encoding(&*rw, msgcode, payload).await,
        }
    }

    /// Go `AddConsensusProtoRW`.
    pub fn add_consensus_proto_rw(&self, rw: Arc<dyn MsgReadWriter>) {
        *self.consensus_rw.lock().unwrap() = Some(rw);
    }
}

/// A borrowed list of headers encoded as `BlockHeadersPacket` without cloning them.
pub struct HeaderRefs<'a>(pub &'a [Arc<Header>]);

impl quorum_rlp::Encodable for HeaderRefs<'_> {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        quorum_rlp::encode_list(out, |o| self.0.iter().for_each(|h| h.rlp_append(o)))
    }
}

fn rand_u64() -> u64 {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("random id");
    u64::from_be_bytes(b)
}

impl TxPool for quorum_core::tx_pool::TxPool {
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>> {
        quorum_core::tx_pool::TxPool::get(self, hash)
    }
}
