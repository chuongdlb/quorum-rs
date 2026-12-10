//! Port of `eth/protocols/eth/handler.go`: the backend interface, the protocol definitions and
//! the inbound message loop.

use super::discovery::current_enr_entry;
use super::handlers;
use super::peer::{Peer, TxPool};
use super::protocol::*;
use quorum_common::{Hash, U256};
use quorum_core::blockchain::BlockChain;
use quorum_p2p::enode::{NodeIterator, ID};
use quorum_p2p::message::{Msg, MsgReadWriter};
use quorum_p2p::peer_error::{Error, Result};
use quorum_p2p::protocol::{run_fn, Protocol};
use quorum_p2p::util::BoxFuture;
use serde_json::json;
use std::sync::Arc;

/// The target maximum size of replies to data retrievals.
pub const SOFT_RESPONSE_LIMIT: usize = 2 * 1024 * 1024;

/// The approximate size of an RLP encoded block header.
pub const EST_HEADER_SIZE: usize = 500;

/// The maximum number of block headers to serve. This number is there to limit the number of
/// disk lookups.
pub const MAX_HEADERS_SERVE: usize = 1024;

/// The maximum number of block bodies to serve. This number is mostly there to limit the
/// number of disk lookups. With 24KB block sizes nowadays, the practical limit will always be
/// `SOFT_RESPONSE_LIMIT`.
pub const MAX_BODIES_SERVE: usize = 1024;

/// The maximum number of state trie nodes to serve. This number is there to limit the number
/// of disk lookups.
pub const MAX_NODE_DATA_SERVE: usize = 1024;

/// The maximum number of block receipts to serve. This number is mostly there to limit the
/// number of disk lookups. With block containing 200+ transactions nowadays, the practical
/// limit will always be `SOFT_RESPONSE_LIMIT`.
pub const MAX_RECEIPTS_SERVE: usize = 1024;

/// Go `Handler`: a callback to invoke from an outside runner after the boilerplate exchanges
/// have passed.
pub type Handler = Arc<dyn Fn(Arc<Peer>) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// The bloom filter - if any - for state trie nodes (Go `*trie.SyncBloom`).
pub trait StateBloom: Send + Sync {
    fn contains(&self, hash: &[u8]) -> bool;
}

impl StateBloom for quorum_trie::SyncBloom {
    fn contains(&self, hash: &[u8]) -> bool {
        quorum_trie::SyncBloom::contains(self, hash)
    }
}

/// Go `Backend`: defines the data retrieval methods to serve remote requests and the callback
/// methods to invoke on remote deliveries.
pub trait Backend: Send + Sync + 'static {
    /// Retrieves the blockchain object to serve data.
    fn chain(&self) -> Arc<BlockChain>;

    /// Retrieves the bloom filter - if any - for state trie nodes.
    fn state_bloom(&self) -> Option<Arc<dyn StateBloom>>;

    /// Retrieves the transaction pool object to serve data.
    fn tx_pool(&self) -> Arc<dyn TxPool>;

    /// Retrieves whether transaction processing is enabled on the node or if inbound
    /// transactions should simply be dropped.
    fn accept_txs(&self) -> bool;

    /// Invoked when a peer joins on the `eth` protocol. The handler should do any peer
    /// maintenance work, handshakes and validations. If all is passed, control should be
    /// given back to the `handler` to process the inbound messages going forward.
    fn run_peer(&self, peer: Arc<Peer>, handler: Handler) -> BoxFuture<'_, Result<()>>;

    /// Retrieves all known `eth` information about a peer.
    fn peer_info(&self, id: ID) -> Option<serde_json::Value>;

    /// A callback to be invoked when a data packet is received from the remote peer. Only
    /// packets not consumed by the protocol handler will be forwarded to the backend.
    fn handle(&self, peer: Arc<Peer>, packet: Packet) -> BoxFuture<'_, Result<()>>;
}

/// Go `MakeProtocols`: constructs the P2P protocol definitions for `eth`.
pub fn make_protocols(backend: Arc<dyn Backend>, network: u64, dnsdisc: Option<Arc<dyn NodeIterator>>) -> Vec<Protocol> {
    PROTOCOL_VERSIONS
        .iter()
        .map(|&version| {
            let b = backend.clone();
            let run = run_fn(move |p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>| {
                let backend = b.clone();
                async move {
                    let peer = Peer::new(version, p, rw, backend.tx_pool());
                    let handler_backend = backend.clone();
                    let handler: Handler = Arc::new(move |peer| {
                        let backend = handler_backend.clone();
                        Box::pin(async move { handle(&backend, peer).await })
                    });
                    let r = backend.run_peer(peer.clone(), handler).await;
                    peer.close();
                    r
                }
            });
            let mut proto = Protocol::new(PROTOCOL_NAME, version as u64, protocol_length(version), run);
            let b = backend.clone();
            proto.node_info = Some(Arc::new(move || node_info(&b.chain(), network)));
            let b = backend.clone();
            proto.peer_info = Some(Arc::new(move |id| b.peer_info(id)));
            proto.attributes = vec![Arc::new(current_enr_entry(&backend.chain()))];
            proto.dial_candidates = dnsdisc.clone();
            proto
        })
        .collect()
}

/// Go `nodeInfo`: retrieves some `eth` protocol metadata about the running host node (the
/// `NodeInfo` JSON object).
pub fn node_info(chain: &BlockChain, network: u64) -> serde_json::Value {
    let head = chain.current_block();
    let td: U256 = chain.get_td(&head.hash(), head.number_u64()).unwrap_or_default();
    json!({
        "network": network,
        "difficulty": crate::peerset::big_json(&td),
        "genesis": format!("{:#x}", chain.genesis().hash()),
        "config": serde_json::to_value(&**chain.config()).unwrap_or(serde_json::Value::Null),
        "head": format!("{:#x}", head.hash()),
    })
}

/// Go `Handle`: invoked whenever an `eth` connection is made that successfully passes the
/// protocol handshake. This method will keep processing messages until the connection is torn
/// down.
pub async fn handle(backend: &Arc<dyn Backend>, peer: Arc<Peer>) -> Result<()> {
    loop {
        if let Err(e) = handle_message(backend, &peer).await {
            quorum_log::debug!("Message handling failed in `eth`", "err" => e.to_string());
            return Err(e);
        }
    }
}

/// Go `handleMessage`: invoked whenever an inbound message is received from a remote peer.
/// The remote connection is torn down upon returning any error.
async fn handle_message(backend: &Arc<dyn Backend>, peer: &Arc<Peer>) -> Result<()> {
    // Read the next message from the remote peer, and ensure it's fully consumed
    let msg = peer.rw.read_msg().await?;
    if msg.size > MAX_MESSAGE_SIZE {
        return Err(Error::msg(format!("{ERR_MSG_TOO_LARGE}: {} > {}", msg.size, MAX_MESSAGE_SIZE)));
    }
    let _ = msg.discard();

    // Track the amount of time it takes to serve the request and run the handler
    let start = quorum_metrics::enabled().then(std::time::Instant::now);
    let code = msg.code;
    let r = dispatch(backend, peer, msg, peer.version() >= ETH66).await;
    if let Some(start) = start {
        let name = format!("p2p/handle/{}/{}/{:#04x}", PROTOCOL_NAME, peer.version(), code);
        quorum_p2p::metrics::histogram(&name).update(start.elapsed().as_micros() as i64);
    }
    r
}

/// Go `ETH_65_FULL_SYNC[msg.Code]`: the handler table of the legacy (`eth/65` style, no request
/// ids) messages that Quorum's legacy sub-protocols (istanbul/64, istanbul/99) fall through to.
/// `None` when the table has no handler for the message code.
pub async fn handle_eth65(backend: &Arc<dyn Backend>, peer: &Arc<Peer>, msg: Msg) -> Option<Result<()>> {
    match msg.code {
        GET_BLOCK_HEADERS_MSG | BLOCK_HEADERS_MSG | GET_BLOCK_BODIES_MSG | BLOCK_BODIES_MSG | GET_NODE_DATA_MSG | NODE_DATA_MSG | GET_RECEIPTS_MSG | RECEIPTS_MSG | NEW_BLOCK_HASHES_MSG | NEW_BLOCK_MSG | TRANSACTIONS_MSG | NEW_POOLED_TRANSACTION_HASHES_MSG | GET_POOLED_TRANSACTIONS_MSG | POOLED_TRANSACTIONS_MSG => Some(dispatch(backend, peer, msg, false).await),
        _ => None,
    }
}

async fn dispatch(backend: &Arc<dyn Backend>, peer: &Arc<Peer>, msg: Msg, eth66: bool) -> Result<()> {
    match (msg.code, eth66) {
        (GET_BLOCK_HEADERS_MSG, false) => handlers::handle_get_block_headers(backend, &msg, peer).await,
        (GET_BLOCK_HEADERS_MSG, true) => handlers::handle_get_block_headers66(backend, &msg, peer).await,
        (BLOCK_HEADERS_MSG, false) => handlers::handle_block_headers(backend, &msg, peer).await,
        (BLOCK_HEADERS_MSG, true) => handlers::handle_block_headers66(backend, &msg, peer).await,
        (GET_BLOCK_BODIES_MSG, false) => handlers::handle_get_block_bodies(backend, &msg, peer).await,
        (GET_BLOCK_BODIES_MSG, true) => handlers::handle_get_block_bodies66(backend, &msg, peer).await,
        (BLOCK_BODIES_MSG, false) => handlers::handle_block_bodies(backend, &msg, peer).await,
        (BLOCK_BODIES_MSG, true) => handlers::handle_block_bodies66(backend, &msg, peer).await,
        (GET_NODE_DATA_MSG, false) => handlers::handle_get_node_data(backend, &msg, peer).await,
        (GET_NODE_DATA_MSG, true) => handlers::handle_get_node_data66(backend, &msg, peer).await,
        (NODE_DATA_MSG, false) => handlers::handle_node_data(backend, &msg, peer).await,
        (NODE_DATA_MSG, true) => handlers::handle_node_data66(backend, &msg, peer).await,
        (GET_RECEIPTS_MSG, false) => handlers::handle_get_receipts(backend, &msg, peer).await,
        (GET_RECEIPTS_MSG, true) => handlers::handle_get_receipts66(backend, &msg, peer).await,
        (RECEIPTS_MSG, false) => handlers::handle_receipts(backend, &msg, peer).await,
        (RECEIPTS_MSG, true) => handlers::handle_receipts66(backend, &msg, peer).await,
        (GET_POOLED_TRANSACTIONS_MSG, false) => handlers::handle_get_pooled_transactions(backend, &msg, peer).await,
        (GET_POOLED_TRANSACTIONS_MSG, true) => handlers::handle_get_pooled_transactions66(backend, &msg, peer).await,
        (POOLED_TRANSACTIONS_MSG, false) => handlers::handle_pooled_transactions(backend, &msg, peer).await,
        (POOLED_TRANSACTIONS_MSG, true) => handlers::handle_pooled_transactions66(backend, &msg, peer).await,
        (NEW_BLOCK_HASHES_MSG, _) => handlers::handle_new_block_hashes(backend, &msg, peer).await,
        (NEW_BLOCK_MSG, _) => handlers::handle_new_block(backend, &msg, peer).await,
        (TRANSACTIONS_MSG, _) => handlers::handle_transactions(backend, &msg, peer).await,
        (NEW_POOLED_TRANSACTION_HASHES_MSG, _) => handlers::handle_new_pooled_transaction_hashes(backend, &msg, peer).await,
        (code, _) => Err(Error::msg(format!("{ERR_INVALID_MSG_CODE}: {code}"))),
    }
}

/// Whether a hash is the zero hash (Go `common.Hash{}` comparisons).
pub(crate) fn is_zero(h: &Hash) -> bool {
    *h == Hash::default()
}
