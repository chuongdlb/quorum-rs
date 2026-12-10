//! Port of `eth/protocols/qlight/handler.go`, `handlers.go`, `handler_client.go` and
//! `handler_server.go`: the backend interface, the protocol definitions of the qlight client and
//! server, and their inbound message loops.
//!
//! Both loops accept a closed set of message codes; any other code (also an `eth` message that the
//! role does not serve, e.g. `GetPooledTransactions` or `GetReceipts`) is an error that tears the
//! connection down, as in Go.

use super::peer::Peer;
use super::protocol::*;
use crate::protocols::eth::discovery::current_enr_entry;
use crate::protocols::eth::{self as ethp, handle_eth65, node_info, Backend as EthBackend, BlockBodiesPacket, GetBlockBodiesPacket, NewBlockPacket, Packet, TransactionsPacket, BLOCK_BODIES_MSG, BLOCK_HEADERS_MSG, GET_BLOCK_BODIES_MSG, GET_BLOCK_HEADERS_MSG, NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, NEW_POOLED_TRANSACTION_HASHES_MSG, TRANSACTIONS_MSG};
use quorum_p2p::enode::NodeIterator;
use quorum_p2p::message::{Msg, MsgReadWriter};
use quorum_p2p::peer_error::{Error, Result};
use quorum_p2p::protocol::{run_fn, Protocol};
use quorum_p2p::util::BoxFuture;
use quorum_rlp::Decodable;
use quorum_trie::StackTrie;
use quorum_types::{calc_uncle_hash, derive_sha};
use std::sync::Arc;

/// Go `Handler`: a callback to invoke from an outside runner after the boilerplate exchanges have
/// passed.
pub type Handler = Arc<dyn Fn(Arc<Peer>) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// The packets that the qlight loops hand to [`Backend::q_handle`] (Go: `eth.Packet`, which
/// `BlockPrivateDataPacket` also implements).
pub enum QPacket {
    Eth(Packet),
    BlockPrivateData(BlockPrivateDataPacket),
}

impl QPacket {
    /// Go `Name`.
    pub fn name(&self) -> &'static str {
        match self {
            QPacket::Eth(p) => p.name(),
            QPacket::BlockPrivateData(p) => p.name(),
        }
    }
}

/// Go `Backend`: the `eth.Backend` plus the qlight peer runner and packet callback.
pub trait Backend: Send + Sync + 'static {
    /// The embedded `eth.Backend`: chain, state bloom, transaction pool, accept-txs flag, peer
    /// info and the `eth` packet handler.
    fn eth(&self) -> Arc<dyn EthBackend>;

    /// Go `RunQPeer`: invoked when a peer joins on the `qlight` protocol. The handler should do
    /// any peer maintenance work, handshakes and validations. If all is passed, control should be
    /// given back to the `handler` to process the inbound messages going forward.
    fn run_q_peer(&self, peer: Arc<Peer>, handler: Handler) -> BoxFuture<'_, Result<()>>;

    /// Go `QHandle`: a callback to be invoked when a data packet is received from the remote
    /// peer. Only packets not consumed by the protocol handler will be forwarded to the backend.
    fn q_handle(&self, peer: Arc<Peer>, packet: QPacket) -> BoxFuture<'_, Result<()>>;
}

/// Decodes a message, with Go's `fmt.Errorf("%w: message %v: %v", errDecode, msg, err)`.
fn dec<T: Decodable>(msg: &Msg) -> Result<T> {
    msg.decode::<T>().map_err(|e| Error::msg(format!("{ERR_DECODE}: message {msg}: {e}")))
}

fn make_protocol(backend: Arc<dyn Backend>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>, server: bool) -> Vec<Protocol> {
    let b = backend.clone();
    let run = run_fn(move |p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>| {
        let backend = b.clone();
        async move {
            let version = QLIGHT65;
            let (peer, eth_peer) = if server {
                let eth_peer = ethp::Peer::new_with_tx_broadcast(version, p.clone(), rw.clone(), backend.eth().tx_pool());
                (Peer::new_with_block_broadcast(version, p, rw, eth_peer.clone()), eth_peer)
            } else {
                let (eth_peer, _queues) = ethp::Peer::new_no_broadcast(version, p.clone(), rw.clone(), backend.eth().tx_pool());
                (Peer::new(version, p, rw, eth_peer.clone()).0, eth_peer)
            };
            let handler_backend = backend.clone();
            let handler: Handler = Arc::new(move |peer| {
                let backend = handler_backend.clone();
                Box::pin(async move {
                    if server {
                        handle_server(&backend, peer).await
                    } else {
                        handle_client(&backend, peer).await
                    }
                })
            });
            let r = backend.run_q_peer(peer.clone(), handler).await;
            peer.close();
            eth_peer.close();
            r
        }
    });
    let mut proto = Protocol::new(PROTOCOL_NAME, QLIGHT65 as u64, QLIGHT_PROTOCOL_LENGTH, run);
    let b = backend.clone();
    proto.node_info = Some(Arc::new(move || node_info(&b.eth().chain(), network)));
    let b = backend.clone();
    proto.peer_info = Some(Arc::new(move |id| b.eth().peer_info(id)));
    proto.attributes = vec![Arc::new(current_enr_entry(&backend.eth().chain()))];
    proto.dial_candidates = dnsdisc;
    vec![proto]
}

/// Go `MakeProtocolsClient`: constructs the P2P protocol definitions for the `qlight` client.
pub fn make_protocols_client(backend: Arc<dyn Backend>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>) -> Vec<Protocol> {
    make_protocol(backend, network, dnsdisc, false)
}

/// Go `MakeProtocolsServer`: constructs the P2P protocol definitions for the `qlight` server.
pub fn make_protocols_server(backend: Arc<dyn Backend>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>) -> Vec<Protocol> {
    make_protocol(backend, network, dnsdisc, true)
}

/// Go `HandleClient`: invoked whenever a `qlight` connection is made that successfully passes the
/// protocol handshake. This method will keep processing messages until the connection is torn
/// down.
pub async fn handle_client(backend: &Arc<dyn Backend>, peer: Arc<Peer>) -> Result<()> {
    loop {
        handle_message_client(backend, &peer).await?;
    }
}

/// Go `HandleServer`.
pub async fn handle_server(backend: &Arc<dyn Backend>, peer: Arc<Peer>) -> Result<()> {
    loop {
        handle_message_server(backend, &peer).await?;
    }
}

fn invalid_code(code: u64) -> Error {
    Error::msg(format!("{ERR_INVALID_MSG_CODE}: {code}"))
}

/// Go `handleMessageClient`: invoked whenever an inbound message is received from a remote peer.
/// The remote connection is torn down upon returning any error.
async fn handle_message_client(backend: &Arc<dyn Backend>, peer: &Arc<Peer>) -> Result<()> {
    // Read the next message from the remote peer, and ensure it's fully consumed
    let msg = peer.rw.read_msg().await?;
    if msg.size > MAX_MESSAGE_SIZE {
        return Err(Error::msg(format!("{ERR_MSG_TOO_LARGE}: {} > {}", msg.size, MAX_MESSAGE_SIZE)));
    }
    let _ = msg.discard();
    quorum_log::debug!("QLight client message received", "peer" => crate::handler::short_id(peer.id()), "msg" => msg.code);

    let ethb = backend.eth();
    match msg.code {
        BLOCK_HEADERS_MSG | NEW_BLOCK_HASHES_MSG | NEW_POOLED_TRANSACTION_HASHES_MSG => {
            // the eth/65 handler table entry
            let code = msg.code;
            if let Some(r) = handle_eth65(&ethb, &peer.eth_peer, msg).await {
                return r;
            }
            return Err(invalid_code(code));
        }
        TRANSACTIONS_MSG => return client_handle_transactions(backend, &msg, peer).await,
        BLOCK_BODIES_MSG => {
            let res: BlockBodiesPacket = dec(&msg)?;
            return backend.q_handle(peer.clone(), QPacket::Eth(Packet::BlockBodies(res))).await;
        }
        QLIGHT_NEW_BLOCK_PRIVATE_DATA_MSG => {
            quorum_log::debug!("QLight Received block private data message", "peer" => crate::handler::short_id(peer.id()), "msg" => msg.code);
            let res: BlockPrivateDataPacket = dec(&msg)?;
            return backend.q_handle(peer.clone(), QPacket::BlockPrivateData(res)).await;
        }
        NEW_BLOCK_MSG => return client_handle_new_block(backend, &msg, peer).await,
        _ => {}
    }
    quorum_log::debug!("QLight Unable to find handler for received message", "peer" => crate::handler::short_id(peer.id()), "msg" => msg.code);
    Err(invalid_code(msg.code))
}

/// Go `qlightClientHandleNewBlock`.
async fn client_handle_new_block(backend: &Arc<dyn Backend>, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Retrieve and decode the propagated block
    let mut ann: NewBlockPacket = dec(msg)?;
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
    // Go: `ann.Block.SanityCheck()` and the total difficulty bound
    ann.sanity_check().map_err(Error::msg)?;
    ann.block.received_at = msg.received_at.map(|t| std::time::SystemTime::now() - t.elapsed()).or_else(|| Some(std::time::SystemTime::now()));
    ann.block.received_from = Some(peer.eth_peer.clone());

    // Mark the peer as owning the block
    peer.eth_peer.mark_block(ann.block.hash());

    backend.q_handle(peer.clone(), QPacket::Eth(Packet::NewBlock(Arc::new(ann)))).await
}

/// Go `qlightClientHandleTransactions`.
async fn client_handle_transactions(backend: &Arc<dyn Backend>, msg: &Msg, peer: &Arc<Peer>) -> Result<()> {
    // Transactions arrived, make sure we have a valid and fresh chain to handle them
    if !backend.eth().accept_txs() {
        return Ok(());
    }
    // Transactions can be processed, parse all of them and deliver to the pool
    let txs: TransactionsPacket = dec(msg)?;
    for tx in &txs.0 {
        // Validate and mark the remote transaction
        peer.eth_peer.mark_transaction(tx.hash());
    }
    backend.q_handle(peer.clone(), QPacket::Eth(Packet::Transactions(txs))).await
}

/// Go `handleMessageServer`.
async fn handle_message_server(backend: &Arc<dyn Backend>, peer: &Arc<Peer>) -> Result<()> {
    // Read the next message from the remote peer, and ensure it's fully consumed
    let msg = peer.rw.read_msg().await?;
    if msg.size > MAX_MESSAGE_SIZE {
        return Err(Error::msg(format!("{ERR_MSG_TOO_LARGE}: {} > {}", msg.size, MAX_MESSAGE_SIZE)));
    }
    let _ = msg.discard();
    quorum_log::debug!("QLight client message received", "peer" => crate::handler::short_id(peer.id()), "msg" => msg.code);

    match msg.code {
        BLOCK_HEADERS_MSG => {
            quorum_log::debug!("QLight Block Headers message received. Ignoring.", "peer" => crate::handler::short_id(peer.id()));
            return Ok(());
        }
        TRANSACTIONS_MSG => {
            quorum_log::debug!("QLight Transactions message received. Ignoring.", "peer" => crate::handler::short_id(peer.id()));
            return Ok(());
        }
        QLIGHT_TOKEN_UPDATE_MSG => {
            quorum_log::debug!("QLight Token update received.", "peer" => crate::handler::short_id(peer.id()));
            let res: QLightTokenUpdateData = dec(&msg)?;
            peer.set_qlight_token(res.token);
            return Ok(());
        }
        GET_BLOCK_HEADERS_MSG => {
            let ethb = backend.eth();
            let code = msg.code;
            if let Some(r) = handle_eth65(&ethb, &peer.eth_peer, msg).await {
                return r;
            }
            return Err(invalid_code(code));
        }
        GET_BLOCK_BODIES_MSG => {
            let res: GetBlockBodiesPacket = dec(&msg)?;
            return backend.q_handle(peer.clone(), QPacket::Eth(Packet::GetBlockBodies(res))).await;
        }
        NEW_BLOCK_HASHES_MSG => {
            quorum_log::debug!("QLight New Block Hashes message received. Ignoring.", "peer" => crate::handler::short_id(peer.id()));
            return Ok(());
        }
        _ => {}
    }
    quorum_log::debug!("QLight Unable to find handler for received message", "peer" => crate::handler::short_id(peer.id()), "msg" => msg.code);
    Err(invalid_code(msg.code))
}
