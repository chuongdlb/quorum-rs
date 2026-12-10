//! Port of `eth/protocols/snap/handler.go`: the backend interface, the protocol definitions
//! and the inbound message loop that serves snapshot data.

use super::discovery::EnrEntry;
use super::peer::Peer;
use super::protocol::*;
use super::tracker::request_tracker;
use quorum_common::{keccak256, Hash};
use quorum_core::blockchain::BlockChain;
use quorum_ethdb::KeyValueWriter;
use quorum_p2p::enode::{Node, NodeIterator, ID};
use quorum_p2p::message::{send, Msg, MsgReadWriter};
use quorum_p2p::peer_error::{Error, Result};
use quorum_p2p::protocol::{run_fn, Protocol};
use quorum_p2p::util::BoxFuture;
use quorum_rlp::Decodable;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The target maximum size of replies to data retrievals.
pub const SOFT_RESPONSE_LIMIT: u64 = 2 * 1024 * 1024;

/// The maximum number of bytecodes to serve. This number is there to limit the number of disk
/// lookups.
pub const MAX_CODE_LOOKUPS: usize = 1024;

/// The ratio by how much a state response can exceed the requested limit in order to try and
/// avoid breaking up contracts into multiple packages and proving them.
pub const STATE_LOOKUP_SLACK: f64 = 0.1;

/// The maximum number of state trie nodes to serve. This number is there to limit the number
/// of disk lookups.
pub const MAX_TRIE_NODE_LOOKUPS: usize = 1024;

/// The maximum time we should spend on looking up trie nodes. If we spend too much time, then
/// it's a fairly high chance of timing out at the remote side, which means all the work is in
/// vain.
pub const MAX_TRIE_NODE_TIME_SPENT: Duration = Duration::from_secs(5);

/// Keccak-256 of the empty byte string (Go `emptyCode`).
fn empty_code() -> Hash {
    keccak256(&[])
}

/// Go `Handler`: a callback to invoke from an outside runner after the boilerplate exchanges
/// have passed.
pub type Handler = Arc<dyn Fn(Arc<Peer>) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Go `Backend`: defines the data retrieval methods to serve remote requests and the callback
/// methods to invoke on remote deliveries.
pub trait Backend: Send + Sync + 'static {
    /// Retrieves the blockchain object to serve data.
    fn chain(&self) -> Arc<BlockChain>;

    /// Invoked when a peer joins on the `snap` protocol.
    fn run_peer(&self, peer: Arc<Peer>, handler: Handler) -> BoxFuture<'_, Result<()>>;

    /// Retrieves all known `snap` information about a peer.
    fn peer_info(&self, id: ID) -> Option<serde_json::Value>;

    /// A callback to be invoked when a data packet is received from the remote peer. Only
    /// packets not consumed by the protocol handler will be forwarded to the backend.
    fn handle(&self, peer: Arc<Peer>, packet: Packet) -> BoxFuture<'_, Result<()>>;
}

/// Go `MakeProtocols`: constructs the P2P protocol definitions for `snap`.
pub fn make_protocols(backend: Arc<dyn Backend>, dnsdisc: Option<Box<dyn NodeIterator>>) -> Vec<Protocol> {
    // Filter the discovery iterator for nodes advertising snap support.
    let dnsdisc: Option<Arc<dyn NodeIterator>> = dnsdisc.map(|it| {
        Arc::new(quorum_p2p::enode::filter(it, |n: &Node| {
            let mut e = EnrEntry::default();
            n.load(&mut e).is_ok()
        })) as Arc<dyn NodeIterator>
    });
    PROTOCOL_VERSIONS
        .iter()
        .map(|&version| {
            let b = backend.clone();
            let run = run_fn(move |p: Arc<quorum_p2p::peer::Peer>, rw: Arc<dyn MsgReadWriter>| {
                let backend = b.clone();
                async move {
                    let handler_backend = backend.clone();
                    let handler: Handler = Arc::new(move |peer| {
                        let backend = handler_backend.clone();
                        Box::pin(async move { handle(&backend, peer).await })
                    });
                    backend.run_peer(Peer::new(version, p, rw), handler).await
                }
            });
            let mut proto = Protocol::new(PROTOCOL_NAME, version as u64, protocol_length(version), run);
            proto.node_info = Some(Arc::new(|| serde_json::json!({})));
            let b = backend.clone();
            proto.peer_info = Some(Arc::new(move |id| b.peer_info(id)));
            proto.attributes = vec![Arc::new(EnrEntry::default())];
            proto.dial_candidates = dnsdisc.clone();
            proto
        })
        .collect()
}

/// Go `handle`: the callback invoked to manage the life cycle of a `snap` peer. When this
/// function terminates, the peer is disconnected.
pub async fn handle(backend: &Arc<dyn Backend>, peer: Arc<Peer>) -> Result<()> {
    loop {
        if let Err(e) = handle_message(backend, &peer).await {
            quorum_log::debug!("Message handling failed in `snap`", "err" => e.to_string());
            return Err(e);
        }
    }
}

fn dec<T: Decodable>(msg: &Msg) -> Result<T> {
    msg.decode::<T>().map_err(|e| Error::msg(format!("{ERR_DECODE}: message {msg}: {e}")))
}

/// Collects proof nodes in insertion order, without duplicates (Go `light.NodeSet`).
#[derive(Default)]
struct NodeSet {
    inner: Mutex<(std::collections::HashMap<Vec<u8>, ()>, Vec<Vec<u8>>)>,
}

impl KeyValueWriter for NodeSet {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        let mut g = self.inner.lock().unwrap();
        if g.0.insert(key.to_vec(), ()).is_none() {
            g.1.push(value.to_vec());
        }
        Ok(())
    }
    fn delete(&self, key: &[u8]) -> quorum_ethdb::Result<()> {
        let mut g = self.inner.lock().unwrap();
        g.0.remove(key);
        Ok(())
    }
}

impl NodeSet {
    /// Go `NodeList`: the nodes in insertion order.
    fn node_list(&self) -> Vec<Vec<u8>> {
        self.inner.lock().unwrap().1.clone()
    }
}

/// Go `handleMessage`: invoked whenever an inbound message is received from a remote peer on
/// the `snap` protocol. The remote connection is torn down upon returning any error.
async fn handle_message(backend: &Arc<dyn Backend>, peer: &Arc<Peer>) -> Result<()> {
    // Read the next message from the remote peer, and ensure it's fully consumed
    let msg = peer.rw.read_msg().await?;
    if msg.size > MAX_MESSAGE_SIZE {
        return Err(Error::msg(format!("{ERR_MSG_TOO_LARGE}: {} > {}", msg.size, MAX_MESSAGE_SIZE)));
    }
    let _ = msg.discard();
    let start = Instant::now();
    // Track the amount of time it takes to serve the request and run the handler
    let code = msg.code;
    let r = dispatch(backend, peer, msg, start).await;
    if quorum_metrics::enabled() {
        let name = format!("p2p/handle/{}/{}/{:#04x}", PROTOCOL_NAME, peer.version(), code);
        quorum_p2p::metrics::histogram(&name).update(start.elapsed().as_micros() as i64);
    }
    r
}

async fn dispatch(backend: &Arc<dyn Backend>, peer: &Arc<Peer>, msg: Msg, start: Instant) -> Result<()> {
    // Handle the message depending on its contents
    match msg.code {
        GET_ACCOUNT_RANGE_MSG => {
            // Decode the account retrieval request
            let mut req: GetAccountRangePacket = dec(&msg)?;
            if req.bytes > SOFT_RESPONSE_LIMIT {
                req.bytes = SOFT_RESPONSE_LIMIT;
            }
            let res = answer_account_range(&backend.chain(), &req);
            send(&*peer.rw, ACCOUNT_RANGE_MSG, &res).await
        }
        ACCOUNT_RANGE_MSG => {
            // A range of accounts arrived to one of our previous requests
            let res: AccountRangePacket = dec(&msg)?;
            // Ensure the range is monotonically increasing
            for i in 1..res.accounts.len() {
                if res.accounts[i - 1].hash.0 >= res.accounts[i].hash.0 {
                    return Err(Error::msg(format!(
                        "accounts not monotonically increasing: #{} [{}] vs #{} [{}]",
                        i - 1,
                        hex::encode(res.accounts[i - 1].hash.0),
                        i,
                        hex::encode(res.accounts[i].hash.0)
                    )));
                }
            }
            request_tracker().fulfil(peer.id(), peer.version(), ACCOUNT_RANGE_MSG, res.id);
            backend.handle(peer.clone(), Packet::AccountRange(res)).await
        }
        GET_STORAGE_RANGES_MSG => {
            // Decode the storage retrieval request
            let mut req: GetStorageRangesPacket = dec(&msg)?;
            if req.bytes > SOFT_RESPONSE_LIMIT {
                req.bytes = SOFT_RESPONSE_LIMIT;
            }
            let res = answer_storage_ranges(&backend.chain(), req);
            send(&*peer.rw, STORAGE_RANGES_MSG, &res).await
        }
        STORAGE_RANGES_MSG => {
            // A range of storage slots arrived to one of our previous requests
            let res: StorageRangesPacket = dec(&msg)?;
            // Ensure the ranges are monotonically increasing
            for (i, slots) in res.slots.iter().map(|s| &s.0).enumerate() {
                for j in 1..slots.len() {
                    if slots[j - 1].hash.0 >= slots[j].hash.0 {
                        return Err(Error::msg(format!(
                            "storage slots not monotonically increasing for account #{}: #{} [{}] vs #{} [{}]",
                            i,
                            j - 1,
                            hex::encode(slots[j - 1].hash.0),
                            j,
                            hex::encode(slots[j].hash.0)
                        )));
                    }
                }
            }
            request_tracker().fulfil(peer.id(), peer.version(), STORAGE_RANGES_MSG, res.id);
            backend.handle(peer.clone(), Packet::StorageRanges(res)).await
        }
        GET_BYTE_CODES_MSG => {
            // Decode bytecode retrieval request
            let mut req: GetByteCodesPacket = dec(&msg)?;
            if req.bytes > SOFT_RESPONSE_LIMIT {
                req.bytes = SOFT_RESPONSE_LIMIT;
            }
            req.hashes.truncate(MAX_CODE_LOOKUPS);
            // Retrieve bytecodes until the packet size limit is reached
            let chain = backend.chain();
            let mut codes: Vec<Vec<u8>> = Vec::new();
            let mut bytes = 0u64;
            for hash in &req.hashes {
                if *hash == empty_code() {
                    // Peers should not request the empty code, but if they do, at least sent
                    // them back a correct response without db lookups
                    codes.push(vec![]);
                } else if let Ok(blob) = chain.contract_code(hash) {
                    bytes += blob.len() as u64;
                    codes.push((*blob).clone());
                }
                if bytes > req.bytes {
                    break;
                }
            }
            // Send back anything accumulated
            send(&*peer.rw, BYTE_CODES_MSG, &ByteCodesPacket { id: req.id, codes }).await
        }
        BYTE_CODES_MSG => {
            // A batch of byte codes arrived to one of our previous requests
            let res: ByteCodesPacket = dec(&msg)?;
            request_tracker().fulfil(peer.id(), peer.version(), BYTE_CODES_MSG, res.id);
            backend.handle(peer.clone(), Packet::ByteCodes(res)).await
        }
        GET_TRIE_NODES_MSG => {
            // Decode trie node retrieval request
            let mut req: GetTrieNodesPacket = dec(&msg)?;
            if req.bytes > SOFT_RESPONSE_LIMIT {
                req.bytes = SOFT_RESPONSE_LIMIT;
            }
            let res = answer_trie_nodes(&backend.chain(), &req, start).map_err(|e| Error::msg(format!("{ERR_BAD_REQUEST}: {e}")))?;
            send(&*peer.rw, TRIE_NODES_MSG, &res).await
        }
        TRIE_NODES_MSG => {
            // A batch of trie nodes arrived to one of our previous requests
            let res: TrieNodesPacket = dec(&msg)?;
            request_tracker().fulfil(peer.id(), peer.version(), TRIE_NODES_MSG, res.id);
            backend.handle(peer.clone(), Packet::TrieNodes(res)).await
        }
        code => Err(Error::msg(format!("{ERR_INVALID_MSG_CODE}: {code}"))),
    }
}

/// The account range answer of `handleMessage(GetAccountRangeMsg)`.
pub fn answer_account_range(chain: &BlockChain, req: &GetAccountRangePacket) -> AccountRangePacket {
    let empty = AccountRangePacket { id: req.id, ..Default::default() };
    // Retrieve the requested state and bail out if non existent
    let Ok(tr) = quorum_trie::Trie::new(req.root, chain.state_cache().trie_db().clone()) else { return empty };
    let Some(snaps) = chain.snapshots() else { return empty };
    let Ok(mut it) = snaps.account_iterator(&req.root, &req.origin) else { return empty };
    // Iterate over the requested range and pile accounts up
    let mut accounts: Vec<AccountData> = Vec::new();
    let mut size = 0u64;
    let mut last = Hash::default();
    while size < req.bytes && it.next() {
        let hash = it.hash();
        let account = it.account().unwrap_or_default();

        // Track the returned interval for the Merkle proofs
        last = hash;

        // Assemble the reply item
        size += (32 + account.len()) as u64;
        accounts.push(AccountData { hash, body: quorum_rlp::RawValue(account) });
        // If we've exceeded the request threshold, abort
        if hash.0 >= req.limit.0 {
            break;
        }
    }
    it.release();

    // Generate the Merkle proofs for the first and last account
    let proof = NodeSet::default();
    if let Err(e) = tr.prove(&req.origin.0, 0, &proof) {
        quorum_log::warn!("Failed to prove account range", "origin" => format!("{:x}", req.origin), "err" => e.to_string());
        return empty;
    }
    if last != Hash::default() {
        if let Err(e) = tr.prove(&last.0, 0, &proof) {
            quorum_log::warn!("Failed to prove account range", "last" => format!("{last:x}"), "err" => e.to_string());
            return empty;
        }
    }
    AccountRangePacket { id: req.id, accounts, proof: proof.node_list() }
}

/// The storage ranges answer of `handleMessage(GetStorageRangesMsg)`.
pub fn answer_storage_ranges(chain: &BlockChain, mut req: GetStorageRangesPacket) -> StorageRangesPacket {
    let empty = StorageRangesPacket { id: req.id, ..Default::default() };
    // Calculate the hard limit at which to abort, even if mid storage trie
    let hard_limit = (req.bytes as f64 * (1.0 + STATE_LOOKUP_SLACK)) as u64;

    // Retrieve storage ranges until the packet limit is reached
    let mut slots: Vec<SlotList> = Vec::new();
    let mut proofs: Vec<Vec<u8>> = Vec::new();
    let mut size = 0u64;
    let Some(snaps) = chain.snapshots() else { return empty };
    for account in req.accounts.clone() {
        // If we've exceeded the requested data limit, abort without opening a new storage
        // range (that we'd need to prove due to exceeded size)
        if size >= req.bytes {
            break;
        }
        // The first account might start from a different origin and end sooner
        let mut origin = Hash::default();
        if !req.origin.is_empty() {
            origin = Hash::from_slice(&req.origin);
            req.origin = vec![];
        }
        let mut limit = Hash([0xff; 32]);
        if !req.limit.is_empty() {
            limit = Hash::from_slice(&req.limit);
            req.limit = vec![];
        }
        // Retrieve the requested state and bail out if non existent
        let Ok(mut it) = snaps.storage_iterator(&req.root, &account, &origin) else { return empty };
        // Iterate over the requested range and pile slots up
        let mut storage: Vec<StorageData> = Vec::new();
        let mut last = Hash::default();
        let mut abort = false;
        while it.next() {
            if size >= hard_limit {
                abort = true;
                break;
            }
            let hash = it.hash();
            let slot = it.slot().unwrap_or_default();

            // Track the returned interval for the Merkle proofs
            last = hash;

            // Assemble the reply item
            size += (32 + slot.len()) as u64;
            storage.push(StorageData { hash, body: slot });
            // If we've exceeded the request threshold, abort
            if hash.0 >= limit.0 {
                break;
            }
        }
        slots.push(SlotList(storage));
        it.release();

        // Generate the Merkle proofs for the first and last storage slot, but only if the
        // response was capped. If the entire storage trie included in the response, no need
        // for any proofs.
        if origin != Hash::default() || abort {
            // Request started at a non-zero hash or was capped prematurely, add the endpoint
            // Merkle proofs
            let triedb = chain.state_cache().trie_db().clone();
            let Ok(mut acc_trie) = quorum_trie::Trie::new(req.root, triedb.clone()) else { return empty };
            let Some(acc_blob) = acc_trie.get(&account.0) else { return empty };
            let Ok(acc) = quorum_rlp::decode::<quorum_state::Account>(&acc_blob) else { return empty };
            let Ok(st_trie) = quorum_trie::Trie::new(acc.root, triedb) else { return empty };
            let proof = NodeSet::default();
            if let Err(e) = st_trie.prove(&origin.0, 0, &proof) {
                quorum_log::warn!("Failed to prove storage range", "origin" => format!("{origin:x}"), "err" => e.to_string());
                return empty;
            }
            if last != Hash::default() {
                if let Err(e) = st_trie.prove(&last.0, 0, &proof) {
                    quorum_log::warn!("Failed to prove storage range", "last" => format!("{last:x}"), "err" => e.to_string());
                    return empty;
                }
            }
            proofs.extend(proof.node_list());
            // Proof terminates the reply as proofs are only added if a node refuses to serve
            // more data (exception when a contract fetch is finishing, but that's that).
            break;
        }
    }
    StorageRangesPacket { id: req.id, slots, proof: proofs }
}

/// The trie nodes answer of `handleMessage(GetTrieNodesMsg)`; an error is a zero-item pathset
/// (the request is bad, the peer is dropped).
pub fn answer_trie_nodes(chain: &BlockChain, req: &GetTrieNodesPacket, start: Instant) -> std::result::Result<TrieNodesPacket, String> {
    let empty = TrieNodesPacket { id: req.id, nodes: vec![] };
    // Make sure we have the state associated with the request
    let triedb = chain.state_cache().trie_db().clone();
    let Ok(mut acc_trie) = quorum_trie::SecureTrie::new(req.root, triedb.clone()) else {
        // We don't have the requested state available, bail out
        return Ok(empty);
    };
    let Some(snaps) = chain.snapshots() else { return Ok(empty) };
    let Some(snap) = snaps.snapshot(&req.root) else {
        // We don't have the requested state snapshotted yet, bail out. In reality we could
        // still serve using the account and storage tries only, but let's protect the node a
        // bit while it's doing snapshot generation.
        return Ok(empty);
    };
    // Retrieve trie nodes until the packet size limit is reached
    let mut nodes: Vec<Vec<u8>> = Vec::new();
    let mut bytes = 0u64;
    let mut loads = 0usize; // Trie hash expansions to count database reads
    for pathset in &req.paths {
        let pathset = &pathset.0;
        match pathset.len() {
            0 => {
                // Ensure we penalize invalid requests
                return Err("zero-item pathset requested".to_string());
            }
            1 => {
                // If we're only retrieving an account trie node, fetch it directly
                match acc_trie.try_get_node(&pathset[0]) {
                    Ok((blob, resolved)) => {
                        loads += resolved;
                        if let Some(blob) = blob {
                            bytes += blob.len() as u64;
                            nodes.push(blob);
                        }
                    }
                    Err((resolved, _)) => loads += resolved, // always account database reads, even for failures
                }
            }
            _ => 'storage: {
                // Storage slots requested, open the storage trie and retrieve from there
                let account = snap.account(&Hash::from_slice(&pathset[0]));
                loads += 1; // always account database reads, even for failures
                let Ok(Some(account)) = account else { break 'storage };
                let st = quorum_trie::SecureTrie::new(Hash::from_slice(&account.root), triedb.clone());
                loads += 1; // always account database reads, even for failures
                let Ok(mut st_trie) = st else { break 'storage };
                for path in &pathset[1..] {
                    match st_trie.try_get_node(path) {
                        Ok((blob, resolved)) => {
                            loads += resolved;
                            if let Some(blob) = blob {
                                bytes += blob.len() as u64;
                                nodes.push(blob);
                            }
                        }
                        Err((resolved, _)) => {
                            loads += resolved;
                            break;
                        }
                    }
                    // Sanity check limits to avoid DoS on the store trie loads
                    if bytes > req.bytes || loads > MAX_TRIE_NODE_LOOKUPS || start.elapsed() > MAX_TRIE_NODE_TIME_SPENT {
                        break;
                    }
                }
            }
        }
        // Abort request processing if we've exceeded our limits
        if bytes > req.bytes || loads > MAX_TRIE_NODE_LOOKUPS || start.elapsed() > MAX_TRIE_NODE_TIME_SPENT {
            break;
        }
    }
    Ok(TrieNodesPacket { id: req.id, nodes })
}
