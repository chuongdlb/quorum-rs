//! Port of `eth/fetcher/tx_fetcher.go`.
//!
//! The fetcher loop is a tokio task owning the tracking state behind a mutex that is only held
//! while an event is processed (tests inspect it between events). Go's `mclock` simulated clock
//! maps to tokio's pausable clock (`tokio::time::Instant`).

use super::block_fetcher::Terminated;
use quorum_common::Hash;
use quorum_core::error::Error as CoreError;
use quorum_metrics::{new_registered_gauge, new_registered_meter, Gauge, Meter};
use quorum_p2p::util::{BoxFuture, Signal};
use quorum_types::Transaction;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Instant};

/// The maximum number of unique transaction a peer can announce in a short time.
pub const MAX_TX_ANNOUNCES: usize = 4096;

/// The maximum transaction number can be fetched in one request. The rationale to pick 256 is:
///   - In eth protocol, the softResponseLimit is 2MB. Nowadays according to Etherscan the
///     average transaction size is around 200B, so in theory we can include lots of
///     transaction in a single protocol packet.
///   - However the maximum size of a single transaction is raised to 128KB, so pick a middle
///     value here to ensure we can maximize the efficiency of the retrieval and response size
///     overflow won't happen in most cases.
pub const MAX_TX_RETRIEVALS: usize = 256;

/// The size of the underpriced transaction set that is used to track recent transactions that
/// have been dropped so we don't re-request them.
pub const MAX_TX_UNDERPRICED_SET_SIZE: usize = 32768;

/// The time allowance before an announced transaction is explicitly requested.
pub const TX_ARRIVE_TIMEOUT: Duration = Duration::from_millis(500);

/// The interval used to collate almost-expired announces with network fetches.
pub const TX_GATHER_SLACK: Duration = Duration::from_millis(100);

/// The maximum allotted time to return an explicitly requested transaction.
pub const TX_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

struct Metrics {
    announce_in: Arc<dyn Meter>,
    announce_known: Arc<dyn Meter>,
    announce_underpriced: Arc<dyn Meter>,
    announce_dos: Arc<dyn Meter>,
    broadcast_in: Arc<dyn Meter>,
    broadcast_known: Arc<dyn Meter>,
    broadcast_underpriced: Arc<dyn Meter>,
    broadcast_other_reject: Arc<dyn Meter>,
    request_out: Arc<dyn Meter>,
    request_fail: Arc<dyn Meter>,
    request_done: Arc<dyn Meter>,
    request_timeout: Arc<dyn Meter>,
    reply_in: Arc<dyn Meter>,
    reply_known: Arc<dyn Meter>,
    reply_underpriced: Arc<dyn Meter>,
    reply_other_reject: Arc<dyn Meter>,
    waiting_peers: Arc<dyn Gauge>,
    waiting_hashes: Arc<dyn Gauge>,
    queueing_peers: Arc<dyn Gauge>,
    queueing_hashes: Arc<dyn Gauge>,
    fetching_peers: Arc<dyn Gauge>,
    fetching_hashes: Arc<dyn Gauge>,
}

fn metrics() -> &'static Metrics {
    static M: OnceLock<Metrics> = OnceLock::new();
    M.get_or_init(|| Metrics {
        announce_in: new_registered_meter("eth/fetcher/transaction/announces/in", None),
        announce_known: new_registered_meter("eth/fetcher/transaction/announces/known", None),
        announce_underpriced: new_registered_meter("eth/fetcher/transaction/announces/underpriced", None),
        announce_dos: new_registered_meter("eth/fetcher/transaction/announces/dos", None),
        broadcast_in: new_registered_meter("eth/fetcher/transaction/broadcasts/in", None),
        broadcast_known: new_registered_meter("eth/fetcher/transaction/broadcasts/known", None),
        broadcast_underpriced: new_registered_meter("eth/fetcher/transaction/broadcasts/underpriced", None),
        broadcast_other_reject: new_registered_meter("eth/fetcher/transaction/broadcasts/otherreject", None),
        request_out: new_registered_meter("eth/fetcher/transaction/request/out", None),
        request_fail: new_registered_meter("eth/fetcher/transaction/request/fail", None),
        request_done: new_registered_meter("eth/fetcher/transaction/request/done", None),
        request_timeout: new_registered_meter("eth/fetcher/transaction/request/timeout", None),
        reply_in: new_registered_meter("eth/fetcher/transaction/replies/in", None),
        reply_known: new_registered_meter("eth/fetcher/transaction/replies/known", None),
        reply_underpriced: new_registered_meter("eth/fetcher/transaction/replies/underpriced", None),
        reply_other_reject: new_registered_meter("eth/fetcher/transaction/replies/otherreject", None),
        waiting_peers: new_registered_gauge("eth/fetcher/transaction/waiting/peers", None),
        waiting_hashes: new_registered_gauge("eth/fetcher/transaction/waiting/hashes", None),
        queueing_peers: new_registered_gauge("eth/fetcher/transaction/queueing/peers", None),
        queueing_hashes: new_registered_gauge("eth/fetcher/transaction/queueing/hashes", None),
        fetching_peers: new_registered_gauge("eth/fetcher/transaction/fetching/peers", None),
        fetching_hashes: new_registered_gauge("eth/fetcher/transaction/fetching/hashes", None),
    })
}

/// Go `txAnnounce`: the notification of the availability of a batch of new transactions in the
/// network.
struct TxAnnounce {
    /// Identifier of the peer originating the notification
    origin: String,
    /// Batch of transaction hashes being announced
    hashes: Vec<Hash>,
}

/// Go `txRequest`: an in-flight transaction retrieval request destined to a specific peers.
#[derive(Clone, Debug)]
pub struct TxRequest {
    /// Transactions having been requested (empty/None once the request timed out: dangling)
    pub hashes: Option<Vec<Hash>>,
    /// Deliveries by someone else (don't re-request)
    pub stolen: Option<HashSet<Hash>>,
    /// Timestamp of the request
    pub time: Instant,
}

/// Go `txDelivery`: the notification that a batch of transactions have been added to the pool
/// and should be untracked.
struct TxDelivery {
    /// Identifier of the peer originating the notification
    origin: String,
    /// Batch of transaction hashes having been delivered
    hashes: Vec<Hash>,
    /// Whether this is a direct reply or a broadcast
    direct: bool,
}

enum Cmd {
    Notify(TxAnnounce),
    Cleanup(TxDelivery),
    /// A peer disconnected
    Drop(String),
}

type PeerSet = HashSet<String>;
type HashSetT = HashSet<Hash>;

/// The tracking maps of the fetcher (public for the tests, which inspect them).
#[derive(Default)]
pub struct TxFetcherState {
    // Stage 1: Waiting lists for newly discovered transactions that might be broadcast without
    // needing explicit request/reply round trips.
    /// Transactions waiting for an potential broadcast
    pub waitlist: HashMap<Hash, PeerSet>,
    /// Timestamps when transactions were added to the waitlist
    pub waittime: HashMap<Hash, Instant>,
    /// Waiting announcement sgroupped by peer (DoS protection)
    pub waitslots: HashMap<String, HashSetT>,

    // Stage 2: Queue of transactions that waiting to be allocated to some peer to be retrieved
    // directly.
    /// Set of announced transactions, grouped by origin peer
    pub announces: HashMap<String, HashSetT>,
    /// Set of download locations, grouped by transaction hash
    pub announced: HashMap<Hash, PeerSet>,

    // Stage 3: Set of transactions currently being retrieved, some which may be fulfilled and
    // some rescheduled. Note, this step shares 'announces' from the previous stage to avoid
    // having to duplicate (need it for DoS checks).
    /// Transaction set currently being retrieved
    pub fetching: HashMap<Hash, String>,
    /// In-flight transaction retrievals
    pub requests: HashMap<String, TxRequest>,
    /// In-flight transaction alternate origins if retrieval fails
    pub alternates: HashMap<Hash, PeerSet>,
}

/// A source of (soft) randomness for the iteration order, replacing map ranges in the tests.
pub type TxFetcherRand = Box<dyn FnMut(usize) -> usize + Send>;

/// Go `hasTx`: retrieves a tx from the local txpool.
pub type HasTxFn = Arc<dyn Fn(&Hash) -> bool + Send + Sync>;
/// Go `addTxs`: inserts a batch of transactions into the local txpool.
pub type AddTxsFn = Arc<dyn Fn(Vec<Arc<Transaction>>) -> Vec<Result<(), CoreError>> + Send + Sync>;
/// Go `fetchTxs`: retrieves a set of txs from a remote peer.
pub type FetchTxsFn = Arc<dyn Fn(&str, Vec<Hash>) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// Go `TxFetcher`: responsible for retrieving new transaction based on announcements.
///
/// The fetcher operates in 3 stages:
///   - Transactions that are newly discovered are moved into a wait list.
///   - After ~500ms passes, transactions from the wait list that have not been broadcast to us
///     in whole are moved into a queueing area.
///   - When a connected peer doesn't have in-flight retrieval requests, any transaction queued
///     up (and announced by the peer) are allocated to the peer and moved into a fetching
///     status until it's fulfilled or fails.
///
/// The invariants of the fetcher are:
///   - Each tracked transaction (hash) must only be present in one of the three stages. This
///     ensures that the fetcher operates akin to a finite state automata and there's do data
///     leak.
///   - Each peer that announced transactions may be scheduled retrievals, but only ever one
///     concurrently. This ensures we can immediately know what is missing from a reply and
///     reschedule it.
pub struct TxFetcher {
    tx: mpsc::UnboundedSender<Cmd>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<Cmd>>>,
    quit: Signal,

    /// Transactions discarded as too cheap (don't re-fetch)
    underpriced: Mutex<HashSet<Hash>>,

    /// The tracking maps
    pub state: Arc<Mutex<TxFetcherState>>,

    // Callbacks
    has_tx: HasTxFn,
    add_txs: AddTxsFn,
    fetch_txs: FetchTxsFn,

    /// Notification channel when the fetcher loop iterates (tests)
    step: Mutex<Option<mpsc::UnboundedSender<()>>>,
    /// Randomizer to use in tests instead of map range loops (soft-random)
    rand: Mutex<Option<TxFetcherRand>>,
    /// Go's mutable `txFetchTimeout` variable (tests lower/raise it)
    fetch_timeout: Mutex<Duration>,
}

impl TxFetcher {
    /// Go `NewTxFetcher`: creates a transaction fetcher to retrieve transaction based on hash
    /// announcements.
    pub fn new(has_tx: HasTxFn, add_txs: AddTxsFn, fetch_txs: FetchTxsFn) -> Arc<TxFetcher> {
        let (tx, rx) = mpsc::unbounded_channel();
        Arc::new(TxFetcher {
            tx,
            rx: Mutex::new(Some(rx)),
            quit: Signal::new(),
            underpriced: Mutex::new(HashSet::new()),
            state: Arc::new(Mutex::new(TxFetcherState::default())),
            has_tx,
            add_txs,
            fetch_txs,
            step: Mutex::new(None),
            rand: Mutex::new(None),
            fetch_timeout: Mutex::new(TX_FETCH_TIMEOUT),
        })
    }

    /// Go `NewTxFetcherForTests`' non-clock parts: installs the step notifier and the
    /// deterministic randomizer (the clock is tokio's, pause it in tests).
    pub fn set_test_hooks(&self, step: mpsc::UnboundedSender<()>, rand: TxFetcherRand) {
        *self.step.lock().unwrap() = Some(step);
        *self.rand.lock().unwrap() = Some(rand);
    }

    /// Overrides the maximum allotted time to return an explicitly requested transaction (Go
    /// tests assign `txFetchTimeout`).
    pub fn set_fetch_timeout(&self, d: Duration) {
        *self.fetch_timeout.lock().unwrap() = d;
    }

    fn fetch_timeout(&self) -> Duration {
        *self.fetch_timeout.lock().unwrap()
    }

    /// Number of entries in the underpriced set (Go `underpriced.Cardinality()`).
    pub fn underpriced_len(&self) -> usize {
        self.underpriced.lock().unwrap().len()
    }

    /// Go `Notify`: announces the fetcher of the potential availability of a new batch of
    /// transactions in the network.
    pub fn notify(&self, peer: &str, hashes: &[Hash]) -> Result<(), Terminated> {
        // Keep track of all the announced transactions
        metrics().announce_in.mark(hashes.len() as i64);

        // Skip any transaction announcements that we already know of, or that we've
        // previously marked as cheap and discarded. This check is of course racey, because
        // multiple concurrent notifies will still manage to pass it, but it's still valuable
        // to check here because it runs concurrent  to the internal loop, so anything caught
        // here is time saved internally.
        let mut unknowns = Vec::with_capacity(hashes.len());
        let (mut duplicate, mut underpriced) = (0i64, 0i64);
        for hash in hashes {
            if (self.has_tx)(hash) {
                duplicate += 1;
            } else if self.underpriced.lock().unwrap().contains(hash) {
                underpriced += 1;
            } else {
                unknowns.push(*hash);
            }
        }
        metrics().announce_known.mark(duplicate);
        metrics().announce_underpriced.mark(underpriced);

        // If anything's left to announce, push it into the internal loop
        if unknowns.is_empty() {
            return Ok(());
        }
        if self.quit.is_fired() {
            return Err(Terminated);
        }
        self.tx.send(Cmd::Notify(TxAnnounce { origin: peer.to_string(), hashes: unknowns })).map_err(|_| Terminated)
    }

    /// Go `Enqueue`: imports a batch of received transaction into the transaction pool and the
    /// fetcher. This method may be called by both transaction broadcasts and direct request
    /// replies. The differentiation is important so the fetcher can re-shedule missing
    /// transactions as soon as possible.
    pub fn enqueue(&self, peer: &str, txs: Vec<Arc<Transaction>>, direct: bool) -> Result<(), Terminated> {
        let m = metrics();
        // Keep track of all the propagated transactions
        if direct {
            m.reply_in.mark(txs.len() as i64);
        } else {
            m.broadcast_in.mark(txs.len() as i64);
        }
        // Push all the transactions into the pool, tracking underpriced ones to avoid
        // re-requesting them and dropping the peer in case of malicious transfers.
        let mut added = Vec::with_capacity(txs.len());
        let (mut duplicate, mut underpriced, mut otherreject) = (0i64, 0i64, 0i64);
        let errs = (self.add_txs)(txs.clone());
        for (i, err) in errs.iter().enumerate() {
            if let Err(err) = err {
                // Track the transaction hash if the price is too low for us. Avoid
                // re-request this transaction when we receive another announcement.
                if matches!(err, CoreError::Underpriced | CoreError::ReplaceUnderpriced) {
                    let mut set = self.underpriced.lock().unwrap();
                    while set.len() >= MAX_TX_UNDERPRICED_SET_SIZE {
                        let victim = *set.iter().next().expect("non-empty");
                        set.remove(&victim);
                    }
                    set.insert(txs[i].hash());
                }
                // Track a few interesting failure types
                match err {
                    CoreError::AlreadyKnown => duplicate += 1,
                    CoreError::Underpriced | CoreError::ReplaceUnderpriced => underpriced += 1,
                    _ => otherreject += 1,
                }
            }
            added.push(txs[i].hash());
        }
        if direct {
            m.reply_known.mark(duplicate);
            m.reply_underpriced.mark(underpriced);
            m.reply_other_reject.mark(otherreject);
        } else {
            m.broadcast_known.mark(duplicate);
            m.broadcast_underpriced.mark(underpriced);
            m.broadcast_other_reject.mark(otherreject);
        }
        if self.quit.is_fired() {
            return Err(Terminated);
        }
        self.tx.send(Cmd::Cleanup(TxDelivery { origin: peer.to_string(), hashes: added, direct })).map_err(|_| Terminated)
    }

    /// Go `Drop`: should be called when a peer disconnects. It cleans up all the internal data
    /// structures of the given node.
    pub fn drop_peer(&self, peer: &str) -> Result<(), Terminated> {
        if self.quit.is_fired() {
            return Err(Terminated);
        }
        self.tx.send(Cmd::Drop(peer.to_string())).map_err(|_| Terminated)
    }

    /// Go `Start`: boots up the announcement based synchroniser, accepting and processing hash
    /// notifications and block fetches until termination requested.
    pub fn start(self: &Arc<Self>) {
        let rx = self.rx.lock().unwrap().take().expect("tx fetcher started twice");
        tokio::spawn(self.clone().run(rx));
    }

    /// Go `Stop`: terminates the announcement based synchroniser, canceling all pending
    /// operations.
    pub fn stop(&self) {
        self.quit.fire();
    }

    async fn run(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
        let mut wait_timer: Option<Instant> = None;
        let mut timeout_timer: Option<Instant> = None;
        let quit = self.quit.clone();
        let m = metrics();

        // Never fires (a deadline far in the future) when the timer is not armed.
        fn deadline(t: Option<Instant>) -> Instant {
            t.unwrap_or_else(|| Instant::now() + Duration::from_secs(86400 * 365))
        }

        loop {
            enum Ev {
                Cmd(Cmd),
                WaitTrigger,
                TimeoutTrigger,
                Quit,
            }
            let ev = tokio::select! {
                cmd = rx.recv() => match cmd { Some(c) => Ev::Cmd(c), None => Ev::Quit },
                _ = sleep_until(deadline(wait_timer)), if wait_timer.is_some() => Ev::WaitTrigger,
                _ = sleep_until(deadline(timeout_timer)), if timeout_timer.is_some() => Ev::TimeoutTrigger,
                _ = quit.wait() => Ev::Quit,
            };
            let state_arc = self.state.clone();
            let mut st = state_arc.lock().unwrap();
            match ev {
                Ev::Quit => return,
                Ev::Cmd(Cmd::Notify(mut ann)) => {
                    // Drop part of the new announcements if there are too many accumulated.
                    // Note, we could but do not filter already known transactions here as the
                    // probability of something arriving between this call and the pre-filter
                    // outside is essentially zero.
                    let used = st.waitslots.get(&ann.origin).map_or(0, |s| s.len()) + st.announces.get(&ann.origin).map_or(0, |s| s.len());
                    if used >= MAX_TX_ANNOUNCES {
                        // This can happen if a set of transactions are requested but not all
                        // fulfilled, so the remainder are rescheduled without the cap check.
                        // Should be fine as the limit is in the thousands and the request size
                        // in the hundreds.
                        m.announce_dos.mark(ann.hashes.len() as i64);
                    } else {
                        let want = used + ann.hashes.len();
                        if want > MAX_TX_ANNOUNCES {
                            m.announce_dos.mark((want - MAX_TX_ANNOUNCES) as i64);
                            ann.hashes.truncate(want - MAX_TX_ANNOUNCES);
                        }
                        // All is well, schedule the remainder of the transactions
                        let idle_wait = st.waittime.is_empty();
                        let old_peer = st.announces.contains_key(&ann.origin);

                        for hash in &ann.hashes {
                            // If the transaction is already downloading, add it to the list of
                            // possible alternates (in case the current retrieval fails) and
                            // also account it for the peer.
                            if let Some(alts) = st.alternates.get_mut(hash) {
                                alts.insert(ann.origin.clone());

                                // Stage 2 and 3 share the set of origins per tx
                                st.announces.entry(ann.origin.clone()).or_default().insert(*hash);
                                continue;
                            }
                            // If the transaction is not downloading, but is already queued from
                            // a different peer, track it for the new peer too.
                            if let Some(a) = st.announced.get_mut(hash) {
                                a.insert(ann.origin.clone());

                                // Stage 2 and 3 share the set of origins per tx
                                st.announces.entry(ann.origin.clone()).or_default().insert(*hash);
                                continue;
                            }
                            // If the transaction is already known to the fetcher, but not yet
                            // downloading, add the peer as an alternate origin in the waiting
                            // list.
                            if let Some(w) = st.waitlist.get_mut(hash) {
                                w.insert(ann.origin.clone());

                                st.waitslots.entry(ann.origin.clone()).or_default().insert(*hash);
                                continue;
                            }
                            // Transaction unknown to the fetcher, insert it into the waiting list
                            st.waitlist.insert(*hash, std::iter::once(ann.origin.clone()).collect());
                            st.waittime.insert(*hash, Instant::now());

                            st.waitslots.entry(ann.origin.clone()).or_default().insert(*hash);
                        }
                        // If a new item was added to the waitlist, schedule it into the fetcher
                        if idle_wait && !st.waittime.is_empty() {
                            self.reschedule_wait(&st, &mut wait_timer);
                        }
                        // If this peer is new and announced something already queued, maybe
                        // request transactions from them
                        if !old_peer && st.announces.get(&ann.origin).map_or(false, |s| !s.is_empty()) {
                            let only: PeerSet = std::iter::once(ann.origin.clone()).collect();
                            self.schedule_fetches(&mut st, &mut timeout_timer, Some(only));
                        }
                    }
                }

                Ev::WaitTrigger => {
                    wait_timer = None;
                    // At least one transaction's waiting time ran out, push all expired ones
                    // into the retrieval queues
                    let mut actives = PeerSet::new();
                    let now = Instant::now();
                    let expired: Vec<Hash> = st.waittime.iter().filter(|(_, t)| now.saturating_duration_since(**t) + TX_GATHER_SLACK > TX_ARRIVE_TIMEOUT).map(|(h, _)| *h).collect();
                    for hash in expired {
                        // Transaction expired without propagation, schedule for retrieval
                        if st.announced.contains_key(&hash) {
                            panic!("announce tracker already contains waitlist item");
                        }
                        let peers = st.waitlist.remove(&hash).unwrap_or_default();
                        for peer in &peers {
                            st.announces.entry(peer.clone()).or_default().insert(hash);
                            if let Some(ws) = st.waitslots.get_mut(peer) {
                                ws.remove(&hash);
                                if ws.is_empty() {
                                    st.waitslots.remove(peer);
                                }
                            }
                            actives.insert(peer.clone());
                        }
                        st.announced.insert(hash, peers);
                        st.waittime.remove(&hash);
                    }
                    // If transactions are still waiting for propagation, reschedule the wait timer
                    if !st.waittime.is_empty() {
                        self.reschedule_wait(&st, &mut wait_timer);
                    }
                    // If any peers became active and are idle, request transactions from them
                    if !actives.is_empty() {
                        self.schedule_fetches(&mut st, &mut timeout_timer, Some(actives));
                    }
                }

                Ev::TimeoutTrigger => {
                    timeout_timer = None;
                    // Clean up any expired retrievals and avoid re-requesting them from the
                    // same peer (either overloaded or malicious, useless in both cases). We
                    // could also penalize (Drop), but there's nothing to gain, and if could
                    // possibly further increase the load on it.
                    let now = Instant::now();
                    let peers: Vec<String> = st.requests.keys().cloned().collect();
                    for peer in peers {
                        let (expired, hashes, stolen) = {
                            let req = &st.requests[&peer];
                            (now.saturating_duration_since(req.time) + TX_GATHER_SLACK > self.fetch_timeout(), req.hashes.clone().unwrap_or_default(), req.stolen.clone())
                        };
                        if expired {
                            m.request_timeout.mark(hashes.len() as i64);

                            // Reschedule all the not-yet-delivered fetches to alternate peers
                            for hash in &hashes {
                                // Skip rescheduling hashes already delivered by someone else
                                if stolen.as_ref().map_or(false, |s| s.contains(hash)) {
                                    continue;
                                }
                                // Move the delivery back from fetching to queued
                                if st.announced.contains_key(hash) {
                                    panic!("announced tracker already contains alternate item");
                                }
                                if let Some(alts) = st.alternates.remove(hash) {
                                    // nil if tx was broadcast during fetch
                                    st.announced.insert(*hash, alts);
                                }
                                if let Some(a) = st.announced.get_mut(hash) {
                                    a.remove(&peer);
                                    if a.is_empty() {
                                        st.announced.remove(hash);
                                    }
                                }
                                if let Some(a) = st.announces.get_mut(&peer) {
                                    a.remove(hash);
                                }
                                st.alternates.remove(hash);
                                st.fetching.remove(hash);
                            }
                            if st.announces.get(&peer).map_or(true, |s| s.is_empty()) {
                                st.announces.remove(&peer);
                            }
                            // Keep track of the request as dangling, but never expire
                            st.requests.get_mut(&peer).expect("request").hashes = None;
                        }
                    }
                    // Schedule a new transaction retrieval
                    self.schedule_fetches(&mut st, &mut timeout_timer, None);

                    // No idea if we scheduled something or not, trigger the timer if needed
                    // TODO(karalabe): this is kind of lame, can't we dump it into scheduleFetches somehow?
                    self.reschedule_timeout(&st, &mut timeout_timer);
                }

                Ev::Cmd(Cmd::Cleanup(delivery)) => {
                    // Independent if the delivery was direct or broadcast, remove all traces
                    // of the hash from internal trackers
                    for hash in &delivery.hashes {
                        if st.waitlist.contains_key(hash) {
                            let peers: Vec<String> = st.waitslots.keys().cloned().collect();
                            for peer in peers {
                                let txset = st.waitslots.get_mut(&peer).expect("waitslot");
                                txset.remove(hash);
                                if txset.is_empty() {
                                    st.waitslots.remove(&peer);
                                }
                            }
                            st.waitlist.remove(hash);
                            st.waittime.remove(hash);
                        } else {
                            let peers: Vec<String> = st.announces.keys().cloned().collect();
                            for peer in peers {
                                let txset = st.announces.get_mut(&peer).expect("announces");
                                txset.remove(hash);
                                if txset.is_empty() {
                                    st.announces.remove(&peer);
                                }
                            }
                            st.announced.remove(hash);
                            st.alternates.remove(hash);

                            // If a transaction currently being fetched from a different origin
                            // was delivered (delivery stolen), mark it so the actual delivery
                            // won't double schedule it.
                            if let Some(origin) = st.fetching.get(hash).cloned() {
                                if origin != delivery.origin || !delivery.direct {
                                    let req = st.requests.get_mut(&origin).expect("request of fetching hash");
                                    req.stolen.get_or_insert_with(HashSet::new).insert(*hash);
                                }
                            }
                            st.fetching.remove(hash);
                        }
                    }
                    // In case of a direct delivery, also reschedule anything missing from the
                    // original query
                    if delivery.direct {
                        // Mark the reqesting successful (independent of individual status)
                        m.request_done.mark(delivery.hashes.len() as i64);

                        // Make sure something was pending, nuke it
                        let Some(req) = st.requests.remove(&delivery.origin) else {
                            quorum_log::warn!("Unexpected transaction delivery", "peer" => delivery.origin.as_str());
                            self.finish_step(&st);
                            continue;
                        };

                        // Anything not delivered should be re-scheduled (with or without this
                        // peer, depending on the response cutoff)
                        let delivered: HashSet<Hash> = delivery.hashes.iter().copied().collect();
                        let req_hashes = req.hashes.clone().unwrap_or_default();
                        let mut cutoff = req_hashes.len(); // If nothing is delivered, assume everything is missing, don't retry!!!
                        for (i, hash) in req_hashes.iter().enumerate() {
                            if delivered.contains(hash) {
                                cutoff = i;
                            }
                        }
                        // Reschedule missing hashes from alternates, not-fulfilled from alt+self
                        for (i, hash) in req_hashes.iter().enumerate() {
                            // Skip rescheduling hashes already delivered by someone else
                            if req.stolen.as_ref().map_or(false, |s| s.contains(hash)) {
                                continue;
                            }
                            if !delivered.contains(hash) {
                                if i < cutoff {
                                    if let Some(a) = st.alternates.get_mut(hash) {
                                        a.remove(&delivery.origin);
                                    }
                                    if let Some(a) = st.announces.get_mut(&delivery.origin) {
                                        a.remove(hash);
                                    }
                                    if st.announces.get(&delivery.origin).map_or(false, |s| s.is_empty()) {
                                        st.announces.remove(&delivery.origin);
                                    }
                                }
                                if st.alternates.get(hash).map_or(false, |a| !a.is_empty()) {
                                    if let Some(a) = st.announced.get(hash) {
                                        panic!("announced tracker already contains alternate item: {a:?}");
                                    }
                                    let alts = st.alternates.get(hash).cloned().expect("alternates");
                                    st.announced.insert(*hash, alts);
                                }
                            }
                            st.alternates.remove(hash);
                            st.fetching.remove(hash);
                        }
                        // Something was delivered, try to rechedule requests
                        self.schedule_fetches(&mut st, &mut timeout_timer, None); // Partial delivery may enable others to deliver too
                    }
                }

                Ev::Cmd(Cmd::Drop(peer)) => {
                    // A peer was dropped, remove all traces of it
                    if let Some(slots) = st.waitslots.remove(&peer) {
                        for hash in slots {
                            if let Some(w) = st.waitlist.get_mut(&hash) {
                                w.remove(&peer);
                                if w.is_empty() {
                                    st.waitlist.remove(&hash);
                                    st.waittime.remove(&hash);
                                }
                            }
                        }
                        if !st.waitlist.is_empty() {
                            self.reschedule_wait(&st, &mut wait_timer);
                        }
                    }
                    // Clean up any active requests
                    let request = st.requests.remove(&peer);
                    if let Some(request) = &request {
                        for hash in request.hashes.clone().unwrap_or_default() {
                            // Skip rescheduling hashes already delivered by someone else
                            if request.stolen.as_ref().map_or(false, |s| s.contains(&hash)) {
                                continue;
                            }
                            // Undelivered hash, reschedule if there's an alternative origin available
                            if let Some(a) = st.alternates.get_mut(&hash) {
                                a.remove(&peer);
                            }
                            if st.alternates.get(&hash).map_or(true, |a| a.is_empty()) {
                                st.alternates.remove(&hash);
                            } else {
                                let alts = st.alternates.remove(&hash).expect("alternates");
                                st.announced.insert(hash, alts);
                            }
                            st.fetching.remove(&hash);
                        }
                    }
                    // Clean up general announcement tracking
                    if let Some(hashes) = st.announces.remove(&peer) {
                        for hash in hashes {
                            if let Some(a) = st.announced.get_mut(&hash) {
                                a.remove(&peer);
                                if a.is_empty() {
                                    st.announced.remove(&hash);
                                }
                            }
                        }
                    }
                    // If a request was cancelled, check if anything needs to be rescheduled
                    if request.is_some() {
                        self.schedule_fetches(&mut st, &mut timeout_timer, None);
                        self.reschedule_timeout(&st, &mut timeout_timer);
                    }
                }
            }
            // No idea what happened, but bump some sanity metrics
            self.finish_step(&st);
        }
    }

    fn finish_step(&self, st: &TxFetcherState) {
        let m = metrics();
        m.waiting_peers.update(st.waitslots.len() as i64);
        m.waiting_hashes.update(st.waitlist.len() as i64);
        m.queueing_peers.update(st.announces.len() as i64 - st.requests.len() as i64);
        m.queueing_hashes.update(st.announced.len() as i64);
        m.fetching_peers.update(st.requests.len() as i64);
        m.fetching_hashes.update(st.fetching.len() as i64);

        // Loop did something, ping the step notifier if needed (tests)
        if let Some(step) = &*self.step.lock().unwrap() {
            let _ = step.send(());
        }
    }

    /// Go `rescheduleWait`: iterates over all the transactions currently in the waitlist and
    /// schedules the movement into the fetcher for the earliest.
    ///
    /// The method has a granularity of 'gatherSlack', since there's not much point in spinning
    /// over all the transactions just to maybe find one that should trigger a few ms earlier.
    fn reschedule_wait(&self, st: &TxFetcherState, timer: &mut Option<Instant>) {
        let now = Instant::now();

        let mut earliest = now;
        for instance in st.waittime.values() {
            if earliest > *instance {
                earliest = *instance;
                if TX_ARRIVE_TIMEOUT.saturating_sub(now.saturating_duration_since(earliest)) < TX_GATHER_SLACK {
                    break;
                }
            }
        }
        *timer = Some(now + TX_ARRIVE_TIMEOUT.saturating_sub(now.saturating_duration_since(earliest)));
    }

    /// Go `rescheduleTimeout`: iterates over all the transactions currently in flight and
    /// schedules a cleanup run when the first would trigger.
    ///
    /// The method has a granularity of 'gatherSlack', since there's not much point in spinning
    /// over all the transactions just to maybe find one that should trigger a few ms earlier.
    ///
    /// This method is a bit "flaky" "by design". In theory the timeout timer only ever should
    /// be rescheduled if some request is pending. In practice, a timeout will cause the timer
    /// to be rescheduled every 5 secs (until the peer comes through or disconnects). This is a
    /// limitation of the fetcher code because we don't trac pending requests and timed out
    /// requests separatey. Without double tracking, if we simply didn't reschedule the timer
    /// on all-timeout then the timer would never be set again since len(request) > 0 =>
    /// something's running.
    fn reschedule_timeout(&self, st: &TxFetcherState, timer: &mut Option<Instant>) {
        let now = Instant::now();

        let mut earliest = now;
        for req in st.requests.values() {
            // If this request already timed out, skip it altogether
            if req.hashes.is_none() {
                continue;
            }
            if earliest > req.time {
                earliest = req.time;
                if self.fetch_timeout().saturating_sub(now.saturating_duration_since(earliest)) < TX_GATHER_SLACK {
                    break;
                }
            }
        }
        *timer = Some(now + self.fetch_timeout().saturating_sub(now.saturating_duration_since(earliest)));
    }

    /// Go `scheduleFetches`: starts a batch of retrievals for all available idle peers.
    fn schedule_fetches(&self, st: &mut TxFetcherState, timer: &mut Option<Instant>, authorization_list: Option<PeerSet>) {
        // Gather the set of peers we want to retrieve from (default to all)
        let actives = match authorization_list {
            Some(a) => a,
            None => st.announces.keys().cloned().collect(),
        };
        if actives.is_empty() {
            return;
        }
        // For each active peer, try to schedule some transaction fetches
        let idle = st.requests.is_empty();

        for peer in self.for_each_peer(&actives) {
            if st.requests.contains_key(&peer) {
                continue; // continue in the for-each
            }
            if st.announces.get(&peer).map_or(true, |s| s.is_empty()) {
                continue; // continue in the for-each
            }
            let mut hashes: Vec<Hash> = Vec::with_capacity(MAX_TX_RETRIEVALS);
            for hash in self.for_each_hash(&st.announces[&peer]) {
                if !st.fetching.contains_key(&hash) {
                    // Mark the hash as fetching and stash away possible alternates
                    st.fetching.insert(hash, peer.clone());

                    if let Some(a) = st.alternates.get(&hash) {
                        panic!("alternate tracker already contains fetching item: {a:?}");
                    }
                    // (Go stores the possibly nil `announced[hash]` map, nil for a hash that
                    // was announced by nobody else.)
                    if let Some(a) = st.announced.remove(&hash) {
                        st.alternates.insert(hash, a);
                    }

                    // Accumulate the hash and stop if the limit was reached
                    hashes.push(hash);
                    if hashes.len() >= MAX_TX_RETRIEVALS {
                        break; // break in the for-each
                    }
                }
            }
            // If any hashes were allocated, request them from the peer
            if !hashes.is_empty() {
                st.requests.insert(peer.clone(), TxRequest { hashes: Some(hashes.clone()), stolen: None, time: Instant::now() });
                metrics().request_out.mark(hashes.len() as i64);

                let peer2 = peer.clone();
                let fut = (self.fetch_txs)(&peer, hashes.clone());
                let n = hashes.len();
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    // Try to fetch the transactions, but in case of a request failure (e.g.
                    // peer disconnected), reschedule the hashes.
                    if fut.await.is_err() {
                        metrics().request_fail.mark(n as i64);
                        let _ = tx.send(Cmd::Drop(peer2));
                    }
                });
            }
        }
        // If a new request was fired, schedule a timeout timer
        if idle && !st.requests.is_empty() {
            self.reschedule_timeout(st, timer);
        }
    }

    /// Go `forEachPeer`: a range loop over a map of peers in production, but during testing it
    /// does a deterministic sorted random to allow reproducing issues.
    fn for_each_peer(&self, peers: &PeerSet) -> Vec<String> {
        let mut rand = self.rand.lock().unwrap();
        // If we're running production, use whatever Go's map gives us
        let Some(rand) = rand.as_mut() else {
            return peers.iter().cloned().collect();
        };
        // We're running the test suite, make iteration deterministic
        let mut list: Vec<String> = peers.iter().cloned().collect();
        list.sort();
        let n = rand(list.len());
        list.rotate_left(n);
        list
    }

    /// Go `forEachHash`: a range loop over a map of hashes in production, but during testing it
    /// does a deterministic sorted random to allow reproducing issues.
    fn for_each_hash(&self, hashes: &HashSetT) -> Vec<Hash> {
        let mut rand = self.rand.lock().unwrap();
        let Some(rand) = rand.as_mut() else {
            return hashes.iter().copied().collect();
        };
        let mut list: Vec<Hash> = hashes.iter().copied().collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        let n = rand(list.len());
        list.rotate_left(n);
        list
    }
}
