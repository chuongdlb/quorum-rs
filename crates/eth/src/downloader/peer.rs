//! Port of `eth/downloader/peer.go`: the active peer-set of the downloader, maintaining both
//! failures as well as reputation metrics to prioritize the block retrievals.

use super::error::{ErrKind, Error, Result};
use super::queue::FetchRequest;
use super::{MAX_BLOCK_FETCH, MAX_HEADER_FETCH, MAX_RECEIPT_FETCH, MAX_STATE_FETCH, QOS_TUNING_PEERS, RTT_MAX_ESTIMATE, RTT_MIN_ESTIMATE};
use quorum_common::{Hash, U256};
use quorum_p2p::util::BoxFuture;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Maximum number of entries allowed on the list or lacking items
const MAX_LACKING_HASHES: usize = 4096;
/// The impact a single measurement has on a peer's final throughput value.
const MEASUREMENT_IMPACT: f64 = 0.1;

/// Go `LightPeer`: the methods required to synchronise with a remote light peer.
pub trait LightPeer: Send + Sync {
    fn head(&self) -> (Hash, U256);
    fn request_headers_by_hash(&self, hash: Hash, amount: usize, skip: usize, reverse: bool) -> BoxFuture<'_, std::result::Result<(), String>>;
    fn request_headers_by_number(&self, number: u64, amount: usize, skip: usize, reverse: bool) -> BoxFuture<'_, std::result::Result<(), String>>;
}

/// Go `Peer`: the methods required to synchronise with a remote full peer.
pub trait Peer: LightPeer {
    fn request_bodies(&self, hashes: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>>;
    fn request_receipts(&self, hashes: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>>;
    fn request_node_data(&self, hashes: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>>;
}

/// Go `lightPeerWrapper`: wraps a `LightPeer`, stubbing out the `Peer`-only methods.
pub struct LightPeerWrapper(pub Arc<dyn LightPeer>);

impl LightPeer for LightPeerWrapper {
    fn head(&self) -> (Hash, U256) {
        self.0.head()
    }
    fn request_headers_by_hash(&self, hash: Hash, amount: usize, skip: usize, reverse: bool) -> BoxFuture<'_, std::result::Result<(), String>> {
        self.0.request_headers_by_hash(hash, amount, skip, reverse)
    }
    fn request_headers_by_number(&self, number: u64, amount: usize, skip: usize, reverse: bool) -> BoxFuture<'_, std::result::Result<(), String>> {
        self.0.request_headers_by_number(number, amount, skip, reverse)
    }
}

impl Peer for LightPeerWrapper {
    fn request_bodies(&self, _: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
        panic!("RequestBodies not supported in light client mode sync")
    }
    fn request_receipts(&self, _: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
        panic!("RequestReceipts not supported in light client mode sync")
    }
    fn request_node_data(&self, _: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
        panic!("RequestNodeData not supported in light client mode sync")
    }
}

/// The measured values of a peer, protected by its lock.
#[derive(Default)]
pub struct PeerStats {
    /// Number of headers measured to be retrievable per second
    pub header_throughput: f64,
    /// Number of blocks (bodies) measured to be retrievable per second
    pub block_throughput: f64,
    /// Number of receipts measured to be retrievable per second
    pub receipt_throughput: f64,
    /// Number of node data pieces measured to be retrievable per second
    pub state_throughput: f64,
    /// Request round trip time to track responsiveness (QoS)
    pub rtt: Duration,
    /// Set of hashes not to request (didn't have previously)
    lacking: HashSet<Hash>,
    header_started: Option<Instant>,
    block_started: Option<Instant>,
    receipt_started: Option<Instant>,
    state_started: Option<Instant>,
}

/// Go `peerConnection`: an active peer from which hashes and blocks are retrieved.
pub struct PeerConnection {
    /// Unique identifier of the peer
    pub id: String,
    header_idle: AtomicI32,
    block_idle: AtomicI32,
    receipt_idle: AtomicI32,
    state_idle: AtomicI32,
    pub stats: RwLock<PeerStats>,
    pub peer: Arc<dyn Peer>,
    /// Eth protocol version number to switch strategies
    pub version: u32,
}

impl PeerConnection {
    /// Go `newPeerConnection`: creates a new downloader peer.
    pub fn new(id: String, version: u32, peer: Arc<dyn Peer>) -> Arc<PeerConnection> {
        Arc::new(PeerConnection {
            id,
            header_idle: AtomicI32::new(0),
            block_idle: AtomicI32::new(0),
            receipt_idle: AtomicI32::new(0),
            state_idle: AtomicI32::new(0),
            stats: RwLock::new(PeerStats::default()),
            peer,
            version,
        })
    }

    /// Go `Reset`: clears the internal state of a peer entity.
    pub fn reset(&self) {
        let mut s = self.stats.write().unwrap();
        self.header_idle.store(0, Ordering::SeqCst);
        self.block_idle.store(0, Ordering::SeqCst);
        self.receipt_idle.store(0, Ordering::SeqCst);
        self.state_idle.store(0, Ordering::SeqCst);

        s.header_throughput = 0.0;
        s.block_throughput = 0.0;
        s.receipt_throughput = 0.0;
        s.state_throughput = 0.0;

        s.lacking = HashSet::new();
    }

    fn short(&self) -> &str {
        if self.id.len() < 16 {
            &self.id
        } else {
            &self.id[..8]
        }
    }

    /// Go `FetchHeaders`: sends a header retrieval request to the remote peer.
    pub fn fetch_headers(&self, from: u64, count: usize) -> Result<()> {
        // Short circuit if the peer is already fetching
        if self.header_idle.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(Error::new(ErrKind::AlreadyFetching));
        }
        self.stats.write().unwrap().header_started = Some(Instant::now());

        // Issue the header retrieval request (absolute upwards without gaps)
        let peer = self.peer.clone();
        tokio::spawn(async move {
            let _ = peer.request_headers_by_number(from, count, 0, false).await;
        });
        Ok(())
    }

    /// Go `FetchBodies`: sends a block body retrieval request to the remote peer.
    pub fn fetch_bodies(&self, request: &FetchRequest) -> Result<()> {
        // Short circuit if the peer is already fetching
        if self.block_idle.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(Error::new(ErrKind::AlreadyFetching));
        }
        self.stats.write().unwrap().block_started = Some(Instant::now());

        // Convert the header set to a retrievable slice
        let hashes: Vec<Hash> = request.headers.iter().map(|h| h.hash()).collect();
        let peer = self.peer.clone();
        tokio::spawn(async move {
            let _ = peer.request_bodies(hashes).await;
        });
        Ok(())
    }

    /// Go `FetchReceipts`: sends a receipt retrieval request to the remote peer.
    pub fn fetch_receipts(&self, request: &FetchRequest) -> Result<()> {
        // Short circuit if the peer is already fetching
        if self.receipt_idle.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(Error::new(ErrKind::AlreadyFetching));
        }
        self.stats.write().unwrap().receipt_started = Some(Instant::now());

        let hashes: Vec<Hash> = request.headers.iter().map(|h| h.hash()).collect();
        let peer = self.peer.clone();
        tokio::spawn(async move {
            let _ = peer.request_receipts(hashes).await;
        });
        Ok(())
    }

    /// Go `FetchNodeData`: sends a node state data retrieval request to the remote peer.
    pub fn fetch_node_data(&self, hashes: Vec<Hash>) -> Result<()> {
        // Short circuit if the peer is already fetching
        if self.state_idle.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(Error::new(ErrKind::AlreadyFetching));
        }
        self.stats.write().unwrap().state_started = Some(Instant::now());

        let peer = self.peer.clone();
        tokio::spawn(async move {
            let _ = peer.request_node_data(hashes).await;
        });
        Ok(())
    }

    /// Go `SetHeadersIdle`: sets the peer to idle, allowing it to execute new header retrieval
    /// requests. Its estimated header retrieval throughput is updated with that measured just
    /// now.
    pub fn set_headers_idle(&self, delivered: usize, delivery_time: Instant) {
        self.set_idle(Kind::Header, delivered, delivery_time);
    }

    /// Go `SetBodiesIdle`.
    pub fn set_bodies_idle(&self, delivered: usize, delivery_time: Instant) {
        self.set_idle(Kind::Block, delivered, delivery_time);
    }

    /// Go `SetReceiptsIdle`.
    pub fn set_receipts_idle(&self, delivered: usize, delivery_time: Instant) {
        self.set_idle(Kind::Receipt, delivered, delivery_time);
    }

    /// Go `SetNodeDataIdle`.
    pub fn set_node_data_idle(&self, delivered: usize, delivery_time: Instant) {
        self.set_idle(Kind::State, delivered, delivery_time);
    }

    /// Go `setIdle`: sets the peer to idle, allowing it to execute new retrieval requests. Its
    /// estimated retrieval throughput is updated with that measured just now.
    fn set_idle(&self, kind: Kind, delivered: usize, delivery_time: Instant) {
        let idle = match kind {
            Kind::Header => &self.header_idle,
            Kind::Block => &self.block_idle,
            Kind::Receipt => &self.receipt_idle,
            Kind::State => &self.state_idle,
        };
        {
            let mut guard = self.stats.write().unwrap();
            let s = &mut *guard;
            let (throughput, started) = match kind {
                Kind::Header => (&mut s.header_throughput, s.header_started),
                Kind::Block => (&mut s.block_throughput, s.block_started),
                Kind::Receipt => (&mut s.receipt_throughput, s.receipt_started),
                Kind::State => (&mut s.state_throughput, s.state_started),
            };
            let mut elapsed = started.map(|st| delivery_time.saturating_duration_since(st)).unwrap_or_default();
            if delivered == 0 {
                // If nothing was delivered (hard timeout / unavailable data), reduce
                // throughput to minimum
                *throughput = 0.0;
            } else {
                // Otherwise update the throughput with a new measurement
                if elapsed.is_zero() {
                    elapsed = Duration::from_nanos(1); // +1 (ns) to ensure non-zero divisor
                }
                let measured = delivered as f64 / elapsed.as_secs_f64();

                *throughput = (1.0 - MEASUREMENT_IMPACT) * *throughput + MEASUREMENT_IMPACT * measured;
                let rtt = (1.0 - MEASUREMENT_IMPACT) * s.rtt.as_nanos() as f64 + MEASUREMENT_IMPACT * elapsed.as_nanos() as f64;
                s.rtt = Duration::from_nanos(rtt as u64);

                quorum_log::trace!(
                    "Peer throughput measurements updated",
                    "peer" => self.short(),
                    "hps" => s.header_throughput,
                    "bps" => s.block_throughput,
                    "rps" => s.receipt_throughput,
                    "sps" => s.state_throughput,
                    "miss" => s.lacking.len(),
                    "rtt" => format!("{:?}", s.rtt)
                );
            }
        }
        // Irrelevant of the scaling, make sure the peer ends up idle
        idle.store(0, Ordering::SeqCst);
    }

    fn capacity(throughput: f64, target_rtt: Duration, max: usize) -> usize {
        (1.0 + f64::max(1.0, throughput * target_rtt.as_secs_f64())).min(max as f64) as usize
    }

    /// Go `HeaderCapacity`: the peers header download allowance based on its previously
    /// discovered throughput.
    pub fn header_capacity(&self, target_rtt: Duration) -> usize {
        Self::capacity(self.stats.read().unwrap().header_throughput, target_rtt, MAX_HEADER_FETCH)
    }

    /// Go `BlockCapacity`.
    pub fn block_capacity(&self, target_rtt: Duration) -> usize {
        Self::capacity(self.stats.read().unwrap().block_throughput, target_rtt, MAX_BLOCK_FETCH)
    }

    /// Go `ReceiptCapacity`.
    pub fn receipt_capacity(&self, target_rtt: Duration) -> usize {
        Self::capacity(self.stats.read().unwrap().receipt_throughput, target_rtt, MAX_RECEIPT_FETCH)
    }

    /// Go `NodeDataCapacity`.
    pub fn node_data_capacity(&self, target_rtt: Duration) -> usize {
        Self::capacity(self.stats.read().unwrap().state_throughput, target_rtt, MAX_STATE_FETCH)
    }

    /// Go `MarkLacking`: appends a new entity to the set of items (blocks, receipts, states)
    /// that a peer is known not to have (i.e. have been requested before). If the set reaches
    /// its maximum allowed capacity, items are randomly dropped off.
    pub fn mark_lacking(&self, hash: Hash) {
        let mut s = self.stats.write().unwrap();
        while s.lacking.len() >= MAX_LACKING_HASHES {
            let drop = *s.lacking.iter().next().expect("non-empty");
            s.lacking.remove(&drop);
        }
        s.lacking.insert(hash);
    }

    /// Go `Lacks`: whether the hash of a blockchain item is on the peers lacking list (i.e.
    /// whether we know that the peer does not have it).
    pub fn lacks(&self, hash: &Hash) -> bool {
        self.stats.read().unwrap().lacking.contains(hash)
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Header,
    Block,
    Receipt,
    State,
}

/// Go `peerSet`: the collection of active peer participating in the chain download procedure.
pub struct PeerSet {
    peers: Mutex<HashMap<String, Arc<PeerConnection>>>,
    new_peer_feed: AsyncFeed<Arc<PeerConnection>>,
    peer_drop_feed: AsyncFeed<Arc<PeerConnection>>,
}

/// A one-to-many feed whose subscribers are tokio channels (Go `event.Feed` as used by the
/// peer set: `SubscribeNewPeers` / `SubscribePeerDrops`). Sends never block.
pub struct AsyncFeed<T: Clone + Send + 'static> {
    inner: Arc<Mutex<(u64, Vec<(u64, tokio::sync::mpsc::UnboundedSender<T>)>)>>,
}

/// A subscription to an [`AsyncFeed`]; dropping it unsubscribes.
pub struct AsyncSub<T: Clone + Send + 'static> {
    id: u64,
    inner: Arc<Mutex<(u64, Vec<(u64, tokio::sync::mpsc::UnboundedSender<T>)>)>>,
}

impl<T: Clone + Send + 'static> AsyncFeed<T> {
    fn new() -> Self {
        AsyncFeed { inner: Arc::new(Mutex::new((0, Vec::new()))) }
    }
    fn subscribe(&self) -> (tokio::sync::mpsc::UnboundedReceiver<T>, AsyncSub<T>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut g = self.inner.lock().unwrap();
        let id = g.0;
        g.0 += 1;
        g.1.push((id, tx));
        (rx, AsyncSub { id, inner: self.inner.clone() })
    }
    fn send(&self, v: T) {
        self.inner.lock().unwrap().1.retain(|(_, tx)| tx.send(v.clone()).is_ok());
    }
}

impl<T: Clone + Send + 'static> Drop for AsyncSub<T> {
    fn drop(&mut self) {
        self.inner.lock().unwrap().1.retain(|(id, _)| *id != self.id);
    }
}

impl Default for PeerSet {
    fn default() -> Self {
        PeerSet::new()
    }
}

impl PeerSet {
    /// Go `newPeerSet`.
    pub fn new() -> PeerSet {
        PeerSet { peers: Mutex::new(HashMap::new()), new_peer_feed: AsyncFeed::new(), peer_drop_feed: AsyncFeed::new() }
    }

    /// Go `Reset`: iterates over the current peer set, and resets each of the known peers to
    /// prepare for a next batch of block retrieval.
    pub fn reset(&self) {
        for peer in self.peers.lock().unwrap().values() {
            peer.reset();
        }
    }

    /// Go `Register`: injects a new peer into the working set, or returns an error if the peer
    /// is already known.
    ///
    /// The method also sets the starting throughput values of the new peer to the average of
    /// all existing peers, to give it a realistic chance of being used for data retrievals.
    pub fn register(&self, p: Arc<PeerConnection>) -> Result<()> {
        // Retrieve the current median RTT as a sane default
        p.stats.write().unwrap().rtt = self.median_rtt();

        // Register the new peer with some meaningful defaults
        {
            let mut peers = self.peers.lock().unwrap();
            if peers.contains_key(&p.id) {
                return Err(Error::new(ErrKind::AlreadyRegistered));
            }
            if !peers.is_empty() {
                let mut mine = p.stats.write().unwrap();
                mine.header_throughput = 0.0;
                mine.block_throughput = 0.0;
                mine.receipt_throughput = 0.0;
                mine.state_throughput = 0.0;

                for peer in peers.values() {
                    let o = peer.stats.read().unwrap();
                    mine.header_throughput += o.header_throughput;
                    mine.block_throughput += o.block_throughput;
                    mine.receipt_throughput += o.receipt_throughput;
                    mine.state_throughput += o.state_throughput;
                }
                let n = peers.len() as f64;
                mine.header_throughput /= n;
                mine.block_throughput /= n;
                mine.receipt_throughput /= n;
                mine.state_throughput /= n;
            }
            peers.insert(p.id.clone(), p.clone());
        }
        self.new_peer_feed.send(p);
        Ok(())
    }

    /// Go `Unregister`: removes a remote peer from the active set, disabling any further
    /// actions to/from that particular entity.
    pub fn unregister(&self, id: &str) -> Result<()> {
        let p = self.peers.lock().unwrap().remove(id).ok_or_else(|| Error::new(ErrKind::NotRegistered))?;
        self.peer_drop_feed.send(p);
        Ok(())
    }

    /// Go `Peer`: the registered peer with the given id.
    pub fn peer(&self, id: &str) -> Option<Arc<PeerConnection>> {
        self.peers.lock().unwrap().get(id).cloned()
    }

    /// Go `SubscribeNewPeers`.
    pub fn subscribe_new_peers(&self) -> (tokio::sync::mpsc::UnboundedReceiver<Arc<PeerConnection>>, AsyncSub<Arc<PeerConnection>>) {
        self.new_peer_feed.subscribe()
    }

    /// Go `SubscribePeerDrops`.
    pub fn subscribe_peer_drops(&self) -> (tokio::sync::mpsc::UnboundedReceiver<Arc<PeerConnection>>, AsyncSub<Arc<PeerConnection>>) {
        self.peer_drop_feed.subscribe()
    }

    /// Go `Len`.
    pub fn len(&self) -> usize {
        self.peers.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Go `AllPeers`: a flat list of all the peers within the set.
    pub fn all_peers(&self) -> Vec<Arc<PeerConnection>> {
        self.peers.lock().unwrap().values().cloned().collect()
    }

    /// Go `HeaderIdlePeers`: all the currently header-idle peers within the active peer set,
    /// ordered by their reputation.
    pub fn header_idle_peers(&self) -> (Vec<Arc<PeerConnection>>, usize) {
        self.idle_peers(|p| p.header_idle.load(Ordering::SeqCst) == 0, |p| p.stats.read().unwrap().header_throughput)
    }

    /// Go `BodyIdlePeers`.
    pub fn body_idle_peers(&self) -> (Vec<Arc<PeerConnection>>, usize) {
        self.idle_peers(|p| p.block_idle.load(Ordering::SeqCst) == 0, |p| p.stats.read().unwrap().block_throughput)
    }

    /// Go `ReceiptIdlePeers`.
    pub fn receipt_idle_peers(&self) -> (Vec<Arc<PeerConnection>>, usize) {
        self.idle_peers(|p| p.receipt_idle.load(Ordering::SeqCst) == 0, |p| p.stats.read().unwrap().receipt_throughput)
    }

    /// Go `NodeDataIdlePeers`.
    pub fn node_data_idle_peers(&self) -> (Vec<Arc<PeerConnection>>, usize) {
        self.idle_peers(|p| p.state_idle.load(Ordering::SeqCst) == 0, |p| p.stats.read().unwrap().state_throughput)
    }

    /// Go `idlePeers`: all currently idle peers satisfying the protocol version constraints
    /// (eth/65 to eth/66, plus the Quorum `istanbul/99` legacy protocol), using the provided
    /// function to check idleness. The resulting set of peers are sorted by their measured
    /// throughput, the highest first.
    fn idle_peers(&self, idle_check: impl Fn(&PeerConnection) -> bool, throughput: impl Fn(&PeerConnection) -> f64) -> (Vec<Arc<PeerConnection>>, usize) {
        let peers = self.peers.lock().unwrap();
        let mut idle: Vec<(Arc<PeerConnection>, f64)> = Vec::with_capacity(peers.len());
        let mut total = 0;
        for p in peers.values() {
            if (p.version >= quorum_consensus_versions::ETH65 && p.version <= quorum_consensus_versions::ETH66) || p.version == quorum_consensus_versions::ISTANBUL99 {
                if idle_check(p) {
                    idle.push((p.clone(), throughput(p)));
                }
                total += 1;
            }
        }
        // And sort them (stable, highest throughput first)
        idle.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        (idle.into_iter().map(|(p, _)| p).collect(), total)
    }

    /// Go `medianRTT`: the median RTT of the peerset, considering only the tuning peers if
    /// there are more peers available.
    pub fn median_rtt(&self) -> Duration {
        // Gather all the currently measured round trip times
        let peers = self.peers.lock().unwrap();
        let mut rtts: Vec<f64> = peers.values().map(|p| p.stats.read().unwrap().rtt.as_nanos() as f64).collect();
        rtts.sort_by(|a, b| a.partial_cmp(b).unwrap());

        let mut median = RTT_MAX_ESTIMATE;
        if QOS_TUNING_PEERS <= rtts.len() {
            median = Duration::from_nanos(rtts[QOS_TUNING_PEERS / 2] as u64); // Median of our tuning peers
        } else if !rtts.is_empty() {
            median = Duration::from_nanos(rtts[rtts.len() / 2] as u64); // Median of our connected peers (maintain even like this some baseline qos)
        }
        // Restrict the RTT into some QoS defaults, irrelevant of true RTT
        if median < RTT_MIN_ESTIMATE {
            median = RTT_MIN_ESTIMATE;
        }
        if median > RTT_MAX_ESTIMATE {
            median = RTT_MAX_ESTIMATE;
        }
        median
    }
}

/// The protocol versions the idle peer selection compares against.
mod quorum_consensus_versions {
    pub const ETH65: u32 = 65;
    pub const ETH66: u32 = 66;
    pub const ISTANBUL99: u32 = 99;
}
