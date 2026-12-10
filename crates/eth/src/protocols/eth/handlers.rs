//! Port of `eth/protocols/eth/handlers.go`: the handlers of the individual `eth` messages.

use super::handler::*;
use super::peer::Peer;
use super::protocol::*;
use super::tracker::request_tracker;
use quorum_common::{Hash, EMPTY_ROOT_HASH};
use quorum_p2p::message::Msg;
use quorum_p2p::peer_error::{Error, Result};
use quorum_rlp::Decodable;
use quorum_trie::StackTrie;
use quorum_types::{calc_uncle_hash, derive_sha, Header};
use std::sync::Arc;

type B = Arc<dyn Backend>;

/// Decodes a message, with Go's `fmt.Errorf("%w: message %v: %v", errDecode, msg, err)`.
fn dec<T: Decodable>(msg: &Msg) -> Result<T> {
    // Go `msg.Decode`: a stream decode, which tolerates bytes after the first value
    msg.decode::<T>().map_err(|e| Error::msg(format!("{ERR_DECODE}: message {msg}: {e}")))
}

/// Go `handleGetBlockHeaders`: handles a block header query, collects the requested headers
/// and replies.
pub async fn handle_get_block_headers(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Decode the complex header query
    let query: GetBlockHeadersPacket = dec(msg)?;
    let response = answer_get_block_headers_query(backend, query, peer);
    peer.send_block_headers(&response).await
}

/// Go `handleGetBlockHeaders66`: the eth/66 version of `handle_get_block_headers`.
pub async fn handle_get_block_headers66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let query: Packet66<GetBlockHeadersPacket> = dec(msg)?;
    let response = answer_get_block_headers_query(backend, query.packet, peer);
    peer.reply_block_headers(query.request_id, &response).await
}

/// Go `answerGetBlockHeadersQuery`.
pub fn answer_get_block_headers_query(backend: &B, mut query: GetBlockHeadersPacket, peer: &Peer) -> Vec<Arc<Header>> {
    let chain = backend.chain();
    let hash_mode = !is_zero(&query.origin.hash);
    let mut first = true;
    let mut max_non_canonical = 100u64;

    // Gather headers until the fetch or network limits is reached
    let mut bytes = 0usize;
    let mut headers: Vec<Arc<Header>> = Vec::new();
    let mut unknown = false;
    let mut lookups = 0usize;
    while !unknown && (headers.len() as i64) < (query.amount as i64) && bytes < SOFT_RESPONSE_LIMIT && headers.len() < MAX_HEADERS_SERVE && lookups < 2 * MAX_HEADERS_SERVE {
        lookups += 1;
        // Retrieve the next header satisfying the query
        let origin = if hash_mode {
            if first {
                first = false;
                let o = chain.get_header_by_hash(&query.origin.hash);
                if let Some(o) = &o {
                    query.origin.number = header_number(&o);
                }
                o
            } else {
                chain.get_header(&query.origin.hash, query.origin.number)
            }
        } else {
            chain.get_header_by_number(query.origin.number)
        };
        let Some(origin) = origin else { break };
        let origin_number = header_number(&origin);
        headers.push(origin);
        bytes += EST_HEADER_SIZE;

        // Advance to the next header of the query
        if hash_mode && query.reverse {
            // Hash based traversal towards the genesis block
            let ancestor = query.skip.wrapping_add(1);
            if ancestor == 0 {
                unknown = true;
            } else {
                let (h, n) = chain.get_ancestor(&query.origin.hash, query.origin.number, ancestor, &mut max_non_canonical);
                query.origin.hash = h;
                query.origin.number = n;
                unknown = is_zero(&query.origin.hash);
            }
        } else if hash_mode && !query.reverse {
            // Hash based traversal towards the leaf block
            let current = origin_number;
            let next = current.wrapping_add(query.skip).wrapping_add(1);
            if next <= current {
                let infos = serde_json::to_string_pretty(&peer.peer.info()).unwrap_or_default();
                quorum_log::warn!("GetBlockHeaders skip overflow attack", "current" => current, "skip" => query.skip, "next" => next, "attacker" => infos);
                unknown = true;
            } else if let Some(header) = chain.get_header_by_number(next) {
                let next_hash = header.hash();
                let (exp_old_hash, _) = chain.get_ancestor(&next_hash, next, query.skip.wrapping_add(1), &mut max_non_canonical);
                if exp_old_hash == query.origin.hash {
                    query.origin.hash = next_hash;
                    query.origin.number = next;
                } else {
                    unknown = true;
                }
            } else {
                unknown = true;
            }
        } else if query.reverse {
            // Number based traversal towards the genesis block
            if query.origin.number >= query.skip.wrapping_add(1) {
                query.origin.number -= query.skip.wrapping_add(1);
            } else {
                unknown = true;
            }
        } else {
            // Number based traversal towards the leaf block
            query.origin.number = query.origin.number.wrapping_add(query.skip).wrapping_add(1);
        }
    }
    headers
}

pub async fn handle_get_block_bodies(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Decode the block body retrieval message
    let query: GetBlockBodiesPacket = dec(msg)?;
    let response = answer_get_block_bodies_query(backend, &query.0);
    peer.send_block_bodies_rlp(response).await
}

pub async fn handle_get_block_bodies66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let query: Packet66<GetBlockBodiesPacket> = dec(msg)?;
    let response = answer_get_block_bodies_query(backend, &query.packet.0);
    peer.reply_block_bodies_rlp(query.request_id, response).await
}

/// Go `answerGetBlockBodiesQuery`.
pub fn answer_get_block_bodies_query(backend: &B, query: &[Hash]) -> Vec<Vec<u8>> {
    // Gather blocks until the fetch or network limits is reached
    let chain = backend.chain();
    let mut bytes = 0usize;
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    for (lookups, hash) in query.iter().enumerate() {
        if bytes >= SOFT_RESPONSE_LIMIT || bodies.len() >= MAX_BODIES_SERVE || lookups >= 2 * MAX_BODIES_SERVE {
            break;
        }
        if let Some(data) = chain.get_body_rlp(hash) {
            if !data.is_empty() {
                bytes += data.len();
                bodies.push((*data).clone());
            }
        }
    }
    bodies
}

pub async fn handle_get_node_data(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Decode the trie node data retrieval message
    let query: GetNodeDataPacket = dec(msg)?;
    let response = answer_get_node_data_query(backend, &query.0);
    peer.send_node_data(response).await
}

pub async fn handle_get_node_data66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let query: Packet66<GetNodeDataPacket> = dec(msg)?;
    let response = answer_get_node_data_query(backend, &query.packet.0);
    peer.reply_node_data(query.request_id, response).await
}

/// Go `answerGetNodeDataQuery`.
pub fn answer_get_node_data_query(backend: &B, query: &[Hash]) -> Vec<Vec<u8>> {
    // Gather state data until the fetch or network limits is reached
    let chain = backend.chain();
    let bloom = backend.state_bloom();
    let mut bytes = 0usize;
    let mut nodes: Vec<Vec<u8>> = Vec::new();
    for (lookups, hash) in query.iter().enumerate() {
        if bytes >= SOFT_RESPONSE_LIMIT || nodes.len() >= MAX_NODE_DATA_SERVE || lookups >= 2 * MAX_NODE_DATA_SERVE {
            break;
        }
        // Retrieve the requested state entry
        if let Some(bloom) = &bloom {
            if !bloom.contains(&hash.0) {
                // Only lookup the trie node if there's chance that we actually have it
                continue;
            }
        }
        let mut entry = chain.trie_node(hash);
        if entry.as_ref().map(|e| e.is_empty()).unwrap_or(true) {
            // Read the contract code with prefix only to save unnecessary lookups.
            entry = chain.contract_code_with_prefix(hash).map(|c| (*c).clone());
        }
        if let Ok(entry) = entry {
            if !entry.is_empty() {
                bytes += entry.len();
                nodes.push(entry);
            }
        }
    }
    nodes
}

pub async fn handle_get_receipts(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Decode the block receipts retrieval message
    let query: GetReceiptsPacket = dec(msg)?;
    let response = answer_get_receipts_query(backend, &query.0);
    peer.send_receipts_rlp(response).await
}

pub async fn handle_get_receipts66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let query: Packet66<GetReceiptsPacket> = dec(msg)?;
    let response = answer_get_receipts_query(backend, &query.packet.0);
    peer.reply_receipts_rlp(query.request_id, response).await
}

/// Go `answerGetReceiptsQuery`.
pub fn answer_get_receipts_query(backend: &B, query: &[Hash]) -> Vec<Vec<u8>> {
    // Gather state data until the fetch or network limits is reached
    let chain = backend.chain();
    let mut bytes = 0usize;
    let mut receipts: Vec<Vec<u8>> = Vec::new();
    for (lookups, hash) in query.iter().enumerate() {
        if bytes >= SOFT_RESPONSE_LIMIT || receipts.len() >= MAX_RECEIPTS_SERVE || lookups >= 2 * MAX_RECEIPTS_SERVE {
            break;
        }
        // Retrieve the requested block's receipts
        let results = chain.get_receipts_by_hash(hash);
        if results.is_none() {
            match chain.get_header_by_hash(hash) {
                Some(h) if h.receipt_hash == EMPTY_ROOT_HASH => {}
                _ => continue,
            }
        }
        // If known, encode and queue for response packet
        let mut encoded = Vec::new();
        match &results {
            Some(r) => quorum_rlp::encode_slice(&mut encoded, r),
            None => quorum_rlp::encode_slice::<quorum_types::Receipt>(&mut encoded, &[]),
        }
        bytes += encoded.len();
        receipts.push(encoded);
    }
    receipts
}

pub async fn handle_new_block_hashes(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // A batch of new block announcements just arrived
    let ann: NewBlockHashesPacket = dec(msg)?;
    // Mark the hashes as present at the remote node
    for block in &ann.0 {
        peer.mark_block(block.hash);
    }
    // Deliver them all to the backend for queuing
    backend.handle(peer.clone(), Packet::NewBlockHashes(ann)).await
}

pub async fn handle_new_block(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Retrieve and decode the propagated block
    let mut ann: NewBlockPacket = dec(msg)?;
    ann.sanity_check().map_err(Error::msg)?;
    let hash = calc_uncle_hash(ann.block.uncles());
    if hash != ann.block.uncle_hash() {
        quorum_log::warn!("Propagated block has invalid uncles", "have" => format!("{hash:x}"), "exp" => format!("{:x}", ann.block.uncle_hash()));
        return Ok(()); // TODO(karalabe): return error eventually, but wait a few releases
    }
    let hash = derive_sha(ann.block.transactions(), &mut StackTrie::new(None));
    if hash != ann.block.tx_hash() {
        quorum_log::warn!("Propagated block has invalid body", "have" => format!("{hash:x}"), "exp" => format!("{:x}", ann.block.tx_hash()));
        return Ok(()); // TODO(karalabe): return error eventually, but wait a few releases
    }
    // Go: `ann.Block.ReceivedAt = msg.Time()`
    ann.block.received_at = msg.received_at.map(|t| std::time::SystemTime::now() - t.elapsed()).or_else(|| Some(std::time::SystemTime::now()));
    ann.block.received_from = Some(peer.clone());

    // Mark the peer as owning the block
    peer.mark_block(ann.block.hash());

    backend.handle(peer.clone(), Packet::NewBlock(Arc::new(ann))).await
}

pub async fn handle_block_headers(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // A batch of headers arrived to one of our previous requests
    let res: BlockHeadersPacket = dec(msg)?;
    backend.handle(peer.clone(), Packet::BlockHeaders(res)).await
}

pub async fn handle_block_headers66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let res: Packet66<BlockHeadersPacket> = dec(msg)?;
    request_tracker().fulfil(peer.id(), peer.version(), BLOCK_HEADERS_MSG, res.request_id);
    backend.handle(peer.clone(), Packet::BlockHeaders(res.packet)).await
}

pub async fn handle_block_bodies(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // A batch of block bodies arrived to one of our previous requests
    let res: BlockBodiesPacket = dec(msg)?;
    backend.handle(peer.clone(), Packet::BlockBodies(res)).await
}

pub async fn handle_block_bodies66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let res: Packet66<BlockBodiesPacket> = dec(msg)?;
    request_tracker().fulfil(peer.id(), peer.version(), BLOCK_BODIES_MSG, res.request_id);
    backend.handle(peer.clone(), Packet::BlockBodies(res.packet)).await
}

pub async fn handle_node_data(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // A batch of node state data arrived to one of our previous requests
    let res: NodeDataPacket = dec(msg)?;
    backend.handle(peer.clone(), Packet::NodeData(res)).await
}

pub async fn handle_node_data66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let res: Packet66<NodeDataPacket> = dec(msg)?;
    request_tracker().fulfil(peer.id(), peer.version(), NODE_DATA_MSG, res.request_id);
    backend.handle(peer.clone(), Packet::NodeData(res.packet)).await
}

pub async fn handle_receipts(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // A batch of receipts arrived to one of our previous requests
    let res: ReceiptsPacket = dec(msg)?;
    backend.handle(peer.clone(), Packet::Receipts(res)).await
}

pub async fn handle_receipts66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let res: Packet66<ReceiptsPacket> = dec(msg)?;
    request_tracker().fulfil(peer.id(), peer.version(), RECEIPTS_MSG, res.request_id);
    backend.handle(peer.clone(), Packet::Receipts(res.packet)).await
}

pub async fn handle_new_pooled_transaction_hashes(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // New transaction announcement arrived, make sure we have a valid and fresh chain to
    // handle them
    if !backend.accept_txs() {
        return Ok(());
    }
    let ann: NewPooledTransactionHashesPacket = dec(msg)?;
    // Schedule all the unknown hashes for retrieval
    for hash in &ann.0 {
        peer.mark_transaction(*hash);
    }
    backend.handle(peer.clone(), Packet::NewPooledTransactionHashes(ann)).await
}

pub async fn handle_get_pooled_transactions(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Decode the pooled transactions retrieval message
    let query: GetPooledTransactionsPacket = dec(msg)?;
    let (hashes, txs) = answer_get_pooled_transactions(backend, &query.0);
    peer.send_pooled_transactions_rlp(&hashes, txs).await
}

pub async fn handle_get_pooled_transactions66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    let query: Packet66<GetPooledTransactionsPacket> = dec(msg)?;
    let (hashes, txs) = answer_get_pooled_transactions(backend, &query.packet.0);
    peer.reply_pooled_transactions_rlp(query.request_id, &hashes, txs).await
}

/// Go `answerGetPooledTransactions`.
pub fn answer_get_pooled_transactions(backend: &B, query: &[Hash]) -> (Vec<Hash>, Vec<Vec<u8>>) {
    // Gather transactions until the fetch or network limits is reached
    let pool = backend.tx_pool();
    let mut bytes = 0usize;
    let mut hashes = Vec::new();
    let mut txs = Vec::new();
    for hash in query {
        if bytes >= SOFT_RESPONSE_LIMIT {
            break;
        }
        // Retrieve the requested transaction, skipping if unknown to us
        let Some(tx) = pool.get(hash) else { continue };
        // If known, encode and queue for response packet
        let encoded = quorum_rlp::encode(&*tx);
        bytes += encoded.len();
        hashes.push(*hash);
        txs.push(encoded);
    }
    (hashes, txs)
}

pub async fn handle_transactions(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Transactions arrived, make sure we have a valid and fresh chain to handle them
    if !backend.accept_txs() {
        return Ok(());
    }
    // Transactions can be processed, parse all of them and deliver to the pool
    let txs: TransactionsPacket = dec(msg)?;
    for tx in &txs.0 {
        // Validate and mark the remote transaction
        peer.mark_transaction(tx.hash());
    }
    backend.handle(peer.clone(), Packet::Transactions(txs)).await
}

pub async fn handle_pooled_transactions(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Transactions arrived, make sure we have a valid and fresh chain to handle them
    if !backend.accept_txs() {
        return Ok(());
    }
    // Transactions can be processed, parse all of them and deliver to the pool
    let txs: PooledTransactionsPacket = dec(msg)?;
    for tx in &txs.0 {
        peer.mark_transaction(tx.hash());
    }
    backend.handle(peer.clone(), Packet::PooledTransactions(txs)).await
}

pub async fn handle_pooled_transactions66(backend: &B, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Transactions arrived, make sure we have a valid and fresh chain to handle them
    if !backend.accept_txs() {
        return Ok(());
    }
    // Transactions can be processed, parse all of them and deliver to the pool
    let txs: Packet66<PooledTransactionsPacket> = dec(msg)?;
    for tx in &txs.packet.0 {
        peer.mark_transaction(tx.hash());
    }
    request_tracker().fulfil(peer.id(), peer.version(), POOLED_TRANSACTIONS_MSG, txs.request_id);
    backend.handle(peer.clone(), Packet::PooledTransactions(txs.packet)).await
}
