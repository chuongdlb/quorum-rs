//! Port of `eth/fetcher/block_fetcher.go`.
//!
//! Go's fetcher goroutine owns all state and receives events over channels; the port is a
//! tokio task owning the state and receiving [`Cmd`]s. The Go three-step channel handshake of
//! `FilterHeaders`/`FilterBodies` collapses into a request with a reply channel (the loop is
//! equally blocked while it filters).

use crate::downloader::downloader::Timer;
use quorum_common::prque::Prque;
use quorum_common::{Hash, EMPTY_ROOT_HASH};
use quorum_consensus::Error as ConsensusError;
use quorum_metrics::{new_registered_meter, new_registered_timer, Meter, Timer as MetricsTimer};
use quorum_p2p::util::{BoxFuture, Signal};
use quorum_trie::StackTrie;
use quorum_types::{calc_uncle_hash, derive_sha, Block, Header, Transaction, EMPTY_UNCLE_HASH};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{mpsc, oneshot};

/// Time allowance before an announced header is explicitly requested
pub const LIGHT_TIMEOUT: Duration = Duration::from_millis(1);
/// Time allowance before an announced block/transaction is explicitly requested
pub const ARRIVE_TIMEOUT: Duration = Duration::from_millis(500);
/// Interval used to collate almost-expired announces with fetches
pub const GATHER_SLACK: Duration = Duration::from_millis(100);
/// Maximum allotted time to return an explicitly requested block/transaction
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum allowed backward distance from the chain head
pub const MAX_UNCLE_DIST: u64 = 7;
/// Maximum allowed distance from the chain head to queue
pub const MAX_QUEUE_DIST: u64 = 32;
/// Maximum number of unique blocks or headers a peer may have announced
pub const HASH_LIMIT: usize = 256;
/// Maximum number of unique blocks a peer may have delivered
pub const BLOCK_LIMIT: usize = 64;

struct Metrics {
    block_announce_in: Arc<dyn Meter>,
    block_announce_out: Arc<dyn MetricsTimer>,
    block_announce_drop: Arc<dyn Meter>,
    block_announce_dos: Arc<dyn Meter>,
    block_broadcast_in: Arc<dyn Meter>,
    block_broadcast_out: Arc<dyn MetricsTimer>,
    block_broadcast_drop: Arc<dyn Meter>,
    block_broadcast_dos: Arc<dyn Meter>,
    header_fetch: Arc<dyn Meter>,
    body_fetch: Arc<dyn Meter>,
    header_filter_in: Arc<dyn Meter>,
    header_filter_out: Arc<dyn Meter>,
    body_filter_in: Arc<dyn Meter>,
    body_filter_out: Arc<dyn Meter>,
}

fn metrics() -> &'static Metrics {
    static M: OnceLock<Metrics> = OnceLock::new();
    M.get_or_init(|| Metrics {
        block_announce_in: new_registered_meter("eth/fetcher/block/announces/in", None),
        block_announce_out: new_registered_timer("eth/fetcher/block/announces/out", None),
        block_announce_drop: new_registered_meter("eth/fetcher/block/announces/drop", None),
        block_announce_dos: new_registered_meter("eth/fetcher/block/announces/dos", None),
        block_broadcast_in: new_registered_meter("eth/fetcher/block/broadcasts/in", None),
        block_broadcast_out: new_registered_timer("eth/fetcher/block/broadcasts/out", None),
        block_broadcast_drop: new_registered_meter("eth/fetcher/block/broadcasts/drop", None),
        block_broadcast_dos: new_registered_meter("eth/fetcher/block/broadcasts/dos", None),
        header_fetch: new_registered_meter("eth/fetcher/block/headers", None),
        body_fetch: new_registered_meter("eth/fetcher/block/bodies", None),
        header_filter_in: new_registered_meter("eth/fetcher/block/filter/headers/in", None),
        header_filter_out: new_registered_meter("eth/fetcher/block/filter/headers/out", None),
        body_filter_in: new_registered_meter("eth/fetcher/block/filter/bodies/in", None),
        body_filter_out: new_registered_meter("eth/fetcher/block/filter/bodies/out", None),
    })
}

/// Go `errTerminated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terminated;

impl std::fmt::Display for Terminated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("terminated")
    }
}

impl std::error::Error for Terminated {}

/// Go `HeaderRetrievalFn`: retrieves a header from the local chain.
pub type HeaderRetrievalFn = Arc<dyn Fn(&Hash) -> Option<Arc<Header>> + Send + Sync>;
/// Go `blockRetrievalFn`: retrieves a block from the local chain.
pub type BlockRetrievalFn = Arc<dyn Fn(&Hash) -> Option<Arc<Block>> + Send + Sync>;
/// Go `headerRequesterFn`: sends a header retrieval request.
pub type HeaderRequesterFn = Arc<dyn Fn(Hash) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
/// Go `bodyRequesterFn`: sends a body retrieval request.
pub type BodyRequesterFn = Arc<dyn Fn(Vec<Hash>) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
/// Go `headerVerifierFn`: verifies a block's header for fast propagation.
pub type HeaderVerifierFn = Arc<dyn Fn(&Header) -> Result<(), ConsensusError> + Send + Sync>;
/// Go `blockBroadcasterFn`: broadcasts a block to connected peers.
pub type BlockBroadcasterFn = Arc<dyn Fn(Arc<Block>, bool) + Send + Sync>;
/// Go `chainHeightFn`: retrieves the current chain height.
pub type ChainHeightFn = Arc<dyn Fn() -> u64 + Send + Sync>;
/// Go `headersInsertFn`: inserts a batch of headers into the local chain.
pub type HeadersInsertFn = Arc<dyn Fn(Vec<Arc<Header>>) -> (usize, Result<(), String>) + Send + Sync>;
/// Go `chainInsertFn`: inserts a batch of blocks into the local chain.
pub type ChainInsertFn = Arc<dyn Fn(Vec<Arc<Block>>) -> (usize, Result<(), String>) + Send + Sync>;
/// Go `peerDropFn`: drops a peer detected as malicious.
pub type PeerDropFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Go `blockAnnounce`: the hash notification of the availability of a new block in the
/// network.
#[derive(Clone)]
struct BlockAnnounce {
    /// Hash of the block being announced
    hash: Hash,
    /// Number of the block being announced (0 = unknown | old protocol)
    number: u64,
    /// Header of the block partially reassembled (new protocol)
    header: Option<Arc<Header>>,
    /// Timestamp of the announcement
    time: Instant,
    /// Identifier of the peer originating the notification
    origin: String,
    /// Fetcher function to retrieve the header of an announced block
    fetch_header: HeaderRequesterFn,
    /// Fetcher function to retrieve the body of an announced block
    fetch_bodies: BodyRequesterFn,
}

/// Go `blockOrHeaderInject`: a scheduled import operation.
struct BlockOrHeaderInject {
    origin: String,
    /// Used for light mode fetcher which only cares about header.
    header: Option<Arc<Header>>,
    /// Used for normal mode fetcher which imports full block.
    block: Option<Arc<Block>>,
}

impl BlockOrHeaderInject {
    fn number(&self) -> u64 {
        match &self.header {
            Some(h) => h.number.as_limbs()[0],
            None => self.block.as_ref().expect("block").number_u64(),
        }
    }

    fn hash(&self) -> Hash {
        match &self.header {
            Some(h) => h.hash(),
            None => self.block.as_ref().expect("block").hash(),
        }
    }
}

enum Cmd {
    Notify(BlockAnnounce),
    Inject(BlockOrHeaderInject),
    FilterHeaders { peer: String, headers: Vec<Arc<Header>>, time: Instant, reply: oneshot::Sender<Vec<Arc<Header>>> },
    FilterBodies { peer: String, transactions: Vec<Vec<Arc<Transaction>>>, uncles: Vec<Vec<Header>>, time: Instant, reply: oneshot::Sender<(Vec<Vec<Arc<Transaction>>>, Vec<Vec<Header>>)> },
    /// A pending import finished
    Done(Hash),
}

/// The callbacks the fetcher is wired with (Go `NewBlockFetcher` arguments).
#[derive(Clone)]
pub struct BlockFetcherCallbacks {
    /// Retrieves a header from the local chain
    pub get_header: HeaderRetrievalFn,
    /// Retrieves a block from the local chain
    pub get_block: BlockRetrievalFn,
    /// Checks if a block's headers have a valid proof of work
    pub verify_header: HeaderVerifierFn,
    /// Broadcasts a block to connected peers
    pub broadcast_block: BlockBroadcasterFn,
    /// Retrieves the current chain's height
    pub chain_height: ChainHeightFn,
    /// Injects a batch of headers into the chain
    pub insert_headers: HeadersInsertFn,
    /// Injects a batch of blocks into the chain
    pub insert_chain: ChainInsertFn,
    /// Drops a peer for misbehaving
    pub drop_peer: PeerDropFn,
}

/// Testing hooks (Go's `announceChangeHook`, ..., `importedHook`).
#[derive(Clone, Default)]
pub struct BlockFetcherHooks {
    pub announce_change: Option<Arc<dyn Fn(Hash, bool) + Send + Sync>>,
    pub queue_change: Option<Arc<dyn Fn(Hash, bool) + Send + Sync>>,
    pub fetching: Option<Arc<dyn Fn(&[Hash]) + Send + Sync>>,
    pub completing: Option<Arc<dyn Fn(&[Hash]) + Send + Sync>>,
    pub imported: Option<Arc<dyn Fn(Option<&Header>, Option<&Block>) + Send + Sync>>,
}

/// Go `BlockFetcher`: responsible for accumulating block announcements from various peers
/// and scheduling them for retrieval.
pub struct BlockFetcher {
    light: bool,
    cb: BlockFetcherCallbacks,
    hooks: BlockFetcherHooks,
    tx: mpsc::UnboundedSender<Cmd>,
    rx: std::sync::Mutex<Option<mpsc::UnboundedReceiver<Cmd>>>,
    quit: Signal,
}

impl BlockFetcher {
    /// Go `NewBlockFetcher`: creates a block fetcher to retrieve blocks based on hash
    /// announcements.
    pub fn new(light: bool, cb: BlockFetcherCallbacks) -> Arc<BlockFetcher> {
        Self::new_with_hooks(light, cb, BlockFetcherHooks::default())
    }

    pub fn new_with_hooks(light: bool, cb: BlockFetcherCallbacks, hooks: BlockFetcherHooks) -> Arc<BlockFetcher> {
        let (tx, rx) = mpsc::unbounded_channel();
        Arc::new(BlockFetcher { light, cb, hooks, tx, rx: std::sync::Mutex::new(Some(rx)), quit: Signal::new() })
    }

    /// Go `Start`: boots up the announcement based synchroniser, accepting and processing
    /// hash notifications and block fetches until termination requested.
    pub fn start(self: &Arc<Self>) {
        let rx = self.rx.lock().unwrap().take().expect("block fetcher started twice");
        let state = Loop::new(self.clone(), rx);
        tokio::spawn(state.run());
    }

    /// Go `Stop`: terminates the announcement based synchroniser, canceling all pending
    /// operations.
    pub fn stop(&self) {
        self.quit.fire();
    }

    /// Go `Notify`: announces the fetcher of the potential availability of a new block in the
    /// network.
    pub fn notify(&self, peer: &str, hash: Hash, number: u64, time: Instant, header_fetcher: HeaderRequesterFn, body_fetcher: BodyRequesterFn) -> Result<(), Terminated> {
        if self.quit.is_fired() {
            return Err(Terminated);
        }
        let block = BlockAnnounce { hash, number, header: None, time, origin: peer.to_string(), fetch_header: header_fetcher, fetch_bodies: body_fetcher };
        self.tx.send(Cmd::Notify(block)).map_err(|_| Terminated)
    }

    /// Go `Enqueue`: tries to fill gaps the fetcher's future import queue.
    pub fn enqueue(&self, peer: &str, block: Arc<Block>) -> Result<(), Terminated> {
        if self.quit.is_fired() {
            return Err(Terminated);
        }
        self.tx.send(Cmd::Inject(BlockOrHeaderInject { origin: peer.to_string(), header: None, block: Some(block) })).map_err(|_| Terminated)
    }

    /// Go `FilterHeaders`: extracts all the headers that were explicitly requested by the
    /// fetcher, returning those that should be handled differently.
    pub async fn filter_headers(&self, peer: &str, headers: Vec<Arc<Header>>, time: Instant) -> Vec<Arc<Header>> {
        quorum_log::trace!("Filtering headers", "peer" => peer, "headers" => headers.len());
        if self.quit.is_fired() {
            return Vec::new();
        }
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::FilterHeaders { peer: peer.to_string(), headers, time, reply }).is_err() {
            return Vec::new();
        }
        tokio::select! {
            r = rx => r.unwrap_or_default(),
            _ = self.quit.wait() => Vec::new(),
        }
    }

    /// Go `FilterBodies`: extracts all the block bodies that were explicitly requested by
    /// the fetcher, returning those that should be handled differently.
    pub async fn filter_bodies(&self, peer: &str, transactions: Vec<Vec<Arc<Transaction>>>, uncles: Vec<Vec<Header>>, time: Instant) -> (Vec<Vec<Arc<Transaction>>>, Vec<Vec<Header>>) {
        quorum_log::trace!("Filtering bodies", "peer" => peer, "txs" => transactions.len(), "uncles" => uncles.len());
        if self.quit.is_fired() {
            return (Vec::new(), Vec::new());
        }
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::FilterBodies { peer: peer.to_string(), transactions, uncles, time, reply }).is_err() {
            return (Vec::new(), Vec::new());
        }
        tokio::select! {
            r = rx => r.unwrap_or_default(),
            _ = self.quit.wait() => (Vec::new(), Vec::new()),
        }
    }
}

fn abs_dist(number: u64, height: u64) -> i64 {
    number as i64 - height as i64
}

fn since(t: Option<SystemTime>) -> Instant {
    let el = t.and_then(|t| t.elapsed().ok()).unwrap_or_default();
    Instant::now().checked_sub(el).unwrap_or_else(Instant::now)
}

/// The state owned by the fetcher loop.
struct Loop {
    f: Arc<BlockFetcher>,
    rx: mpsc::UnboundedReceiver<Cmd>,

    // Announce states
    /// Per peer blockAnnounce counts to prevent memory exhaustion
    announces: HashMap<String, i64>,
    /// Announced blocks, scheduled for fetching
    announced: HashMap<Hash, Vec<BlockAnnounce>>,
    /// Announced blocks, currently fetching
    fetching: HashMap<Hash, BlockAnnounce>,
    /// Blocks with headers fetched, scheduled for body retrieval
    fetched: HashMap<Hash, Vec<BlockAnnounce>>,
    /// Blocks with headers, currently body-completing
    completing: HashMap<Hash, BlockAnnounce>,

    // Block cache
    /// Queue containing the import operations (block number sorted)
    queue: Prque<Arc<BlockOrHeaderInject>>,
    /// Per peer block counts to prevent memory exhaustion
    queues: HashMap<String, i64>,
    /// Set of already queued blocks (to dedup imports)
    queued: HashMap<Hash, Arc<BlockOrHeaderInject>>,
}

fn rand_index(n: usize) -> usize {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("random");
    (u64::from_le_bytes(b) % n as u64) as usize
}

impl Loop {
    fn new(f: Arc<BlockFetcher>, rx: mpsc::UnboundedReceiver<Cmd>) -> Loop {
        Loop {
            f,
            rx,
            announces: HashMap::new(),
            announced: HashMap::new(),
            fetching: HashMap::new(),
            fetched: HashMap::new(),
            completing: HashMap::new(),
            queue: Prque::new(None),
            queues: HashMap::new(),
            queued: HashMap::new(),
        }
    }

    /// Go `loop`: the main fetcher loop, checking and processing various notification events.
    async fn run(mut self) {
        // Iterate the block fetching until a quit is requested
        let mut fetch_timer = Timer::stopped();
        let mut complete_timer = Timer::stopped();
        // A delivered block whose number is beyond the chain head is queued until the chain
        // catches up. Nothing else necessarily wakes the loop when the head advances (e.g. a
        // block delivered while the downloader is still inserting a batch), so retry the queue
        // while anything is left in it.
        let mut queue_timer = Timer::stopped();
        let quit = self.f.quit.clone();
        let light = self.f.light;
        let m = metrics();

        loop {
            // Clean up any expired block fetches
            let expired: Vec<Hash> = self.fetching.iter().filter(|(_, a)| a.time.elapsed() > FETCH_TIMEOUT).map(|(h, _)| *h).collect();
            for hash in expired {
                self.forget_hash(&hash);
            }
            // Import any queued blocks that could potentially fit
            let height = (self.f.cb.chain_height)();
            while !self.queue.is_empty() {
                let op = self.queue.pop_item();
                let hash = op.hash();
                if let Some(h) = &self.f.hooks.queue_change {
                    h(hash, false);
                }
                // If too high up the chain or phase, continue later
                let number = op.number();
                if number > height + 1 {
                    self.queue.push(op, -(number as i64));
                    if let Some(h) = &self.f.hooks.queue_change {
                        h(hash, true);
                    }
                    break;
                }
                // Otherwise if fresh and still unknown, try and import
                if number + MAX_UNCLE_DIST < height || (light && (self.f.cb.get_header)(&hash).is_some()) || (!light && (self.f.cb.get_block)(&hash).is_some()) {
                    self.forget_block(&hash);
                    continue;
                }
                if light {
                    self.import_headers(&op.origin, op.header.clone().expect("header"));
                } else {
                    self.import_blocks(&op.origin, op.block.clone().expect("block"));
                }
            }
            if !self.queue.is_empty() {
                queue_timer.reset(Duration::from_millis(100));
            } else {
                queue_timer.stop();
            }
            // Wait for an outside event to occur
            tokio::select! {
                _ = quit.wait() => {
                    // BlockFetcher terminating, abort all operations
                    return;
                }
                _ = queue_timer.fired() => {
                    // Retry the queued deliveries that were still ahead of the chain head
                }
                cmd = self.rx.recv() => {
                    let Some(cmd) = cmd else { return };
                    match cmd {
                        Cmd::Notify(notification) => {
                            // A block was announced, make sure the peer isn't DOSing us
                            m.block_announce_in.mark(1);

                            let count = self.announces.get(&notification.origin).copied().unwrap_or(0) + 1;
                            if count as usize > HASH_LIMIT {
                                quorum_log::debug!("Peer exceeded outstanding announces", "peer" => notification.origin.as_str(), "limit" => HASH_LIMIT);
                                m.block_announce_dos.mark(1);
                                continue;
                            }
                            // If we have a valid block number, check that it's potentially useful
                            if notification.number > 0 {
                                let dist = abs_dist(notification.number, (self.f.cb.chain_height)());
                                if dist < -(MAX_UNCLE_DIST as i64) || dist > MAX_QUEUE_DIST as i64 {
                                    quorum_log::debug!("Peer discarded announcement", "peer" => notification.origin.as_str(), "number" => notification.number, "hash" => format!("{:x}", notification.hash), "distance" => dist);
                                    m.block_announce_drop.mark(1);
                                    continue;
                                }
                            }
                            // All is well, schedule the announce if block's not yet downloading
                            if self.fetching.contains_key(&notification.hash) {
                                continue;
                            }
                            if self.completing.contains_key(&notification.hash) {
                                continue;
                            }
                            // A block already queued for import (delivered or fetched earlier) must
                            // not be scheduled for retrieval again; it will be imported once its
                            // parent/chain position is available and then forgotten.
                            if self.queued.contains_key(&notification.hash) {
                                continue;
                            }
                            self.announces.insert(notification.origin.clone(), count);
                            let hash = notification.hash;
                            let list = self.announced.entry(hash).or_default();
                            list.push(notification);
                            if list.len() == 1 {
                                if let Some(h) = &self.f.hooks.announce_change {
                                    h(hash, true);
                                }
                            }
                            if self.announced.len() == 1 {
                                self.reschedule_fetch(&mut fetch_timer);
                            }
                        }

                        Cmd::Inject(op) => {
                            // A direct block insertion was requested, try and fill any pending gaps
                            m.block_broadcast_in.mark(1);

                            // Now only direct block injection is allowed, drop the header
                            // injection here silently if we receive.
                            if light {
                                continue;
                            }
                            self.enqueue(&op.origin, None, op.block);
                        }

                        Cmd::Done(hash) => {
                            // A pending import finished, remove all traces of the notification
                            self.forget_hash(&hash);
                            self.forget_block(&hash);
                        }

                        Cmd::FilterHeaders { peer, headers, time, reply } => {
                            self.filter_headers(&mut complete_timer, peer, headers, time, reply);
                        }

                        Cmd::FilterBodies { peer, transactions, uncles, time, reply } => {
                            self.filter_bodies(peer, transactions, uncles, time, reply);
                        }
                    }
                }
                _ = fetch_timer.fired() => {
                    fetch_timer.stop();
                    // At least one block's timer ran out, check for needing retrieval
                    let mut request: HashMap<String, Vec<Hash>> = HashMap::new();

                    let hashes: Vec<Hash> = self.announced.keys().copied().collect();
                    for hash in hashes {
                        let announces = self.announced.get(&hash).expect("announced").clone();
                        // In current LES protocol(les2/les3), only header announce is
                        // available, no need to wait too much time for header broadcast.
                        let timeout = if light { Duration::ZERO } else { ARRIVE_TIMEOUT - GATHER_SLACK };
                        if announces[0].time.elapsed() > timeout {
                            // Pick a random peer to retrieve from, reset all others
                            let announce = announces[rand_index(announces.len())].clone();
                            self.forget_hash(&hash);

                            // An announcement may have been scheduled before the block was queued
                            // for import; don't fetch what is already queued.
                            if self.queued.contains_key(&hash) {
                                continue;
                            }
                            // If the block still didn't arrive, queue for fetching
                            if (light && (self.f.cb.get_header)(&hash).is_none()) || (!light && (self.f.cb.get_block)(&hash).is_none()) {
                                request.entry(announce.origin.clone()).or_default().push(hash);
                                self.fetching.insert(hash, announce);
                            }
                        }
                    }
                    // Send out all block header requests
                    for (peer, hashes) in request {
                        quorum_log::trace!("Fetching scheduled headers", "peer" => peer.as_str(), "list" => format!("{hashes:?}"));

                        // Create a closure of the fetch and schedule in on a new thread
                        let fetch_header = self.fetching.get(&hashes[0]).expect("fetching").fetch_header.clone();
                        let hooks = self.f.hooks.clone();
                        tokio::spawn(async move {
                            if let Some(h) = &hooks.fetching {
                                h(&hashes);
                            }
                            for hash in hashes {
                                m.header_fetch.mark(1);
                                let _ = fetch_header(hash).await; // Suboptimal, but protocol doesn't allow batch header retrievals
                            }
                        });
                    }
                    // Schedule the next fetch if blocks are still pending
                    self.reschedule_fetch(&mut fetch_timer);
                }
                _ = complete_timer.fired() => {
                    complete_timer.stop();
                    // At least one header's timer ran out, retrieve everything
                    let mut request: HashMap<String, Vec<Hash>> = HashMap::new();

                    let hashes: Vec<Hash> = self.fetched.keys().copied().collect();
                    for hash in hashes {
                        let announces = self.fetched.get(&hash).expect("fetched").clone();
                        // Pick a random peer to retrieve from, reset all others
                        let announce = announces[rand_index(announces.len())].clone();
                        self.forget_hash(&hash);

                        // If the block still didn't arrive, queue for completion
                        if (self.f.cb.get_block)(&hash).is_none() {
                            request.entry(announce.origin.clone()).or_default().push(hash);
                            self.completing.insert(hash, announce);
                        }
                    }
                    // Send out all block body requests
                    for (peer, hashes) in request {
                        quorum_log::trace!("Fetching scheduled bodies", "peer" => peer.as_str(), "list" => format!("{hashes:?}"));

                        // Create a closure of the fetch and schedule in on a new thread
                        if let Some(h) = &self.f.hooks.completing {
                            h(&hashes);
                        }
                        m.body_fetch.mark(hashes.len() as i64);
                        let fetch_bodies = self.completing.get(&hashes[0]).expect("completing").fetch_bodies.clone();
                        tokio::spawn(async move {
                            let _ = fetch_bodies(hashes).await;
                        });
                    }
                    // Schedule the next fetch if blocks are still pending
                    self.reschedule_complete(&mut complete_timer);
                }
            }
        }
    }

    /// The `headerFilter` case of the loop: headers arrived from a remote peer. Extract those
    /// that were explicitly requested by the fetcher, and return everything else so it's
    /// delivered to other parts of the system.
    fn filter_headers(&mut self, complete_timer: &mut Timer, peer: String, headers: Vec<Arc<Header>>, time: Instant, reply: oneshot::Sender<Vec<Arc<Header>>>) {
        let m = metrics();
        let light = self.f.light;
        m.header_filter_in.mark(headers.len() as i64);

        // Split the batch of headers into unknown ones (to return to the caller), known
        // incomplete ones (requiring body retrievals) and completed blocks.
        let mut unknown: Vec<Arc<Header>> = Vec::new();
        let mut incomplete: Vec<BlockAnnounce> = Vec::new();
        let mut complete: Vec<Arc<Block>> = Vec::new();
        let mut light_headers: Vec<BlockAnnounce> = Vec::new();
        for header in headers {
            let hash = header.hash();

            // Filter fetcher-requested headers from other synchronisation algorithms
            let matches = matches!(self.fetching.get(&hash), Some(a) if a.origin == peer)
                && !self.fetched.contains_key(&hash)
                && !self.completing.contains_key(&hash)
                && !self.queued.contains_key(&hash);
            if matches {
                let announce = self.fetching.get(&hash).expect("fetching").clone();
                // If the delivered header does not match the promised number, drop the announcer
                if header.number.as_limbs()[0] != announce.number {
                    quorum_log::trace!("Invalid block number fetched", "peer" => announce.origin.as_str(), "hash" => format!("{hash:x}"), "announced" => announce.number, "provided" => header.number.to_string());
                    (self.f.cb.drop_peer)(&announce.origin);
                    self.forget_hash(&hash);
                    continue;
                }
                // Collect all headers only if we are running in light mode and the headers
                // are not imported by other means.
                if light {
                    if (self.f.cb.get_header)(&hash).is_none() {
                        let mut a = announce;
                        a.header = Some(header.clone());
                        light_headers.push(a);
                    }
                    self.forget_hash(&hash);
                    continue;
                }
                // Only keep if not imported by other means
                if (self.f.cb.get_block)(&hash).is_none() {
                    let a = self.fetching.get_mut(&hash).expect("fetching");
                    a.header = Some(header.clone());
                    a.time = time;
                    let announce = a.clone();

                    // If the block is empty (header only), short circuit into the final import queue
                    if header.tx_hash == EMPTY_ROOT_HASH && header.uncle_hash == EMPTY_UNCLE_HASH {
                        quorum_log::trace!("Block empty, skipping body retrieval", "peer" => announce.origin.as_str(), "number" => header.number.to_string(), "hash" => format!("{hash:x}"));

                        let mut block = Block::new_with_header(&header);
                        block.received_at = Some(SystemTime::now().checked_sub(time.elapsed()).unwrap_or_else(SystemTime::now));

                        complete.push(Arc::new(block));
                        self.completing.insert(hash, announce);
                        continue;
                    }
                    // Otherwise add to the list of blocks needing completion
                    incomplete.push(announce);
                } else {
                    quorum_log::trace!("Block already imported, discarding header", "peer" => announce.origin.as_str(), "number" => header.number.to_string(), "hash" => format!("{hash:x}"));
                    self.forget_hash(&hash);
                }
            } else {
                // BlockFetcher doesn't know about it, add to the return list
                unknown.push(header);
            }
        }
        m.header_filter_out.mark(unknown.len() as i64);
        let _ = reply.send(unknown);

        // Schedule the retrieved headers for body completion
        for announce in incomplete {
            let hash = announce.header.as_ref().expect("header").hash();
            if self.completing.contains_key(&hash) {
                continue;
            }
            self.fetched.entry(hash).or_default().push(announce);
            if self.fetched.len() == 1 {
                self.reschedule_complete(complete_timer);
            }
        }
        // Schedule the header for light fetcher import
        for announce in light_headers {
            self.enqueue(&announce.origin.clone(), announce.header.clone(), None);
        }
        // Schedule the header-only blocks for import
        for block in complete {
            if let Some(announce) = self.completing.get(&block.hash()).cloned() {
                self.enqueue(&announce.origin, None, Some(block));
            }
        }
    }

    /// The `bodyFilter` case of the loop: block bodies arrived, extract any explicitly
    /// requested blocks, return the rest.
    fn filter_bodies(&mut self, peer: String, mut transactions: Vec<Vec<Arc<Transaction>>>, mut uncles: Vec<Vec<Header>>, time: Instant, reply: oneshot::Sender<(Vec<Vec<Arc<Transaction>>>, Vec<Vec<Header>>)>) {
        let m = metrics();
        m.body_filter_in.mark(transactions.len() as i64);
        let mut blocks: Vec<Arc<Block>> = Vec::new();
        // abort early if there's nothing explicitly requested
        if !self.completing.is_empty() {
            let mut i = 0usize;
            while i < transactions.len() && i < uncles.len() {
                // Match up a body to any possible completion request
                let mut matched = false;
                let mut uncle_hash: Option<Hash> = None; // calculated lazily and reused
                let mut txn_hash: Option<Hash> = None; // calculated lazily and reused

                let completing: Vec<(Hash, BlockAnnounce)> = self.completing.iter().map(|(h, a)| (*h, a.clone())).collect();
                for (hash, announce) in completing {
                    if self.queued.contains_key(&hash) || announce.origin != peer {
                        continue;
                    }
                    let header = announce.header.as_ref().expect("completing header");
                    let uh = *uncle_hash.get_or_insert_with(|| calc_uncle_hash(&uncles[i]));
                    if uh != header.uncle_hash {
                        continue;
                    }
                    let th = *txn_hash.get_or_insert_with(|| derive_sha(&transactions[i][..], &mut StackTrie::new(None)));
                    if th != header.tx_hash {
                        continue;
                    }
                    // Mark the body matched, reassemble if still unknown
                    matched = true;
                    if (self.f.cb.get_block)(&hash).is_none() {
                        let mut block = Block::new_with_header(header).with_body(&transactions[i], &uncles[i]);
                        block.received_at = Some(SystemTime::now().checked_sub(time.elapsed()).unwrap_or_else(SystemTime::now));
                        blocks.push(Arc::new(block));
                    } else {
                        self.forget_hash(&hash);
                    }
                }
                if matched {
                    transactions.remove(i);
                    uncles.remove(i);
                    continue;
                }
                i += 1;
            }
        }
        m.body_filter_out.mark(transactions.len() as i64);
        let _ = reply.send((transactions, uncles));

        // Schedule the retrieved blocks for ordered import
        for block in blocks {
            if let Some(announce) = self.completing.get(&block.hash()).cloned() {
                self.enqueue(&announce.origin, None, Some(block));
            }
        }
    }

    /// Go `rescheduleFetch`: resets the specified fetch timer to the next blockAnnounce
    /// timeout.
    fn reschedule_fetch(&self, fetch: &mut Timer) {
        // Short circuit if no blocks are announced
        if self.announced.is_empty() {
            return;
        }
        // Schedule announcement retrieval quickly for light mode since server won't send any
        // headers to client.
        if self.f.light {
            fetch.reset(LIGHT_TIMEOUT);
            return;
        }
        // Otherwise find the earliest expiring announcement
        let mut earliest = Instant::now();
        for announces in self.announced.values() {
            if earliest > announces[0].time {
                earliest = announces[0].time;
            }
        }
        fetch.reset(ARRIVE_TIMEOUT.saturating_sub(earliest.elapsed()));
    }

    /// Go `rescheduleComplete`: resets the specified completion timer to the next fetch
    /// timeout.
    fn reschedule_complete(&self, complete: &mut Timer) {
        // Short circuit if no headers are fetched
        if self.fetched.is_empty() {
            return;
        }
        // Otherwise find the earliest expiring announcement
        let mut earliest = Instant::now();
        for announces in self.fetched.values() {
            if earliest > announces[0].time {
                earliest = announces[0].time;
            }
        }
        complete.reset(GATHER_SLACK.saturating_sub(earliest.elapsed()));
    }

    /// Go `enqueue`: schedules a new header or block import operation, if the component to be
    /// imported has not yet been seen.
    fn enqueue(&mut self, peer: &str, header: Option<Arc<Header>>, block: Option<Arc<Block>>) {
        let m = metrics();
        let (hash, number) = match &header {
            Some(h) => (h.hash(), h.number.as_limbs()[0]),
            None => {
                let b = block.as_ref().expect("block");
                (b.hash(), b.number_u64())
            }
        };
        // Ensure the peer isn't DOSing us
        let count = self.queues.get(peer).copied().unwrap_or(0) + 1;
        if count as usize > BLOCK_LIMIT {
            quorum_log::debug!("Discarded delivered header or block, exceeded allowance", "peer" => peer, "number" => number, "hash" => format!("{hash:x}"), "limit" => BLOCK_LIMIT);
            m.block_broadcast_dos.mark(1);
            self.forget_hash(&hash);
            return;
        }
        // Discard any past or too distant blocks
        let dist = abs_dist(number, (self.f.cb.chain_height)());
        if dist < -(MAX_UNCLE_DIST as i64) || dist > MAX_QUEUE_DIST as i64 {
            quorum_log::debug!("Discarded delivered header or block, too far away", "peer" => peer, "number" => number, "hash" => format!("{hash:x}"), "distance" => dist);
            m.block_broadcast_drop.mark(1);
            self.forget_hash(&hash);
            return;
        }
        // Schedule the block for future importing
        if !self.queued.contains_key(&hash) {
            let op = Arc::new(BlockOrHeaderInject { origin: peer.to_string(), header, block });
            self.queues.insert(peer.to_string(), count);
            self.queued.insert(hash, op.clone());
            self.queue.push(op, -(number as i64));
            if let Some(h) = &self.f.hooks.queue_change {
                h(hash, true);
            }
            quorum_log::debug!("Queued delivered header or block", "peer" => peer, "number" => number, "hash" => format!("{hash:x}"), "queued" => self.queue.len());
        }
    }

    /// Go `importHeaders`: spawns a new task to run a header insertion into the chain.
    fn import_headers(&self, peer: &str, header: Arc<Header>) {
        let hash = header.hash();
        quorum_log::debug!("Importing propagated header", "peer" => peer, "number" => header.number.to_string(), "hash" => format!("{hash:x}"));

        let f = self.f.clone();
        let peer = peer.to_string();
        tokio::spawn(async move {
            let done = f.tx.clone();
            let _done = DoneGuard { tx: done, hash };
            let f2 = f.clone();
            let peer2 = peer.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let f = f2;
                let peer = peer2;
                // If the parent's unknown, abort insertion
                if (f.cb.get_header)(&header.parent_hash).is_none() {
                    quorum_log::debug!("Unknown parent of propagated header", "peer" => peer.as_str(), "number" => header.number.to_string(), "hash" => format!("{hash:x}"), "parent" => format!("{:x}", header.parent_hash));
                    return;
                }
                // Validate the header and if something went wrong, drop the peer
                match (f.cb.verify_header)(&header) {
                    Ok(()) | Err(ConsensusError::FutureBlock) => {}
                    Err(err) => {
                        quorum_log::debug!("Propagated header verification failed", "peer" => peer.as_str(), "number" => header.number.to_string(), "hash" => format!("{hash:x}"), "err" => err.to_string());
                        (f.cb.drop_peer)(&peer);
                        return;
                    }
                }
                // Run the actual import and log any issues
                if let (_, Err(err)) = (f.cb.insert_headers)(vec![header.clone()]) {
                    quorum_log::debug!("Propagated header import failed", "peer" => peer.as_str(), "number" => header.number.to_string(), "hash" => format!("{hash:x}"), "err" => err);
                    return;
                }
                // Invoke the testing hook if needed
                if let Some(h) = &f.hooks.imported {
                    h(Some(&header), None);
                }
            })
            .await;
        });
    }

    /// Go `importBlocks`: spawns a new task to run a block insertion into the chain.
    fn import_blocks(&self, peer: &str, block: Arc<Block>) {
        let hash = block.hash();

        // Run the import on a new thread
        quorum_log::debug!("Importing propagated block", "peer" => peer, "number" => block.number_u64(), "hash" => format!("{hash:x}"));
        let f = self.f.clone();
        let peer = peer.to_string();
        tokio::spawn(async move {
            let _done = DoneGuard { tx: f.tx.clone(), hash };
            let f2 = f.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let f = f2;
                // If the parent's unknown, abort insertion
                if (f.cb.get_block)(&block.parent_hash()).is_none() {
                    quorum_log::debug!("Unknown parent of propagated block", "peer" => peer.as_str(), "number" => block.number_u64(), "hash" => format!("{hash:x}"), "parent" => format!("{:x}", block.parent_hash()));
                    return;
                }
                // Quickly validate the header and propagate the block if it passes
                match (f.cb.verify_header)(&block.header()) {
                    Ok(()) => {
                        // All ok, quickly propagate to our peers
                        metrics().block_broadcast_out.update_since(since(block.received_at));
                        let (bb, b) = (f.cb.broadcast_block.clone(), block.clone());
                        std::thread::spawn(move || bb(b, true));
                    }
                    Err(ConsensusError::FutureBlock) => {
                        // Weird future block, don't fail, but neither propagate
                    }
                    Err(err) => {
                        // Something went very wrong, drop the peer
                        quorum_log::debug!("Propagated block verification failed", "peer" => peer.as_str(), "number" => block.number_u64(), "hash" => format!("{hash:x}"), "err" => err.to_string());
                        (f.cb.drop_peer)(&peer);
                        return;
                    }
                }
                // Run the actual import and log any issues
                if let (_, Err(err)) = (f.cb.insert_chain)(vec![block.clone()]) {
                    quorum_log::debug!("Propagated block import failed", "peer" => peer.as_str(), "number" => block.number_u64(), "hash" => format!("{hash:x}"), "err" => err);
                    return;
                }
                // If import succeeded, broadcast the block
                metrics().block_announce_out.update_since(since(block.received_at));
                let (bb, b) = (f.cb.broadcast_block.clone(), block.clone());
                std::thread::spawn(move || bb(b, false));

                // Invoke the testing hook if needed
                if let Some(h) = &f.hooks.imported {
                    h(None, Some(&block));
                }
            })
            .await;
        });
    }

    /// Go `forgetHash`: removes all traces of a block announcement from the fetcher's
    /// internal state.
    fn forget_hash(&mut self, hash: &Hash) {
        // Remove all pending announces and decrement DOS counters
        if let Some(list) = self.announced.remove(hash) {
            for announce in &list {
                self.dec_announce(&announce.origin);
            }
        }
        if let Some(h) = &self.f.hooks.announce_change {
            h(*hash, false);
        }
        // Remove any pending fetches and decrement the DOS counters
        if let Some(announce) = self.fetching.remove(hash) {
            self.dec_announce(&announce.origin);
        }
        // Remove any pending completion requests and decrement the DOS counters
        if let Some(list) = self.fetched.remove(hash) {
            for announce in &list {
                self.dec_announce(&announce.origin);
            }
        }
        // Remove any pending completions and decrement the DOS counters
        if let Some(announce) = self.completing.remove(hash) {
            self.dec_announce(&announce.origin);
        }
    }

    fn dec_announce(&mut self, origin: &str) {
        let c = self.announces.entry(origin.to_string()).or_insert(0);
        *c -= 1;
        if *c <= 0 {
            self.announces.remove(origin);
        }
    }

    /// Go `forgetBlock`: removes all traces of a queued block from the fetcher's internal
    /// state.
    fn forget_block(&mut self, hash: &Hash) {
        if let Some(insert) = self.queued.remove(hash) {
            let c = self.queues.entry(insert.origin.clone()).or_insert(0);
            *c -= 1;
            if *c == 0 {
                self.queues.remove(&insert.origin);
            }
        }
    }
}

/// Go `defer func() { f.done <- hash }()`: reports the finished import on drop.
struct DoneGuard {
    tx: mpsc::UnboundedSender<Cmd>,
    hash: Hash,
}

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Done(self.hash));
    }
}
