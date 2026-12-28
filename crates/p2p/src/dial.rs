//! Port of `p2p/dial.go`: the dial scheduler.
//!
//! The scheduler runs as a single tokio task (Go `dialScheduler.loop`). Each dial runs in its own
//! short-lived task; the iterator feeding discovered nodes is drained on one blocking thread
//! (Go `readNodes`). Commands from other tasks (`addStatic`, `peerAdded`, ...) travel through
//! one ordered channel and are acknowledged once processed, which gives the same ordering as
//! Go's unbuffered channels.

use crate::conn::{flags_string, Conn, ConnFlag, NetConn, DYN_DIALED_CONN, STATIC_DIALED_CONN};
use crate::enode::{Node, NodeIterator, ID};
use crate::gorand::GoRand;
use crate::netutil::Netlist;
use crate::peer_error::Error;
use crate::util::{BoxFuture, ExpHeap, Signal};
use quorum_common::duration::Duration;
use quorum_common::mclock::{self, AbsTime, Clock, Timer};
use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// Go `defaultMaxPendingPeers`.
pub const DEFAULT_MAX_PENDING_PEERS: usize = 50;
/// Go `inboundThrottleTime`: how long an IP is throttled after an inbound connection.
pub const INBOUND_THROTTLE_TIME: Duration = Duration(30 * 1_000_000_000);

/// Go `dialHistoryExpiration`.
pub const DIAL_HISTORY_EXPIRATION: Duration = Duration(INBOUND_THROTTLE_TIME.0 + 5 * 1_000_000_000);

/// Not in Go: the largest random delay added to the expiry of a dial history entry by a `Server`
/// (see `DialConfig::history_jitter`). Two static peers that dial each other in the same instant
/// (started together: each side's own outbound connection and the other's inbound one are both
/// set up, each side adds its own first and refuses the other's as "already connected", both
/// drop) redial one `dialHistoryExpiration` later, and with exact timers in the same instant
/// again: in Go the second try crosses as often as the first (measured: 40 % of the pairs that
/// crossed cross again, 300 pairs, 35 s cycles, `oracle/meshgate/main.go`), so a pair can stay apart for
/// several cycles there too, and in a network whose pods restart together it did, for minutes. A
/// delay drawn per entry and per node makes the two redials differ: they only cross again when
/// the difference is smaller than the time the setup of a connection takes (about 1 ms between
/// pods, tens of ms across a WAN; 2 x that / the range is the share that crosses again), and it
/// costs at most 1 s of the 35 s of a redial. Nothing on the wire changes.
pub const DIAL_HISTORY_JITTER: Duration = Duration(1_000 * 1_000_000);

/// Go `dialStatsLogInterval`: printed at most this often.
const DIAL_STATS_LOG_INTERVAL: Duration = Duration(10 * 1_000_000_000);
/// Go `dialStatsPeerLimit`: but not if more than this many dialed peers.
const DIAL_STATS_PEER_LIMIT: i64 = 3;

/// Go `initialResolveDelay`: time to wait before the first resolve of a static node.
const INITIAL_RESOLVE_DELAY: Duration = Duration(60 * 1_000_000_000);
/// Go `maxResolveDelay`.
const MAX_RESOLVE_DELAY: Duration = Duration(3600 * 1_000_000_000);
/// Node-level change (KNOWN-ISSUES.md #2): the longest wait between retries of a static
/// peer whose name or record does not resolve yet. Go doubles up to `MAX_RESOLVE_DELAY` and a
/// node whose name did not resolve at start-up was not kept at all; a static peer stays in
/// the set and is retried on the first dial-history cycle (about 35 s, plus at most the
/// history jitter), so DNS coming up after the node starts is picked up within a minute.
/// Capping at `DIAL_HISTORY_EXPIRATION` is deliberate: a longer delay would skip the next
/// history expiry and push the actual lookup past 60 s.
const MAX_STATIC_RESOLVE_DELAY: Duration = DIAL_HISTORY_EXPIRATION;

/// Go `NodeDialer`: creates outbound connections to a given node.
pub trait NodeDialer: Send + Sync {
    fn dial<'a>(&'a self, ctx: Signal, dest: &'a Node) -> BoxFuture<'a, std::io::Result<NetConn>>;
}

/// Go `nodeResolver`: finds the current record of a node.
pub trait NodeResolver: Send + Sync {
    fn resolve<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Option<Node>>;
}

/// Go `tcpDialer`: dials TCP with a connect timeout (`net.Dialer{Timeout}`).
pub struct TcpDialer {
    pub timeout: std::time::Duration,
}

impl NodeDialer for TcpDialer {
    fn dial<'a>(&'a self, ctx: Signal, dest: &'a Node) -> BoxFuture<'a, std::io::Result<NetConn>> {
        Box::pin(async move {
            let ip = dest.stored_ip().ok_or_else(|| std::io::Error::other("missing IP"))?;
            let addr = SocketAddr::new(ip, dest.tcp());
            tokio::select! {
                r = tokio::time::timeout(self.timeout, tokio::net::TcpStream::connect(addr)) => {
                    match r {
                        Ok(s) => NetConn::from_tcp(s?),
                        Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "i/o timeout")),
                    }
                }
                _ = ctx.wait() => Err(std::io::Error::other("context canceled")),
            }
        })
    }
}

/// Go `nodeAddr`.
pub fn node_addr(n: &Node) -> String {
    match n.stored_ip() {
        Some(ip) => SocketAddr::new(ip, n.tcp()).to_string(),
        None => format!(":{}", n.tcp()),
    }
}

/// Dial scheduling errors (Go `errSelf` ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialCheckError {
    SelfNode,
    AlreadyDialing,
    AlreadyConnected,
    RecentlyDialed,
    NotWhitelisted,
    NoPort,
}

impl fmt::Display for DialCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DialCheckError::SelfNode => "is self",
            DialCheckError::AlreadyDialing => "already dialing",
            DialCheckError::AlreadyConnected => "already connected",
            DialCheckError::RecentlyDialed => "recently dialed",
            DialCheckError::NotWhitelisted => "not contained in netrestrict whitelist",
            DialCheckError::NoPort => "node does not provide TCP port",
        })
    }
}

impl std::error::Error for DialCheckError {}

/// Go `dialSetupFunc`.
pub type DialSetupFunc = Arc<dyn Fn(NetConn, ConnFlag, Node) -> BoxFuture<'static, Result<(), Error>> + Send + Sync>;

/// Go `dialConfig`.
pub struct DialConfig {
    /// our own ID
    pub self_id: ID,
    /// maximum number of dialed peers
    pub max_dial_peers: i64,
    /// maximum number of active dials (0: `DEFAULT_MAX_PENDING_PEERS`)
    pub max_active_dials: i64,
    /// IP whitelist, disabled if None
    pub net_restrict: Option<Arc<Netlist>>,
    pub resolver: Option<Arc<dyn NodeResolver>>,
    pub dialer: Arc<dyn NodeDialer>,
    pub clock: Option<Arc<dyn Clock>>,
    pub rand: Option<GoRand>,
    /// Not in Go (tests): `dialHistoryExpiration`, `None` for the Go value (35 s).
    pub history_expiration: Option<Duration>,
    /// Not in Go: a random delay in `[0, history_jitter]`, drawn for every history entry (from a
    /// source of its own, so seeded `rand` sequences are not affected), added to the expiry of
    /// the entry. `None` for none: the dial scheduler of Go.
    pub history_jitter: Option<Duration>,
}

/// Go `dialTask`: the persistent state of a node to be dialed.
struct DialTask {
    /// index in the static pool; touched by the scheduler loop only
    static_pool_index: AtomicIsize,
    flags: ConnFlag,
    st: Mutex<TaskState>,
}

struct TaskState {
    dest: Node,
    /// Node-level change (KNOWN-ISSUES.md #2): the DNS name of a static node, kept after it
    /// first resolves to an IP so that a dial failure re-resolves the name instead of
    /// dialing the old address forever.
    host: Option<String>,
    last_resolved: AbsTime,
    resolve_delay: Duration,
}

/// The DNS name of a node (None for IP-address nodes, ENR-only or incomplete nodes).
fn dns_host(n: &Node) -> Option<String> {
    let h = n.host();
    if !h.is_empty() && h.parse::<std::net::IpAddr>().is_err() {
        Some(h)
    } else {
        None
    }
}

/// Go `dialError`: wraps an error that happened while dialing (not in the handshake).
enum DialErr {
    Dial,
    Setup,
}

struct Shared {
    self_id: ID,
    net_restrict: Option<Arc<Netlist>>,
    resolver: Option<Arc<dyn NodeResolver>>,
    dialer: Arc<dyn NodeDialer>,
    clock: Arc<dyn Clock>,
    setup: DialSetupFunc,
    cancel: Signal,
    done_tx: mpsc::UnboundedSender<Arc<DialTask>>,
}

type Ack = oneshot::Sender<()>;

enum Cmd {
    AddStatic(Node, Ack),
    RemoveStatic(Node, Ack),
    PeerAdded(ID, ConnFlag, Ack),
    PeerRemoved(ID, ConnFlag, Ack),
}

/// Go `dialScheduler`: plans node dials and dials nodes.
pub struct DialScheduler {
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    cancel: Signal,
    it: Arc<dyn NodeIterator>,
    handles: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    blocking: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for DialScheduler {
    fn drop(&mut self) {
        // A scheduler that is dropped without `stop` (for example when the task that owns a
        // server is cancelled after a panic) must still shut down its background work. The
        // readNodes task is a `spawn_blocking` task blocked inside `NodeIterator::next`;
        // unless the iterator is closed and the cancel signal is fired it never returns, and
        // dropping the tokio runtime waits forever for it.
        self.cancel.fire();
        self.it.close();
        if let Ok(mut hs) = self.handles.lock() {
            for h in hs.drain(..) {
                h.abort();
            }
        }
    }
}

struct LoopState {
    sh: Arc<Shared>,
    max_dial_peers: i64,
    max_active_dials: i64,
    rand: GoRand,
    history_expiration: Duration,
    history_jitter: Duration,
    jitter_rand: GoRand,

    dialing: HashMap<ID, Arc<DialTask>>,
    peers: HashMap<ID, ConnFlag>,
    dial_peers: i64,

    static_: HashMap<ID, Arc<DialTask>>,
    static_pool: Vec<Arc<DialTask>>,

    history: ExpHeap,
    history_timer: Option<Box<dyn Timer>>,
    history_timer_time: AbsTime,

    last_stats_log: AbsTime,
    done_since_last_log: usize,
}

impl DialScheduler {
    /// Go `newDialScheduler`. Must be called inside a tokio runtime.
    pub fn new(config: DialConfig, it: Arc<dyn NodeIterator>, setup: DialSetupFunc) -> DialScheduler {
        let clock: Arc<dyn Clock> = config.clock.unwrap_or_else(|| Arc::new(mclock::System));
        let rand = config.rand.unwrap_or_else(|| {
            let mut b = [0u8; 8];
            getrandom::fill(&mut b).expect("system randomness unavailable");
            GoRand::new(i64::from_be_bytes(b))
        });
        let max_active_dials = if config.max_active_dials == 0 { DEFAULT_MAX_PENDING_PEERS as i64 } else { config.max_active_dials };
        let cancel = Signal::new();
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (nodes_tx, nodes_rx) = mpsc::channel::<Node>(1);
        let sh = Arc::new(Shared {
            self_id: config.self_id,
            net_restrict: config.net_restrict,
            resolver: config.resolver,
            dialer: config.dialer,
            clock: clock.clone(),
            setup,
            cancel: cancel.clone(),
            done_tx,
        });
        let st = LoopState {
            sh,
            max_dial_peers: config.max_dial_peers,
            max_active_dials,
            rand,
            history_expiration: config.history_expiration.unwrap_or(DIAL_HISTORY_EXPIRATION),
            history_jitter: config.history_jitter.unwrap_or(Duration(0)),
            jitter_rand: {
                let mut b = [0u8; 8];
                getrandom::fill(&mut b).expect("system randomness unavailable");
                GoRand::new(i64::from_be_bytes(b))
            },
            dialing: HashMap::new(),
            peers: HashMap::new(),
            dial_peers: 0,
            static_: HashMap::new(),
            static_pool: vec![],
            history: ExpHeap::default(),
            history_timer: None,
            history_timer_time: AbsTime(0),
            last_stats_log: clock.now(),
            done_since_last_log: 0,
        };
        // Go `readNodes`.
        let handle = tokio::runtime::Handle::current();
        let (it2, cancel2) = (it.clone(), cancel.clone());
        let blocking = tokio::task::spawn_blocking(move || {
            while it2.next() {
                let Some(n) = it2.node() else { continue };
                handle.block_on(async {
                    tokio::select! {
                        _ = nodes_tx.send(n) => {}
                        _ = cancel2.wait() => {}
                    }
                });
            }
        });
        let loop_handle = tokio::spawn(st.run(it.clone(), nodes_rx, done_rx, cmd_rx));
        DialScheduler { cmd_tx, cancel, it, handles: Mutex::new(vec![loop_handle]), blocking: Mutex::new(Some(blocking)) }
    }

    /// Go `stop`.
    pub async fn stop(&self) {
        self.cancel.fire();
        let hs: Vec<_> = std::mem::take(&mut *self.handles.lock().unwrap());
        for h in hs {
            let _ = h.await;
        }
        let b = self.blocking.lock().unwrap().take();
        if let Some(b) = b {
            let _ = b.await;
        }
    }

    async fn send_cmd(&self, mk: impl FnOnce(Ack) -> Cmd) {
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.send(mk(tx)).is_err() {
            return;
        }
        tokio::select! {
            _ = rx => {}
            _ = self.cancel.wait() => {}
        }
    }

    /// Go `addStatic`: starts dialing the given node.
    pub async fn add_static(&self, n: Node) {
        self.send_cmd(|a| Cmd::AddStatic(n, a)).await
    }

    /// Go `removeStatic`: stops dialing the given node.
    pub async fn remove_static(&self, n: Node) {
        self.send_cmd(|a| Cmd::RemoveStatic(n, a)).await
    }

    /// Go `peerAdded`: updates the peer set.
    pub async fn peer_added(&self, c: &Conn) {
        let (id, flags) = (c.node().id(), c.flags());
        self.send_cmd(|a| Cmd::PeerAdded(id, flags, a)).await
    }

    /// Go `peerRemoved`.
    pub async fn peer_removed(&self, c: &Conn) {
        let (id, flags) = (c.node().id(), c.flags());
        self.send_cmd(|a| Cmd::PeerRemoved(id, flags, a)).await
    }
}

impl LoopState {
    /// Go `loop`.
    async fn run(
        mut self,
        it: Arc<dyn NodeIterator>,
        mut nodes_rx: mpsc::Receiver<Node>,
        mut done_rx: mpsc::UnboundedReceiver<Arc<DialTask>>,
        mut cmd_rx: mpsc::UnboundedReceiver<Cmd>,
    ) {
        // history_exp: the channel is drained when a timer is stopped after it has fired, like
        // Go's chan of capacity 1.
        let (hist_tx, mut hist_rx) = mpsc::unbounded_channel::<()>();
        let cancel = self.sh.cancel.clone();
        loop {
            let mut slots = self.free_dial_slots();
            slots -= self.start_static_dials(slots) as i64;
            let accept_nodes = slots > 0;
            self.rearm_history_timer(&hist_tx, &mut hist_rx).await;
            self.log_stats();

            tokio::select! {
                Some(node) = nodes_rx.recv(), if accept_nodes => {
                    match self.check_dial(&node) {
                        Err(e) => crate::log::trace_v("Discarding dial candidate", &[
                            ("id", crate::log::LogVal::id(&node.id())), ("ip", fmt_ip(&node).into()), ("reason", e.to_string().into())]),
                        Ok(()) => self.start_dial(Arc::new(DialTask::new(node, DYN_DIALED_CONN))),
                    }
                }
                Some(task) = done_rx.recv() => {
                    let id = task.dest().id();
                    self.dialing.remove(&id);
                    self.update_static_pool(&id);
                    self.done_since_last_log += 1;
                }
                Some(cmd) = cmd_rx.recv() => self.handle_cmd(cmd),
                Some(()) = hist_rx.recv() => self.expire_history(),
                _ = cancel.wait() => {
                    it.close();
                    break;
                }
            }
        }

        // stop_history_timer
        self.stop_history_timer(&mut hist_rx).await;
        for _ in 0..self.dialing.len() {
            let _ = done_rx.recv().await;
        }
    }

    fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::PeerAdded(id, flags, ack) => {
                if flags & (DYN_DIALED_CONN | STATIC_DIALED_CONN) != 0 {
                    self.dial_peers += 1;
                }
                self.peers.insert(id, flags);
                if let Some(task) = self.static_.get(&id).cloned() {
                    let idx = task.static_pool_index.load(Ordering::SeqCst);
                    if idx >= 0 {
                        self.remove_from_static_pool(idx as usize);
                    }
                }
                let _ = ack.send(());
            }
            Cmd::PeerRemoved(id, flags, ack) => {
                if flags & (DYN_DIALED_CONN | STATIC_DIALED_CONN) != 0 {
                    self.dial_peers -= 1;
                }
                self.peers.remove(&id);
                self.update_static_pool(&id);
                let _ = ack.send(());
            }
            Cmd::AddStatic(node, ack) => {
                let id = node.id();
                let exists = self.static_.contains_key(&id);
                crate::log::trace_v("Adding static node", &[("id", crate::log::LogVal::id(&id)), ("ip", fmt_ip(&node).into()), ("added", ((!exists).to_string()).into())]);
                if !exists {
                    let task = Arc::new(DialTask::new(node.clone(), STATIC_DIALED_CONN));
                    self.static_.insert(id, task.clone());
                    if self.check_dial(&node).is_ok() {
                        self.add_to_static_pool(task);
                    }
                }
                let _ = ack.send(());
            }
            Cmd::RemoveStatic(node, ack) => {
                let id = node.id();
                let task = self.static_.get(&id).cloned();
                crate::log::trace_v("Removing static node", &[("id", crate::log::LogVal::id(&id)), ("ok", (task.is_some().to_string()).into())]);
                if let Some(task) = task {
                    self.static_.remove(&id);
                    let idx = task.static_pool_index.load(Ordering::SeqCst);
                    if idx >= 0 {
                        self.remove_from_static_pool(idx as usize);
                    }
                }
                let _ = ack.send(());
            }
        }
    }

    /// Go `logStats`: prints dial statistics to the log.
    fn log_stats(&mut self) {
        let now = self.sh.clock.now();
        if self.last_stats_log.add(DIAL_STATS_LOG_INTERVAL) > now {
            return;
        }
        if self.dial_peers < DIAL_STATS_PEER_LIMIT && self.dial_peers < self.max_dial_peers {
            crate::log::info_v(
                "Looking for peers",
                &[
                    ("peercount", (self.peers.len().to_string()).into()),
                    ("tried", self.done_since_last_log.to_string().into()),
                    ("static", (self.static_.len().to_string()).into()),
                ],
            );
        }
        self.done_since_last_log = 0;
        self.last_stats_log = now;
    }

    /// Go `rearmHistoryTimer`: configures `history_timer` to fire when the next item in
    /// history expires.
    async fn rearm_history_timer(&mut self, tx: &mpsc::UnboundedSender<()>, rx: &mut mpsc::UnboundedReceiver<()>) {
        if self.history.is_empty() || self.history_timer_time == self.history.next_expiry() {
            return;
        }
        self.stop_history_timer(rx).await;
        self.history_timer_time = self.history.next_expiry();
        let timeout = self.history_timer_time.sub(self.sh.clock.now());
        let tx = tx.clone();
        self.history_timer = Some(self.sh.clock.after_func(
            timeout,
            Box::new(move || {
                let _ = tx.send(());
            }),
        ));
    }

    /// Go `stopHistoryTimer`: stops the timer and drains the channel if the timer already fired.
    async fn stop_history_timer(&mut self, rx: &mut mpsc::UnboundedReceiver<()>) {
        if let Some(t) = &self.history_timer {
            if !t.stop() {
                let _ = rx.recv().await;
            }
        }
    }

    /// Go `expireHistory`: removes expired items from `history`.
    fn expire_history(&mut self) {
        if let Some(t) = self.history_timer.take() {
            t.stop();
        }
        self.history_timer_time = AbsTime(0);
        let mut expired: Vec<String> = Vec::new();
        let now = self.sh.clock.now();
        self.history.expire(now, Some(&mut |k: &str| expired.push(k.to_string())));
        for hkey in expired {
            let mut id = ID::default();
            for (i, c) in hkey.chars().enumerate().take(32) {
                id.0[i] = c as u8;
            }
            self.update_static_pool(&id);
        }
    }

    /// Go `freeDialSlots`: returns the number of free dial slots. The result can be negative
    /// if some dials are still running but configuration changed.
    fn free_dial_slots(&self) -> i64 {
        let mut slots = (self.max_dial_peers - self.dial_peers) * 2;
        if slots > self.max_active_dials {
            slots = self.max_active_dials;
        }
        slots - self.dialing.len() as i64
    }

    /// Go `checkDial`: returns an error if node n should not be dialed.
    fn check_dial(&self, n: &Node) -> Result<(), DialCheckError> {
        if n.id() == self.sh.self_id {
            return Err(DialCheckError::SelfNode);
        }
        if n.stored_ip().is_some() && n.tcp() == 0 {
            // This check can trigger if a non-TCP node is found by discovery. If there is no
            // IP, the node is a static node and the actual endpoint will be resolved later in
            // dialTask.
            return Err(DialCheckError::NoPort);
        }
        if self.dialing.contains_key(&n.id()) {
            return Err(DialCheckError::AlreadyDialing);
        }
        if self.peers.contains_key(&n.id()) {
            return Err(DialCheckError::AlreadyConnected);
        }
        if let Some(nr) = &self.sh.net_restrict {
            // An unresolved DNS static node has no IP to check yet: let it into the static
            // pool and check the freshly resolved address before dialing (DialTask::run and
            // the next update_static_pool pass). Nodes without a hostname (discovery,
            // incomplete peers) still have to carry an allowed IP here.
            if n.stored_ip().map(|ip| nr.contains(&ip)).unwrap_or(false) {
                // allowed
            } else if dns_host(n).is_some() {
                // A DNS static peer may resolve to a different (allowed) address later: keep
                // it in the static pool and check the freshly resolved address before every
                // dial, also when a previous resolution was outside the whitelist.
            } else {
                return Err(DialCheckError::NotWhitelisted);
            }
        }
        if self.history_contains(&n.id()) {
            return Err(DialCheckError::RecentlyDialed);
        }
        Ok(())
    }

    fn history_contains(&self, id: &ID) -> bool {
        self.history.contains_bytes(&id.0)
    }

    /// Go `startStaticDials`: starts n static dial tasks.
    fn start_static_dials(&mut self, n: i64) -> usize {
        let mut started = 0;
        while (started as i64) < n && !self.static_pool.is_empty() {
            let idx = self.rand.intn(self.static_pool.len());
            let task = self.static_pool[idx].clone();
            self.start_dial(task);
            self.remove_from_static_pool(idx);
            started += 1;
        }
        started
    }

    /// Go `updateStaticPool`: attempts to move the given static dial back into `static_pool`.
    fn update_static_pool(&mut self, id: &ID) {
        if let Some(task) = self.static_.get(id).cloned() {
            if task.static_pool_index.load(Ordering::SeqCst) < 0 && self.check_dial(&task.dest()).is_ok() {
                self.add_to_static_pool(task);
            }
        }
    }

    /// Go `addToStaticPool`.
    fn add_to_static_pool(&mut self, task: Arc<DialTask>) {
        if task.static_pool_index.load(Ordering::SeqCst) >= 0 {
            panic!("attempt to add task to staticPool twice");
        }
        self.static_pool.push(task.clone());
        task.static_pool_index.store(self.static_pool.len() as isize - 1, Ordering::SeqCst);
    }

    /// Go `removeFromStaticPool`: swaps the task with the last one and shrinks the pool.
    fn remove_from_static_pool(&mut self, idx: usize) {
        let task = self.static_pool[idx].clone();
        let end = self.static_pool.len() - 1;
        self.static_pool.swap(idx, end);
        self.static_pool[idx].static_pool_index.store(idx as isize, Ordering::SeqCst);
        self.static_pool.pop();
        task.static_pool_index.store(-1, Ordering::SeqCst);
    }

    /// Go `startDial`: runs the given dial task in a separate task.
    fn start_dial(&mut self, task: Arc<DialTask>) {
        let dest = task.dest();
        crate::log::trace_v(
            "Starting p2p dial",
            &[("id", crate::log::LogVal::id(&dest.id())), ("ip", fmt_ip(&dest).into()), ("flag", flags_string(task.flags).into())],
        );
        let mut expiry = self.history_expiration;
        if self.history_jitter.0 > 0 {
            // microsecond resolution
            expiry = Duration(expiry.0 + self.jitter_rand.intn((self.history_jitter.0 / 1000) as usize + 1) as i64 * 1000);
        }
        self.history.add_bytes(&dest.id().0, self.sh.clock.now().add(expiry));
        self.dialing.insert(dest.id(), task.clone());
        let sh = self.sh.clone();
        tokio::spawn(async move {
            task.run(&sh).await;
            let _ = sh.done_tx.send(task);
        });
    }
}

fn fmt_ip(n: &Node) -> String {
    n.stored_ip().map(|i| i.to_string()).unwrap_or_else(|| "<nil>".into())
}

impl DialTask {
    /// Go `newDialTask`.
    fn new(dest: Node, flags: ConnFlag) -> DialTask {
        let host = dns_host(&dest);
        DialTask {
            static_pool_index: AtomicIsize::new(-1),
            flags,
            st: Mutex::new(TaskState { dest, host, last_resolved: AbsTime(0), resolve_delay: Duration(0) }),
        }
    }

    fn dest(&self) -> Node {
        self.st.lock().unwrap().dest.clone()
    }

    /// Whether the resolved destination is allowed by the netrestrict whitelist (always true
    /// when no whitelist is configured). Unresolved or IP-less nodes are not dialed when a
    /// whitelist is set, matching Go's checkDial.
    fn endpoint_allowed(&self, d: &Shared, dest: &Node) -> bool {
        match &d.net_restrict {
            None => true,
            Some(nr) => dest.stored_ip().map(|ip| nr.contains(&ip)).unwrap_or(false),
        }
    }

    /// Go `dialTask.run`.
    async fn run(&self, d: &Shared) {
        if self.need_resolve() && !self.resolve(d, false).await {
            return;
        }
        let dest = self.dest();
        if !self.endpoint_allowed(d, &dest) {
            return;
        }
        if let Err(DialErr::Dial) = self.dial(d, &dest).await {
            // For static nodes, resolve one more time if dialing fails. This re-resolution
            // bypasses the resolve delay: the peer just proved that its current address does
            // not work, so a name whose IP changed must be looked up again at once.
            if self.flags & STATIC_DIALED_CONN != 0 && self.resolve(d, true).await {
                let dest = self.dest();
                if self.endpoint_allowed(d, &dest) {
                    let _ = self.dial(d, &dest).await;
                }
            }
        }
    }

    fn need_resolve(&self) -> bool {
        // Static hostnames are always resolved again before a new dial attempt (the name may
        // have moved to a new IP, including after a previous address was rejected by
        // netrestrict); IP-address static peers need no resolution.
        self.flags & STATIC_DIALED_CONN != 0 && (self.dest().stored_ip().is_none() || dns_host(&self.dest()).is_some())
    }

    /// Go `dialTask.resolve`: attempts to find the current endpoint for the destination.
    ///
    /// Static hostname nodes are re-resolved through DNS (node-level change, KNOWN-ISSUES.md
    /// #2), so a name that resolves to a new IP after a peer restart is picked up. Other
    /// nodes use the discovery resolver as in Go. Resolving is normally limited to once per
    /// `resolve_delay` seconds; `force` bypasses that limit after a failed dial. For static
    /// peers the backoff is bounded by `MAX_STATIC_RESOLVE_DELAY` so an unresolved name that
    /// becomes resolvable is retried on the next dial-history cycle (within a minute) instead
    /// of backing off for an hour.
    async fn resolve(&self, d: &Shared, force: bool) -> bool {
        let is_static = self.flags & STATIC_DIALED_CONN != 0;
        let cap = if is_static { MAX_STATIC_RESOLVE_DELAY } else { MAX_RESOLVE_DELAY };
        // A static hostname is re-resolved on every dial-history cycle (the name may have
        // moved to a new IP); the throttle below is skipped for it. Other static nodes still
        // cap the delay at the cycle so a failed resolve is retried on the next cycle.
        let initial = if is_static && INITIAL_RESOLVE_DELAY.0 > cap.0 { cap } else { INITIAL_RESOLVE_DELAY };
        let (dest, host, mut delay, last) = {
            let mut st = self.st.lock().unwrap();
            if st.resolve_delay.0 == 0 {
                st.resolve_delay = initial;
            }
            (st.dest.clone(), st.host.clone(), st.resolve_delay, st.last_resolved)
        };
        // A static DNS name is re-resolved once per dial attempt; the dial-history cycle
        // (~35 s) bounds those attempts. A forced re-resolve after a failed dial can happen
        // in the middle of the cycle (after a connect timeout or a slow lookup), so gating
        // by `resolve_delay` here would skip the next cycle and halve the redial rate
        // (~70 s instead of ~35 s). Only non-hostname nodes keep Go's resolve backoff.
        let is_static_hostname = is_static && host.is_some();
        if !force && !is_static_hostname && last.0 > 0 && d.clock.now().sub(last) < delay {
            return false;
        }
        let resolved: Option<Node> = match host {
            Some(host) => {
                // Node-level change (KNOWN-ISSUES.md #2): a static hostname is re-resolved
                // through the injected resolver (which in the node handles hostnames via DNS
                // off the async workers), with the system resolver as fallback). The task
                // keeps `host`; the resolved node keeps it too and carries the current IP,
                // so the dial itself does no blocking lookup.
                match &d.resolver {
                    Some(resolver) => resolver.resolve(&dest).await,
                    None => match tokio::task::spawn_blocking(move || crate::enode::lookup_ip(&host)).await {
                        Ok(Ok(ips)) if !ips.is_empty() => crate::enode::node_with_resolved_ip(&dest, ips[0]),
                        _ => None,
                    },
                }
            }
            None => match &d.resolver {
                Some(resolver) => resolver.resolve(&dest).await,
                None => return false,
            },
        };
        let mut st = self.st.lock().unwrap();
        st.last_resolved = d.clock.now();
        match resolved {
            None => {
                delay = Duration(delay.0 * 2);
                if delay > cap {
                    delay = cap;
                }
                st.resolve_delay = delay;
                crate::log::debug_v("Resolving node failed", &[("id", crate::log::LogVal::id(&dest.id())), ("newdelay", delay.go_string().into())]);
                false
            }
            Some(n) => {
                st.resolve_delay = initial;
                st.dest = n.clone();
                crate::log::debug_v("Resolved node", &[("id", crate::log::LogVal::id(&n.id())), ("addr", node_addr(&n).into())]);
                true
            }
        }
    }

    /// Go `dialTask.dial`: performs the actual connection attempt.
    async fn dial(&self, d: &Shared, dest: &Node) -> Result<(), DialErr> {
        let fd = match d.dialer.dial(d.cancel.clone(), dest).await {
            Ok(fd) => fd,
            Err(e) => {
                crate::log::trace_v(
                    "Dial error",
                    &[("id", crate::log::LogVal::id(&dest.id())), ("addr", node_addr(dest).into()), ("conn", flags_string(self.flags).into()), ("err", e.to_string().into())],
                );
                return Err(DialErr::Dial);
            }
        };
        let fd = crate::metrics::new_metered_conn(fd, false);
        (d.setup)(fd, self.flags, dest.clone()).await.map_err(|_| DialErr::Setup)
    }
}
