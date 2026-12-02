//! Port of `p2p/discover/table.go`: the Kademlia-like routing table.
//!
//! The package implements the Kademlia DHT as used by Node Discovery v4; its bucket logic is
//! unchanged from Go. Every blocking operation of the Go version (`net.ping`, `RequestENR`,
//! lookups) is async here; the table's own loop is a tokio task.

use super::node::{unwrap_nodes, wrap_nodes, DNode};
use super::{random_seed, DiscError, Rng};
use crate::enode::{dist_cmp, log_dist, Node, ID};
use crate::netutil::{self, DistinctNetSet};
use crate::util::{BoxFuture, Signal};
use quorum_common::duration::Duration as GoDuration;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

pub(crate) const ALPHA: usize = 3; // Kademlia concurrency factor
pub(crate) const BUCKET_SIZE: usize = 16; // Kademlia bucket size
pub(crate) const MAX_REPLACEMENTS: usize = 10; // Size of per-bucket replacement list

// We keep buckets for the upper 1/15 of distances because it's very unlikely we'll ever
// encounter a node that's closer.
pub(crate) const HASH_BITS: usize = 32 * 8;
pub(crate) const N_BUCKETS: usize = HASH_BITS / 15; // Number of buckets
pub(crate) const BUCKET_MIN_DISTANCE: usize = HASH_BITS - N_BUCKETS; // Log distance of closest bucket

// IP address limits.
pub(crate) const BUCKET_IP_LIMIT: u32 = 2;
pub(crate) const BUCKET_SUBNET: u32 = 24; // at most 2 addresses from the same /24
pub(crate) const TABLE_IP_LIMIT: u32 = 10;
pub(crate) const TABLE_SUBNET: u32 = 24;

pub(crate) const REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
pub(crate) const REVALIDATE_INTERVAL: Duration = Duration::from_secs(10);
pub(crate) const COPY_NODES_INTERVAL: Duration = Duration::from_secs(30);
pub(crate) const SEED_MIN_TABLE_TIME: Duration = Duration::from_secs(5 * 60);
pub(crate) const SEED_COUNT: usize = 30;
pub(crate) const SEED_MAX_AGE: Duration = Duration::from_secs(5 * 24 * 3600);

/// Go `transport` of the table: the network side used for liveness and refresh.
pub trait TableTransport: Send + Sync {
    fn self_node(&self) -> Node;
    fn request_enr<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<Node, DiscError>>;
    fn lookup_random(&self) -> BoxFuture<'_, Vec<Node>>;
    fn lookup_self(&self) -> BoxFuture<'_, Vec<Node>>;
    fn ping<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<u64, DiscError>>;
}

/// Go `bucket`: contains nodes, ordered by their last activity. The entry that was most
/// recently active is the first element in entries.
#[derive(Clone, Default)]
pub(crate) struct Bucket {
    /// live entries, sorted by time of last contact
    pub entries: Vec<DNode>,
    /// recently seen nodes to be used if revalidation fails
    pub replacements: Vec<DNode>,
    pub ips: DistinctNetSet,
}

pub(crate) struct TableState {
    pub buckets: Vec<Bucket>,
    /// bootstrap nodes
    pub nursery: Vec<DNode>,
    /// source of randomness, periodically reseeded
    pub rand: Rng,
    pub ips: DistinctNetSet,
}

pub(crate) type NodeAddedHook = Arc<dyn Fn(&DNode) + Send + Sync>;

pub(crate) struct TableInner {
    pub state: Mutex<TableState>,
    pub db: Arc<crate::enode::DB>,
    pub net: Arc<dyn TableTransport>,
    refresh_req: mpsc::UnboundedSender<oneshot::Sender<()>>,
    refresh_rx: Mutex<Option<mpsc::UnboundedReceiver<oneshot::Sender<()>>>>,
    pub init_done: Signal,
    pub close_req: Signal,
    pub closed: Signal,
    /// for testing
    pub node_added_hook: Mutex<Option<NodeAddedHook>>,
}

/// Go `Table`: the 'node table', Kademlia's routing table.
#[derive(Clone)]
pub struct Table {
    pub(crate) inner: Arc<TableInner>,
}

impl Table {
    /// Go `newTable`. The loop is started separately with [`Table::start`] (Go: `go tab.loop()`).
    pub fn new(t: Arc<dyn TableTransport>, db: Arc<crate::enode::DB>, bootnodes: &[Node]) -> Result<Table, String> {
        let (refresh_req, refresh_rx) = mpsc::unbounded_channel();
        let mut buckets = Vec::with_capacity(N_BUCKETS);
        for _ in 0..N_BUCKETS {
            buckets.push(Bucket { ips: DistinctNetSet::new(BUCKET_SUBNET, BUCKET_IP_LIMIT), ..Default::default() });
        }
        let state = TableState { buckets, nursery: vec![], rand: Rng::new(0), ips: DistinctNetSet::new(TABLE_SUBNET, TABLE_IP_LIMIT) };
        let tab = Table {
            inner: Arc::new(TableInner {
                state: Mutex::new(state),
                db,
                net: t,
                refresh_req,
                refresh_rx: Mutex::new(Some(refresh_rx)),
                init_done: Signal::new(),
                close_req: Signal::new(),
                closed: Signal::new(),
                node_added_hook: Mutex::new(None),
            }),
        };
        tab.set_fallback_nodes(bootnodes)?;
        tab.seed_rand();
        tab.load_seed_nodes();
        Ok(tab)
    }

    /// Starts the table loop as a task (Go: `go tab.loop()`).
    pub fn start(&self) {
        let tab = self.clone();
        tokio::spawn(async move { tab.loop_().await });
    }

    pub(crate) fn self_node(&self) -> Node {
        self.inner.net.self_node()
    }

    fn self_id(&self) -> ID {
        self.self_node().id()
    }

    /// Go `seedRand`.
    pub(crate) fn seed_rand(&self) {
        self.inner.state.lock().unwrap().rand.seed(random_seed());
    }

    /// Go `ReadRandomNodes`: fills the given slice with random nodes from the table. The
    /// results are guaranteed to be unique for a single invocation, no node will appear
    /// twice.
    pub fn read_random_nodes(&self, buf: &mut [Option<Node>]) -> usize {
        if !self.is_init_done() {
            return 0;
        }
        let mut st = self.inner.state.lock().unwrap();
        let mut nodes: Vec<Node> = Vec::new();
        for b in &st.buckets {
            for n in &b.entries {
                nodes.push(n.node.clone());
            }
        }
        // Shuffle.
        for i in 0..nodes.len() {
            let j = st.rand.intn(nodes.len());
            nodes.swap(i, j);
        }
        let n = buf.len().min(nodes.len());
        for (i, node) in nodes.into_iter().take(n).enumerate() {
            buf[i] = Some(node);
        }
        n
    }

    /// Go `getNode`: returns the node with the given ID or nil if it isn't in the table.
    pub fn get_node(&self, id: &ID) -> Option<Node> {
        let st = self.inner.state.lock().unwrap();
        let b = &st.buckets[self.bucket_index(id)];
        b.entries.iter().find(|e| e.id() == *id).map(|e| e.node.clone())
    }

    /// Go `close`.
    pub async fn close(&self) {
        self.inner.close_req.fire();
        self.inner.closed.wait().await;
    }

    /// Go `setFallbackNodes`: sets the initial points of contact. These nodes are used to
    /// connect to the network if the table is empty and there are no known nodes in the
    /// database.
    fn set_fallback_nodes(&self, nodes: &[Node]) -> Result<(), String> {
        for n in nodes {
            if let Err(e) = n.validate_complete() {
                return Err(format!("bad bootstrap node \"{}\": {}", n, e));
            }
        }
        self.inner.state.lock().unwrap().nursery = wrap_nodes(nodes);
        Ok(())
    }

    /// Go `isInitDone`.
    pub fn is_init_done(&self) -> bool {
        self.inner.init_done.is_fired()
    }

    /// Go `refresh`: initiates refresh of the table. The returned future resolves when the
    /// refresh is done.
    pub async fn refresh(&self) {
        let (tx, rx) = oneshot::channel();
        if self.inner.close_req.is_fired() || self.inner.refresh_req.send(tx).is_err() {
            return;
        }
        tokio::select! {
            _ = rx => {}
            _ = self.inner.close_req.wait() => {}
        }
    }

    fn next_revalidate_time(&self) -> Duration {
        let mut st = self.inner.state.lock().unwrap();
        Duration::from_nanos(st.rand.int63n(REVALIDATE_INTERVAL.as_nanos() as i64) as u64)
    }

    /// Go `loop`: runs in its own task until close.
    pub(crate) async fn loop_(self) {
        let mut refresh_rx = self.inner.refresh_rx.lock().unwrap().take().expect("table loop already started");
        let mut revalidate = Box::pin(tokio::time::sleep(self.next_revalidate_time()));
        let mut refresh = tokio::time::interval_at(tokio::time::Instant::now() + REFRESH_INTERVAL, REFRESH_INTERVAL);
        let mut copy_nodes = tokio::time::interval_at(tokio::time::Instant::now() + COPY_NODES_INTERVAL, COPY_NODES_INTERVAL);
        let mut waiting: Vec<Option<oneshot::Sender<()>>> = vec![None]; // None stands for tab.initDone
        let mut refresh_done: Option<oneshot::Receiver<()>> = Some(self.spawn_refresh());
        let mut revalidate_done: Option<oneshot::Receiver<()>> = None;
        let mut revalidate_pending = true;

        loop {
            tokio::select! {
                _ = refresh.tick() => {
                    self.seed_rand();
                    if refresh_done.is_none() {
                        refresh_done = Some(self.spawn_refresh());
                    }
                }
                Some(req) = refresh_rx.recv() => {
                    waiting.push(Some(req));
                    if refresh_done.is_none() {
                        refresh_done = Some(self.spawn_refresh());
                    }
                }
                _ = async { refresh_done.as_mut().unwrap().await }, if refresh_done.is_some() => {
                    for w in waiting.drain(..) {
                        match w { Some(ch) => { let _ = ch.send(()); } None => self.inner.init_done.fire() }
                    }
                    refresh_done = None;
                }
                _ = &mut revalidate, if revalidate_pending => {
                    revalidate_pending = false;
                    revalidate_done = Some(self.spawn_revalidate());
                }
                _ = async { revalidate_done.as_mut().unwrap().await }, if revalidate_done.is_some() => {
                    revalidate.as_mut().reset(tokio::time::Instant::now() + self.next_revalidate_time());
                    revalidate_pending = true;
                    revalidate_done = None;
                }
                _ = copy_nodes.tick() => {
                    let tab = self.clone();
                    tokio::task::spawn_blocking(move || tab.copy_live_nodes());
                }
                _ = self.inner.close_req.wait() => break,
            }
        }

        if let Some(r) = refresh_done {
            let _ = r.await;
        }
        for w in waiting.drain(..) {
            match w {
                Some(ch) => {
                    let _ = ch.send(());
                }
                None => self.inner.init_done.fire(),
            }
        }
        if let Some(r) = revalidate_done {
            let _ = r.await;
        }
        self.inner.closed.fire();
    }

    fn spawn_refresh(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let tab = self.clone();
        tokio::spawn(async move {
            tab.do_refresh().await;
            let _ = tx.send(());
        });
        rx
    }

    fn spawn_revalidate(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let tab = self.clone();
        tokio::spawn(async move {
            tab.do_revalidate().await;
            let _ = tx.send(());
        });
        rx
    }

    /// Go `doRefresh`: performs a lookup for a random target to keep buckets full. Seed nodes
    /// are inserted if the table is empty (initial bootstrap or discarded faulty peers).
    pub(crate) async fn do_refresh(&self) {
        // Load nodes from the database and insert them. This should yield a few previously seen
        // nodes that are (hopefully) still alive.
        self.load_seed_nodes();

        // Run self lookup to discover new neighbor nodes.
        self.inner.net.lookup_self().await;

        // The Kademlia paper specifies that the bucket refresh should perform a lookup in the
        // least recently used bucket. We cannot adhere to this because the findnode target is a
        // 512bit value (not hash-sized) and it is not easily possible to generate a sha3
        // preimage that falls into a chosen bucket. We perform a few lookups with a random
        // target instead.
        for _ in 0..3 {
            self.inner.net.lookup_random().await;
        }
    }

    pub(crate) fn load_seed_nodes(&self) {
        let seeds = self.inner.db.query_seeds(SEED_COUNT, SEED_MAX_AGE);
        let mut seeds = wrap_nodes(&seeds);
        seeds.extend(self.inner.state.lock().unwrap().nursery.iter().cloned());
        for seed in seeds {
            crate::log::trace_v("Found seed node in database", &[("id", crate::log::LogVal::id(&seed.id())), ("addr", (seed.addr().to_string()).into())]);
            self.add_seen_node(seed);
        }
    }

    /// Go `doRevalidate`: checks that the last node in a random bucket is still live and
    /// replaces or deletes the node if it isn't.
    pub(crate) async fn do_revalidate(&self) {
        let (last, bi) = match self.node_to_revalidate() {
            Some(x) => x,
            None => return, // no non-empty bucket found
        };
        let mut last = last;

        // Ping the selected node and wait for a pong.
        let ping = self.inner.net.ping(&last.node).await;
        let remote_seq = ping.as_ref().copied().unwrap_or(0);

        // Also fetch record if the node replied and returned a higher sequence number.
        if last.seq() < remote_seq {
            match self.inner.net.request_enr(&last.node).await {
                Err(e) => {
                    crate::log::debug_v("ENR request failed", &[("id", crate::log::LogVal::id(&last.id())), ("addr", (last.addr().to_string()).into()), ("err", e.to_string().into())]);
                }
                Ok(n) => {
                    last = DNode { node: n, added_at: last.added_at, liveness_checks: last.liveness_checks };
                }
            }
        }

        let mut st = self.inner.state.lock().unwrap();
        if ping.is_ok() {
            // The node responded, move it to the front.
            last.liveness_checks += 1;
            crate::log::debug_v("Revalidated node", &[("b", bi.to_string().into()), ("id", crate::log::LogVal::id(&last.id())), ("checks", last.liveness_checks.to_string().into())]);
            self.bump_in_bucket(&mut st, bi, &last);
            return;
        }
        // No reply received, pick a replacement or delete the node if there aren't any
        // replacements.
        if let Some(r) = self.replace(&mut st, bi, &last) {
            crate::log::debug_v("Replaced dead node", &[("b", bi.to_string().into()), ("id", crate::log::LogVal::id(&last.id())), ("r", crate::log::LogVal::id(&r.id()))]);
        } else {
            crate::log::debug_v("Removed dead node", &[("b", bi.to_string().into()), ("id", crate::log::LogVal::id(&last.id()))]);
        }
    }

    /// Go `nodeToRevalidate`: returns the last node in a random, non-empty bucket.
    pub(crate) fn node_to_revalidate(&self) -> Option<(DNode, usize)> {
        let mut st = self.inner.state.lock().unwrap();
        let n = st.buckets.len();
        for bi in st.rand.perm(n) {
            let b = &st.buckets[bi];
            if let Some(last) = b.entries.last() {
                return Some((last.clone(), bi));
            }
        }
        None
    }

    /// Go `copyLiveNodes`: adds nodes from the table to the database if they have been in the
    /// table longer than seedMinTableTime.
    pub(crate) fn copy_live_nodes(&self) {
        let st = self.inner.state.lock().unwrap();
        let now = Instant::now();
        for b in &st.buckets {
            for n in &b.entries {
                if n.liveness_checks > 0 && n.added_at.map(|a| now.duration_since(a) >= SEED_MIN_TABLE_TIME).unwrap_or(false) {
                    let _ = self.inner.db.update_node(&n.node);
                }
            }
        }
    }

    /// Go `findnodeByID`: returns the n nodes in the table that are closest to the given id.
    /// The caller must hold the lock. (`prefer_live` returns only nodes that passed
    /// revalidation when there are any.)
    pub(crate) fn findnode_by_id(&self, target: ID, nresults: usize, prefer_live: bool) -> NodesByDistance {
        let st = self.inner.state.lock().unwrap();
        let mut nodes = NodesByDistance::new(target);
        let mut live_nodes = NodesByDistance::new(target);
        for b in &st.buckets {
            for n in &b.entries {
                nodes.push(n.clone(), nresults);
                if prefer_live && n.liveness_checks > 0 {
                    live_nodes.push(n.clone(), nresults);
                }
            }
        }
        if prefer_live && !live_nodes.entries.is_empty() {
            return live_nodes;
        }
        nodes
    }

    /// Go `len`: returns the number of nodes in the table.
    pub fn len(&self) -> usize {
        let st = self.inner.state.lock().unwrap();
        st.buckets.iter().map(|b| b.entries.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Go `bucketLen`.
    pub(crate) fn bucket_len(&self, id: &ID) -> usize {
        let st = self.inner.state.lock().unwrap();
        st.buckets[self.bucket_index(id)].entries.len()
    }

    /// Go `bucket`: the index of the bucket for the given node ID hash.
    pub(crate) fn bucket_index(&self, id: &ID) -> usize {
        let d = log_dist(&self.self_id(), id);
        Self::bucket_index_at_distance(d)
    }

    /// Go `bucketAtDistance`.
    pub(crate) fn bucket_index_at_distance(d: i32) -> usize {
        if d <= BUCKET_MIN_DISTANCE as i32 {
            return 0;
        }
        d as usize - BUCKET_MIN_DISTANCE - 1
    }

    /// Go `addSeenNode`: adds a node which may or may not be live to the end of a bucket. If
    /// the bucket has space available, adding the node succeeds immediately. Otherwise, the
    /// node is added to the replacements list.
    ///
    /// The caller must not hold tab.mutex.
    pub(crate) fn add_seen_node(&self, mut n: DNode) {
        if n.id() == self.self_id() {
            return;
        }
        let hook = self.inner.node_added_hook.lock().unwrap().clone();
        let mut st = self.inner.state.lock().unwrap();
        let bi = self.bucket_index(&n.id());
        if st.buckets[bi].entries.iter().any(|e| e.id() == n.id()) {
            // Already in bucket, don't add.
            return;
        }
        if st.buckets[bi].entries.len() >= BUCKET_SIZE {
            // Bucket full, maybe add as replacement.
            self.add_replacement(&mut st, bi, n);
            return;
        }
        if !self.add_ip(&mut st, bi, n.ip()) {
            // Can't add: IP limit reached.
            return;
        }
        // Add to end of bucket:
        n.added_at = Some(Instant::now());
        st.buckets[bi].entries.push(n.clone());
        delete_node(&mut st.buckets[bi].replacements, &n.id());
        if let Some(h) = hook {
            h(&n);
        }
    }

    /// Go `addVerifiedNode`: adds a node whose existence has been verified recently to the
    /// front of a bucket. If the node is already in the table, it is moved to the front. If
    /// the bucket has no space, the node is added to the replacements list.
    pub(crate) fn add_verified_node(&self, mut n: DNode) {
        if !self.is_init_done() {
            return;
        }
        if n.id() == self.self_id() {
            return;
        }
        let hook = self.inner.node_added_hook.lock().unwrap().clone();
        let mut st = self.inner.state.lock().unwrap();
        let bi = self.bucket_index(&n.id());
        if self.bump_in_bucket(&mut st, bi, &n) {
            // Already in bucket, moved to front.
            return;
        }
        if st.buckets[bi].entries.len() >= BUCKET_SIZE {
            // Bucket full, maybe add as replacement.
            self.add_replacement(&mut st, bi, n);
            return;
        }
        if !self.add_ip(&mut st, bi, n.ip()) {
            // Can't add: IP limit reached.
            return;
        }
        // Add to front of bucket.
        n.added_at = Some(Instant::now());
        push_node(&mut st.buckets[bi].entries, n.clone(), BUCKET_SIZE);
        delete_node(&mut st.buckets[bi].replacements, &n.id());
        if let Some(h) = hook {
            h(&n);
        }
    }

    /// Go `delete`: removes an entry from the node table. It is used to evacuate dead nodes.
    pub(crate) fn delete(&self, node: &DNode) {
        let mut st = self.inner.state.lock().unwrap();
        let bi = self.bucket_index(&node.id());
        self.delete_in_bucket(&mut st, bi, node);
    }

    /// Go `addIP`.
    pub(crate) fn add_ip(&self, st: &mut TableState, bi: usize, ip: Option<IpAddr>) -> bool {
        let Some(ip) = ip else {
            return false; // Nodes without IP cannot be added.
        };
        if netutil::is_lan(&ip) {
            return true;
        }
        if !st.ips.add(&ip) {
            crate::log::debug_v("IP exceeds table limit", &[("ip", ip.to_string().into())]);
            return false;
        }
        if !st.buckets[bi].ips.add(&ip) {
            crate::log::debug_v("IP exceeds bucket limit", &[("ip", ip.to_string().into())]);
            st.ips.remove(&ip);
            return false;
        }
        true
    }

    /// Go `removeIP`.
    pub(crate) fn remove_ip(&self, st: &mut TableState, bi: usize, ip: Option<IpAddr>) {
        let Some(ip) = ip else { return };
        if netutil::is_lan(&ip) {
            return;
        }
        st.ips.remove(&ip);
        st.buckets[bi].ips.remove(&ip);
    }

    pub(crate) fn add_replacement(&self, st: &mut TableState, bi: usize, n: DNode) {
        if st.buckets[bi].replacements.iter().any(|e| e.id() == n.id()) {
            return; // already in list
        }
        if !self.add_ip(st, bi, n.ip()) {
            return;
        }
        let removed = push_node(&mut st.buckets[bi].replacements, n, MAX_REPLACEMENTS);
        if let Some(removed) = removed {
            self.remove_ip(st, bi, removed.ip());
        }
    }

    /// Go `replace`: removes n from the replacement list and replaces 'last' with it if it is
    /// the last entry in the bucket. If 'last' isn't the last entry, it has either been
    /// replaced with someone else or became active.
    pub(crate) fn replace(&self, st: &mut TableState, bi: usize, last: &DNode) -> Option<DNode> {
        {
            let b = &st.buckets[bi];
            if b.entries.is_empty() || b.entries[b.entries.len() - 1].id() != last.id() {
                // Entry has moved, don't replace it.
                return None;
            }
        }
        // Still the last entry.
        if st.buckets[bi].replacements.is_empty() {
            self.delete_in_bucket(st, bi, last);
            return None;
        }
        let nrep = st.buckets[bi].replacements.len();
        let ri = st.rand.intn(nrep);
        let r = st.buckets[bi].replacements[ri].clone();
        delete_node(&mut st.buckets[bi].replacements, &r.id());
        let l = st.buckets[bi].entries.len();
        st.buckets[bi].entries[l - 1] = r.clone();
        self.remove_ip(st, bi, last.ip());
        Some(r)
    }

    /// Go `bumpInBucket`: moves the given node to the front of the bucket entry list if it is
    /// contained in that list.
    pub(crate) fn bump_in_bucket(&self, st: &mut TableState, bi: usize, n: &DNode) -> bool {
        for i in 0..st.buckets[bi].entries.len() {
            if st.buckets[bi].entries[i].id() == n.id() {
                let old_ip = st.buckets[bi].entries[i].ip();
                if !ip_equal(n.ip(), old_ip) {
                    // Endpoint has changed, ensure that the new IP fits into table limits.
                    self.remove_ip(st, bi, old_ip);
                    if !self.add_ip(st, bi, n.ip()) {
                        // It doesn't, put the previous one back.
                        self.add_ip(st, bi, old_ip);
                        return false;
                    }
                }
                // Move it to the front.
                let b = &mut st.buckets[bi];
                b.entries[..=i].rotate_right(1);
                b.entries[0] = n.clone();
                return true;
            }
        }
        false
    }

    pub(crate) fn delete_in_bucket(&self, st: &mut TableState, bi: usize, n: &DNode) {
        delete_node(&mut st.buckets[bi].entries, &n.id());
        self.remove_ip(st, bi, n.ip());
    }

    // helpers used by tests and the lookup
    pub(crate) fn state(&self) -> std::sync::MutexGuard<'_, TableState> {
        self.inner.state.lock().unwrap()
    }

    pub(crate) fn db(&self) -> &Arc<crate::enode::DB> {
        &self.inner.db
    }
}

fn ip_equal(a: Option<IpAddr>, b: Option<IpAddr>) -> bool {
    a == b
}

/// Go `contains`.
pub(crate) fn contains(ns: &[DNode], id: &ID) -> bool {
    ns.iter().any(|n| n.id() == *id)
}

/// Go `pushNode`: adds n to the front of list, keeping at most max items. Returns the removed
/// last element, if the list was full (Go also reports the old last element when the list was
/// not full, which callers must not use; it is `None` here in that case).
pub(crate) fn push_node(list: &mut Vec<DNode>, n: DNode, max: usize) -> Option<DNode> {
    let removed = if list.len() < max {
        None
    } else {
        list.pop()
    };
    list.insert(0, n);
    removed
}

/// Go `deleteNode`: removes n from list.
pub(crate) fn delete_node(list: &mut Vec<DNode>, id: &ID) {
    if let Some(i) = list.iter().position(|e| e.id() == *id) {
        list.remove(i);
    }
}

/// Go `nodesByDistance`: a list of nodes, ordered by distance to target.
pub struct NodesByDistance {
    pub entries: Vec<DNode>,
    pub target: ID,
}

impl NodesByDistance {
    pub fn new(target: ID) -> NodesByDistance {
        NodesByDistance { entries: vec![], target }
    }

    /// Go `push`: adds the given node to the list, keeping the total size below maxElems.
    pub fn push(&mut self, n: DNode, max_elems: usize) {
        let ix = self.entries.partition_point(|e| dist_cmp(&self.target, &e.id(), &n.id()) <= 0);
        if self.entries.len() < max_elems {
            self.entries.push(n.clone());
        }
        if ix == self.entries.len() {
            // farthest entry in table
        } else {
            // slide existing entries down to make room; this will overwrite the entry we just
            // appended.
            let len = self.entries.len();
            self.entries[ix..len].rotate_right(1);
            self.entries[ix] = n;
        }
    }
}

#[allow(dead_code)]
fn _unused(_: GoDuration, _: &[DNode]) -> Vec<Node> {
    unwrap_nodes(&[])
}
