//! Port of `p2p/dial_test.go`. Rounds, dialer, resolver and iterator mirror the Go test
//! framework; the simulated clock and `rand.New(rand.NewSource(0x1111))` are the same.

use crate::conn::{Addr, Conn, ConnFlag, DYN_DIALED_CONN, INBOUND_CONN, STATIC_DIALED_CONN};
use crate::dial::*;
use crate::enode::{Node, NodeIterator, ID};
use crate::gorand::GoRand;
use crate::netutil::Netlist;
use crate::test_util::{new_node, uint_id};
use crate::conn::NetConn;
use crate::util::{BoxFuture, Signal};
use quorum_common::duration::Duration;
use quorum_common::mclock::{Clock, Simulated};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use tokio::sync::{mpsc, oneshot};

enum Op {
    AddStatic(Node),
    RemoveStatic(Node),
}

#[derive(Default)]
struct Round {
    peers_added: Vec<(ConnFlag, Node)>,
    peers_removed: Vec<ID>,
    update: Vec<Op>,
    discovered: Vec<Node>,
    succeeded: Vec<ID>,
    failed: Vec<ID>,
    want_resolves: HashMap<ID, Option<Node>>,
    want_new_dials: Vec<Node>,
}

// ---- iterator -------------------------------------------------------------------------

#[derive(Default)]
struct IterState {
    cur: Option<Node>,
    buf: Vec<Node>,
    closed: bool,
}

#[derive(Default)]
struct TestIterator {
    st: Mutex<IterState>,
    cond: Condvar,
}

impl TestIterator {
    fn add_nodes(&self, nodes: Vec<Node>) {
        let mut st = self.st.lock().unwrap();
        st.buf.extend(nodes);
        self.cond.notify_one();
    }
}

impl NodeIterator for TestIterator {
    fn next(&self) -> bool {
        let mut st = self.st.lock().unwrap();
        st.cur = None;
        while st.buf.is_empty() && !st.closed {
            st = self.cond.wait(st).unwrap();
        }
        if st.closed {
            return false;
        }
        st.cur = Some(st.buf.remove(0));
        true
    }

    fn node(&self) -> Option<Node> {
        self.st.lock().unwrap().cur.clone()
    }

    fn close(&self) {
        let mut st = self.st.lock().unwrap();
        st.closed = true;
        st.buf.clear();
        self.cond.notify_one();
    }
}

// ---- dialer ---------------------------------------------------------------------------

struct Req {
    n: Node,
    unblock: oneshot::Sender<bool>,
}

struct TestDialer {
    init: mpsc::UnboundedSender<Req>,
}

impl NodeDialer for TestDialer {
    fn dial<'a>(&'a self, ctx: Signal, n: &'a Node) -> BoxFuture<'a, std::io::Result<NetConn>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            if self.init.send(Req { n: n.clone(), unblock: tx }).is_err() {
                return Err(std::io::Error::other("context canceled"));
            }
            tokio::select! {
                r = rx => match r {
                    Ok(false) => Ok(NetConn { stream: Box::new(tokio::io::duplex(64).0), local: Addr::Pipe, remote: Addr::Pipe }),
                    _ => Err(std::io::Error::other("oops")),
                },
                _ = ctx.wait() => Err(std::io::Error::other("context canceled")),
            }
        })
    }
}

struct DialerSide {
    init_rx: mpsc::UnboundedReceiver<Req>,
    blocked: HashMap<ID, Req>,
}

fn same_node(a: &Node, b: &Node) -> bool {
    a.to_string() == b.to_string() && a.seq() == b.seq()
}

impl DialerSide {
    /// Go `waitForDials`.
    async fn wait_for_dials(&mut self, nodes: &[Node]) -> Result<(), String> {
        let mut waitset: HashMap<ID, &Node> = nodes.iter().map(|n| (n.id(), n)).collect();
        let timeout = tokio::time::sleep(std::time::Duration::from_secs(1));
        tokio::pin!(timeout);
        while !waitset.is_empty() {
            tokio::select! {
                Some(req) = self.init_rx.recv() => {
                    let Some(want) = waitset.get(&req.n.id()) else {
                        return Err(format!("attempt to dial unexpected node {}", req.n.id()));
                    };
                    if !same_node(&req.n, want) {
                        return Err(format!("ENR of dialed node {} does not match test", req.n.id()));
                    }
                    waitset.remove(&req.n.id());
                    self.blocked.insert(req.n.id(), req);
                }
                _ = &mut timeout => {
                    let ids: Vec<String> = waitset.keys().map(|i| i.to_string()).collect();
                    return Err(format!("timed out waiting for dials to {ids:?}"));
                }
            }
        }
        self.check_unexpected_dial().await
    }

    async fn check_unexpected_dial(&mut self) -> Result<(), String> {
        tokio::select! {
            Some(req) = self.init_rx.recv() => Err(format!("attempt to dial unexpected node {}", req.n.id())),
            _ = tokio::time::sleep(std::time::Duration::from_millis(150)) => Ok(()),
        }
    }

    /// Go `completeDials`.
    fn complete_dials(&mut self, ids: &[ID], fail: bool) -> Result<(), String> {
        for id in ids {
            let Some(req) = self.blocked.remove(id) else { return Err(format!("can't complete dial to {id}")) };
            let _ = req.unblock.send(fail);
        }
        Ok(())
    }
}

// ---- resolver -------------------------------------------------------------------------

#[derive(Default)]
struct TestResolver {
    st: Mutex<(Vec<ID>, HashMap<ID, Option<Node>>)>,
}

impl TestResolver {
    fn set_answers(&self, m: HashMap<ID, Option<Node>>) {
        let mut st = self.st.lock().unwrap();
        st.1 = m;
        st.0.clear();
    }

    fn check_calls(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.0.iter().all(|id| st.1.contains_key(id))
    }
}

impl NodeResolver for TestResolver {
    fn resolve<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Option<Node>> {
        Box::pin(async move {
            let mut st = self.st.lock().unwrap();
            st.0.push(n.id());
            st.1.get(&n.id()).cloned().flatten()
        })
    }
}

// ---- runner ---------------------------------------------------------------------------

struct Cfg {
    max_active_dials: i64,
    max_dial_peers: i64,
    net_restrict: Option<Netlist>,
}

async fn run_dial_test(config: Cfg, rounds: Vec<Round>) {
    let clock = Simulated::new();
    let iterator = Arc::new(TestIterator::default());
    let (init_tx, init_rx) = mpsc::unbounded_channel();
    let mut dialer = DialerSide { init_rx, blocked: HashMap::new() };
    let resolver = Arc::new(TestResolver::default());
    let mut peers: HashMap<ID, ()> = HashMap::new();
    let (setup_tx, mut setup_rx) = mpsc::unbounded_channel::<ID>();

    let cfg = DialConfig {
        self_id: ID::default(),
        max_dial_peers: config.max_dial_peers,
        max_active_dials: config.max_active_dials,
        net_restrict: config.net_restrict.map(Arc::new),
        resolver: Some(resolver.clone()),
        dialer: Arc::new(TestDialer { init: init_tx }),
        clock: Some(Arc::new(clock.clone())),
        rand: Some(GoRand::new(0x1111)),
        history_expiration: None,
        history_jitter: None,
    };

    // The setup function runs on the dial task and adds the peer.
    let sched: Arc<tokio::sync::OnceCell<Arc<DialScheduler>>> = Arc::new(tokio::sync::OnceCell::new());
    let sched2 = sched.clone();
    let setup: DialSetupFunc = Arc::new(move |_fd, f, node| {
        let sched = sched2.clone();
        let tx = setup_tx.clone();
        Box::pin(async move {
            let conn = Conn::new(Addr::Pipe, Addr::Pipe, None, node.clone(), f);
            sched.get().unwrap().peer_added(&conn).await;
            let _ = tx.send(node.id());
            Ok(())
        })
    });
    let ds = Arc::new(DialScheduler::new(cfg, iterator.clone(), setup));
    sched.set(ds.clone()).ok();

    let mut conns: HashMap<ID, Conn> = HashMap::new();
    for (i, round) in rounds.into_iter().enumerate() {
        // Apply peer set updates.
        for (flags, node) in &round.peers_added {
            assert!(!peers.contains_key(&node.id()), "round {i}: peer {} already connected", node.id());
            let c = Conn::new(Addr::Pipe, Addr::Pipe, None, node.clone(), *flags);
            ds.peer_added(&c).await;
            peers.insert(node.id(), ());
            conns.insert(node.id(), c);
        }
        for id in &round.peers_removed {
            let c = conns.get(id).unwrap_or_else(|| panic!("round {i}: can't remove non-existent peer {id}"));
            ds.peer_removed(c).await;
        }

        // Init round.
        resolver.set_answers(round.want_resolves.clone());
        for op in round.update {
            match op {
                Op::AddStatic(n) => ds.add_static(n).await,
                Op::RemoveStatic(n) => ds.remove_static(n).await,
            }
        }
        iterator.add_nodes(round.discovered);

        // Unblock dial tasks.
        dialer.complete_dials(&round.succeeded, false).unwrap_or_else(|e| panic!("round {i}: {e}"));
        for _ in &round.succeeded {
            let id = setup_rx.recv().await.unwrap();
            peers.insert(id, ());
        }
        dialer.complete_dials(&round.failed, true).unwrap_or_else(|e| panic!("round {i}: {e}"));

        // Wait for new tasks.
        dialer.wait_for_dials(&round.want_new_dials).await.unwrap_or_else(|e| panic!("round {i}: {e}"));
        assert!(resolver.check_calls(), "round {i}: unexpected calls to Resolve: {:?}", resolver.st.lock().unwrap().0);

        let c2 = clock.clone();
        tokio::task::spawn_blocking(move || c2.run(Duration(16 * 1_000_000_000))).await.unwrap();
    }
    ds.stop().await;
}

fn n(id: u16, addr: &str) -> Node {
    new_node(uint_id(id), addr)
}

fn conn_of(flags: ConnFlag, node: Node) -> (ConnFlag, Node) {
    (flags, node)
}

#[tokio::test(flavor = "multi_thread")]
async fn dial_sched_dyn_dial() {
    let a = "127.0.0.1:30303";
    run_dial_test(
        Cfg { max_active_dials: 5, max_dial_peers: 4, net_restrict: None },
        vec![
            Round {
                peers_added: vec![
                    conn_of(STATIC_DIALED_CONN, n(0x00, "")),
                    conn_of(DYN_DIALED_CONN, n(0x01, "")),
                    conn_of(DYN_DIALED_CONN, n(0x02, "")),
                ],
                discovered: vec![
                    n(0x00, a), // not dialed because already connected as static peer
                    n(0x02, a), // ...
                    n(0x03, a),
                    n(0x04, a),
                    n(0x05, a), // not dialed because there are only two slots
                    n(0x06, a), // ...
                    n(0x07, a), // ...
                    n(0x08, a), // ...
                ],
                want_new_dials: vec![n(0x03, a), n(0x04, a)],
                ..Default::default()
            },
            // One dial completes, others are launched.
            Round { failed: vec![uint_id(0x04)], want_new_dials: vec![n(0x05, a)], ..Default::default() },
            // Dial to 0x03 completes, filling the last slot. 0x05 fails.
            Round {
                succeeded: vec![uint_id(0x03)],
                failed: vec![uint_id(0x05)],
                discovered: vec![n(0x09, a)], // not dialed because there are no free slots
                ..Default::default()
            },
            // 3 peers drop off, creating 6 dial slots. Check that 5 of those slots are used
            // (maxActiveDials=5).
            Round {
                peers_removed: vec![uint_id(0x00), uint_id(0x01), uint_id(0x02)],
                discovered: vec![n(0x0a, a), n(0x0b, a), n(0x0c, a), n(0x0d, a), n(0x0f, a)],
                want_new_dials: vec![n(0x06, a), n(0x07, a), n(0x08, a), n(0x09, a), n(0x0a, a)],
                ..Default::default()
            },
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dial_sched_net_restrict() {
    let nodes = vec![
        n(0x01, "127.0.0.1:30303"),
        n(0x02, "127.0.0.2:30303"),
        n(0x03, "127.0.0.3:30303"),
        n(0x04, "127.0.0.4:30303"),
        n(0x05, "127.0.2.5:30303"),
        n(0x06, "127.0.2.6:30303"),
        n(0x07, "127.0.2.7:30303"),
        n(0x08, "127.0.2.8:30303"),
    ];
    let mut nr = Netlist::default();
    nr.add("127.0.2.0/24");
    run_dial_test(
        Cfg { max_active_dials: 10, max_dial_peers: 10, net_restrict: Some(nr) },
        vec![
            Round { discovered: nodes.clone(), want_new_dials: nodes[4..8].to_vec(), ..Default::default() },
            Round { succeeded: nodes[4..8].iter().map(|x| x.id()).collect(), ..Default::default() },
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dial_sched_static_dial() {
    run_dial_test(
        Cfg { max_active_dials: 5, max_dial_peers: 4, net_restrict: None },
        vec![
            // Static dials are launched for the nodes that aren't yet connected.
            Round {
                peers_added: vec![
                    conn_of(DYN_DIALED_CONN, n(0x01, "127.0.0.1:30303")),
                    conn_of(DYN_DIALED_CONN, n(0x02, "127.0.0.2:30303")),
                ],
                update: vec![
                    // These two are not dialed because they're already connected as dynamic peers.
                    Op::AddStatic(n(0x01, "127.0.0.1:30303")),
                    Op::AddStatic(n(0x02, "127.0.0.2:30303")),
                    // These nodes will be dialed:
                    Op::AddStatic(n(0x03, "127.0.0.3:30303")),
                    Op::AddStatic(n(0x04, "127.0.0.4:30303")),
                    Op::AddStatic(n(0x05, "127.0.0.5:30303")),
                    Op::AddStatic(n(0x06, "127.0.0.6:30303")),
                    Op::AddStatic(n(0x07, "127.0.0.7:30303")),
                    Op::AddStatic(n(0x08, "127.0.0.8:30303")),
                    Op::AddStatic(n(0x09, "127.0.0.9:30303")),
                ],
                want_new_dials: vec![
                    n(0x03, "127.0.0.3:30303"),
                    n(0x04, "127.0.0.4:30303"),
                    n(0x05, "127.0.0.5:30303"),
                    n(0x06, "127.0.0.6:30303"),
                ],
                ..Default::default()
            },
            // Dial to 0x03 completes, filling a peer slot. One slot remains, two dials are
            // launched to attempt to fill it.
            Round {
                succeeded: vec![uint_id(0x03)],
                failed: vec![uint_id(0x04), uint_id(0x05), uint_id(0x06)],
                want_resolves: [(uint_id(0x04), None), (uint_id(0x05), None), (uint_id(0x06), None)].into_iter().collect(),
                want_new_dials: vec![n(0x08, "127.0.0.8:30303"), n(0x09, "127.0.0.9:30303")],
                ..Default::default()
            },
            // Peer 0x01 drops and 0x07 connects as inbound peer. Only 0x01 is dialed.
            Round {
                peers_added: vec![conn_of(INBOUND_CONN, n(0x07, "127.0.0.7:30303"))],
                peers_removed: vec![uint_id(0x01)],
                want_new_dials: vec![n(0x01, "127.0.0.1:30303")],
                ..Default::default()
            },
        ],
    )
    .await;
}

// This test checks that removing static nodes stops connecting to them.
#[tokio::test(flavor = "multi_thread")]
async fn dial_sched_remove_static() {
    run_dial_test(
        Cfg { max_active_dials: 1, max_dial_peers: 1, net_restrict: None },
        vec![
            // Add static nodes.
            Round {
                update: vec![
                    Op::AddStatic(n(0x01, "127.0.0.1:30303")),
                    Op::AddStatic(n(0x02, "127.0.0.2:30303")),
                    Op::AddStatic(n(0x03, "127.0.0.3:30303")),
                ],
                want_new_dials: vec![n(0x01, "127.0.0.1:30303")],
                ..Default::default()
            },
            // Dial to 0x01 fails.
            Round {
                failed: vec![uint_id(0x01)],
                want_resolves: [(uint_id(0x01), None)].into_iter().collect(),
                want_new_dials: vec![n(0x02, "127.0.0.2:30303")],
                ..Default::default()
            },
            // All static nodes are removed. 0x01 is in history, 0x02 is being dialed, 0x03 is
            // in staticPool.
            Round {
                update: vec![
                    Op::RemoveStatic(n(0x01, "127.0.0.1:30303")),
                    Op::RemoveStatic(n(0x02, "127.0.0.2:30303")),
                    Op::RemoveStatic(n(0x03, "127.0.0.3:30303")),
                ],
                failed: vec![uint_id(0x02)],
                want_resolves: [(uint_id(0x02), None)].into_iter().collect(),
                ..Default::default()
            },
            // Since all static nodes are removed, they should not be dialed again.
            Round::default(),
            Round::default(),
            Round::default(),
        ],
    )
    .await;
}

// This test checks that static dials are selected at random.
#[tokio::test(flavor = "multi_thread")]
async fn dial_sched_many_static_nodes() {
    run_dial_test(
        Cfg { max_active_dials: 0, max_dial_peers: 2, net_restrict: None },
        vec![
            Round {
                peers_added: vec![conn_of(DYN_DIALED_CONN, n(0xFFFE, "")), conn_of(DYN_DIALED_CONN, n(0xFFFF, ""))],
                update: (0..2000u16).map(|id| Op::AddStatic(n(id, "127.0.0.1:30303"))).collect(),
                ..Default::default()
            },
            Round {
                peers_removed: vec![uint_id(0xFFFE), uint_id(0xFFFF)],
                want_new_dials: vec![
                    n(0x0085, "127.0.0.1:30303"),
                    n(0x02dc, "127.0.0.1:30303"),
                    n(0x0285, "127.0.0.1:30303"),
                    n(0x00cb, "127.0.0.1:30303"),
                ],
                ..Default::default()
            },
        ],
    )
    .await;
}

// This test checks that past dials are not retried for some time.
#[tokio::test(flavor = "multi_thread")]
async fn dial_sched_history() {
    run_dial_test(
        Cfg { max_active_dials: 3, max_dial_peers: 3, net_restrict: None },
        vec![
            Round {
                update: vec![
                    Op::AddStatic(n(0x01, "127.0.0.1:30303")),
                    Op::AddStatic(n(0x02, "127.0.0.2:30303")),
                    Op::AddStatic(n(0x03, "127.0.0.3:30303")),
                ],
                want_new_dials: vec![n(0x01, "127.0.0.1:30303"), n(0x02, "127.0.0.2:30303"), n(0x03, "127.0.0.3:30303")],
                ..Default::default()
            },
            // No new tasks are launched in this round because all static nodes are either
            // connected or still being dialed.
            Round {
                succeeded: vec![uint_id(0x01), uint_id(0x02)],
                failed: vec![uint_id(0x03)],
                want_resolves: [(uint_id(0x03), None)].into_iter().collect(),
                ..Default::default()
            },
            // Nothing happens in this round because we're waiting for node 0x3's history entry
            // to expire.
            Round::default(),
            // The cache entry for node 0x03 has expired and is retried.
            Round { want_new_dials: vec![n(0x03, "127.0.0.3:30303")], ..Default::default() },
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dial_sched_resolve() {
    let node = n(0x01, "");
    let resolved = n(0x01, "127.0.0.1:30303");
    let resolved2 = n(0x01, "127.0.0.55:30303");
    run_dial_test(
        Cfg { max_active_dials: 1, max_dial_peers: 1, net_restrict: None },
        vec![
            Round {
                update: vec![Op::AddStatic(node)],
                want_resolves: [(uint_id(0x01), Some(resolved.clone()))].into_iter().collect(),
                want_new_dials: vec![resolved],
                ..Default::default()
            },
            Round {
                failed: vec![uint_id(0x01)],
                want_resolves: [(uint_id(0x01), Some(resolved2.clone()))].into_iter().collect(),
                want_new_dials: vec![resolved2],
                ..Default::default()
            },
        ],
    )
    .await;
}

// ---- Issue 2: static-peer hostname re-resolution --------------------------------------

/// The public key used by the issue-2 static hostname nodes (the test fixture of the other
/// p2p tests); the hostname is never looked up in real DNS in these tests.
const STATIC_PK: &str = "ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef";

/// A static peer configured by DNS name, parsed through the lenient static parser that
/// keeps the hostname instead of resolving it at start-up.
fn hostname_node(host: &str) -> Node {
    let n = crate::enode::parse_v4_static(&format!("enode://{STATIC_PK}@{host}:30303")).unwrap();
    assert_eq!(n.host(), host, "hostname must be preserved by enode parsing");
    n
}

/// A fake resolver, scripted per call: the answers are returned in order, then `fallback`
/// for every further call. No real DNS lookup is performed. For hostname nodes it acts as
/// the DNS resolver, returning a copy of the node with the scripted IP set.
struct ScriptedResolver {
    calls: Mutex<usize>,
    hosts: Mutex<Vec<String>>,
    answers: Mutex<VecDeque<Option<std::net::IpAddr>>>,
    fallback: Option<std::net::IpAddr>,
}

impl ScriptedResolver {
    fn new(answers: Vec<Option<std::net::IpAddr>>, fallback: Option<std::net::IpAddr>) -> Self {
        ScriptedResolver { calls: Mutex::new(0), hosts: Mutex::new(Vec::new()), answers: Mutex::new(answers.into()), fallback }
    }

    fn call_count(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

/// A copy of `n` with the same identity, hostname and ports, plus the resolved IP: what a
/// DNS resolver hands back to the dial scheduler. Written with the public enode/enr API so
/// the regression tests also compile against the old dial scheduler.
fn resolved_node(n: &Node, ip: std::net::IpAddr) -> Option<Node> {
    let pk = n.pubkey()?;
    let mut r = crate::enr::Record::new();
    let host = n.host();
    if !host.is_empty() {
        r.set(&crate::enr::Hostname(host));
    }
    r.set(&crate::enr::Ip(ip));
    if n.tcp() != 0 {
        r.set(&crate::enr::Tcp(n.tcp()));
    }
    if n.udp() != 0 {
        r.set(&crate::enr::Udp(n.udp()));
    }
    if n.raft_port() != 0 {
        r.set(&crate::enr::RaftPort(n.raft_port()));
    }
    crate::enode::sign_v4_compat(&mut r, &pk);
    Some(Node::from_parts(r, n.id()))
}

impl NodeResolver for ScriptedResolver {
    fn resolve<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Option<Node>> {
        Box::pin(async move {
            *self.calls.lock().unwrap() += 1;
            self.hosts.lock().unwrap().push(n.host());
            let ip = match self.answers.lock().unwrap().pop_front() {
                Some(a) => a,
                None => self.fallback,
            };
            ip.and_then(|ip| resolved_node(n, ip))
        })
    }
}

/// A fake dialer that records the simulated start time of every dial, then advances the
/// simulated clock by `delay` before failing, like a dial that ran into its connect timeout.
struct SlowDialer {
    clock: Simulated,
    delay: Duration,
    dials: Arc<Mutex<Vec<(i64, Node)>>>,
}

impl NodeDialer for SlowDialer {
    fn dial<'a>(&'a self, _ctx: Signal, dest: &'a Node) -> BoxFuture<'a, std::io::Result<NetConn>> {
        Box::pin(async move {
            let start = self.clock.now().0;
            self.dials.lock().unwrap().push((start, dest.clone()));
            self.clock.run(self.delay);
            Err(std::io::Error::other("dial timeout"))
        })
    }
}

/// A fake dialer that records every destination and fails immediately (no socket is opened).
struct RecordingDialer {
    dials: Arc<Mutex<Vec<Node>>>,
}

impl NodeDialer for RecordingDialer {
    fn dial<'a>(&'a self, _ctx: Signal, dest: &'a Node) -> BoxFuture<'a, std::io::Result<NetConn>> {
        Box::pin(async move {
            self.dials.lock().unwrap().push(dest.clone());
            Err(std::io::Error::other("test dial failure"))
        })
    }
}

async fn advance_sim(clock: &Simulated, millis: i64) {
    let c = clock.clone();
    tokio::task::spawn_blocking(move || c.run(Duration(millis * 1_000_000))).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
}

async fn wait_real(cond: impl Fn() -> bool) -> bool {
    for _ in 0..400 {
        if cond() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    false
}

struct EmptyIterator;

impl NodeIterator for EmptyIterator {
    fn next(&self) -> bool {
        false
    }
    fn node(&self) -> Option<Node> {
        None
    }
    fn close(&self) {}
}

fn test_setup() -> DialSetupFunc {
    Arc::new(|_fd, _flags, _node| Box::pin(async { Ok(()) }))
}

fn static_cfg_with_resolver(
    dns: Arc<dyn NodeResolver>,
    net_restrict: Option<Netlist>,
    dials: Arc<Mutex<Vec<Node>>>,
    clock: &Simulated,
) -> DialConfig {
    DialConfig {
        self_id: ID::default(),
        max_dial_peers: 1,
        max_active_dials: 1,
        net_restrict: net_restrict.map(Arc::new),
        resolver: Some(dns),
        dialer: Arc::new(RecordingDialer { dials }),
        clock: Some(Arc::new(clock.clone())),
        rand: Some(GoRand::new(0x1111)),
        history_expiration: None,
        history_jitter: None,
    }
}

fn static_cfg(dns: Arc<ScriptedResolver>, dials: Arc<Mutex<Vec<Node>>>, clock: &Simulated) -> DialConfig {
    static_cfg_with_resolver(dns, None, dials, clock)
}

/// (a) A static peer whose DNS name first resolves to IP1 and then moves to IP2: after the
/// dial to IP1 fails, the peer's hostname is re-resolved through the injected DNS resolver
/// and the next dial goes to IP2, not to the stale address and without waiting for the
/// resolver backoff.
#[tokio::test(flavor = "multi_thread")]
async fn static_dial_failure_reresolves_to_new_ip() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let ip1: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let ip2: std::net::IpAddr = "127.0.0.2".parse().unwrap();
    let dns = Arc::new(ScriptedResolver::new(
        vec![Some(ip1), Some(ip2)],
        Some(ip2),
    ));
    let dials = Arc::new(Mutex::new(Vec::new()));
    let ds = Arc::new(DialScheduler::new(
        static_cfg(dns.clone(), dials.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    let node = hostname_node("validator-1.test");
    ds.add_static(node).await;

    assert!(wait_real(|| dials.lock().unwrap().len() >= 2).await, "hostname static peer was not dialed once at IP1 and again at IP2");
    let d = dials.lock().unwrap().clone();
    assert_eq!(d[0].ip(), Some(ip1), "first dial must target the first DNS answer");
    assert_eq!(d[1].ip(), Some(ip2), "after the failed dial the name must be re-resolved and dialed at IP2");
    assert_eq!(d[0].id(), d[1].id(), "both dials are for the same peer identity");
    assert_eq!(d[1].host(), "validator-1.test", "the resolved node keeps the hostname for later re-resolution");
    assert_eq!(d[1].ip(), Some(ip2), "the dialed node uses its stored resolved IP, not another DNS lookup");
    let hosts = dns.hosts.lock().unwrap().clone();
    assert!(hosts.iter().all(|h| h == "validator-1.test"), "DNS lookups must use the static hostname: {hosts:?}");
    assert!(dns.call_count() >= 2, "the hostname was not looked up again after the failed dial");
    ds.stop().await;
}

/// (b) A static peer whose DNS name does not resolve at start-up must stay in the static
/// set and be retried (with a bounded backoff) through DNS until it resolves; the old code
/// skipped the name at parse time or never dialed it.
#[tokio::test(flavor = "multi_thread")]
async fn static_dial_unresolved_at_startup_is_retried() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let ip1: std::net::IpAddr = "127.0.0.3".parse().unwrap();
    // The first lookup fails (DNS not ready at start-up), every later lookup answers IP1.
    let dns = Arc::new(ScriptedResolver::new(vec![None], Some(ip1)));
    let dials = Arc::new(Mutex::new(Vec::new()));
    let ds = Arc::new(DialScheduler::new(
        static_cfg(dns.clone(), dials.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    ds.add_static(hostname_node("validator-2.test")).await;

    assert!(wait_real(|| dns.call_count() >= 1).await, "start-up DNS lookup was never attempted");
    assert!(dials.lock().unwrap().is_empty(), "an unresolved static peer must not be dialed before it resolves");

    // DNS becomes available immediately after the first failed lookup. The peer must be
    // retried and dialed on the next dial-history cycle (about 35 s), not stuck in an
    // hour-long backoff or skipped past the 60 s bound by the resolve delay.
    for _ in 0..40 {
        if !dials.lock().unwrap().is_empty() {
            break;
        }
        advance_sim(&clock, 1000).await;
    }
    // The clock is now frozen at the end of the 40 s window. Give the scheduler and the
    // tasks it spawned real CPU time to react to the simulated timers that fired in that
    // window (they can be starved under host load), without moving simulated time further.
    let _ = wait_real(|| !dials.lock().unwrap().is_empty()).await;
    let d = dials.lock().unwrap().clone();
    assert!(
        !d.is_empty(),
        "unresolved static hostname was not retried within 40 simulated seconds (DNS lookup calls: {})",
        dns.call_count()
    );
    assert_eq!(d[0].ip(), Some(ip1), "the retried static peer must be dialed at its freshly resolved address");
    assert_eq!(d[0].ip(), Some(ip1));
    assert_eq!(d[0].host(), "validator-2.test", "the resolved node keeps the hostname");
    assert!(dns.call_count() >= 2, "the first failed DNS lookup must be retried");
    ds.stop().await;
}

/// A static peer configured by DNS name: the hostname stays on the task for the life of
/// the dial (so every failed dial can resolve it again), while the dial itself uses the
/// freshly resolved IP and never calls blocking DNS through `Node::ip`.
#[tokio::test(flavor = "multi_thread")]
async fn static_dial_hostname_failure_resolves_again() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let ip1: std::net::IpAddr = "127.0.0.4".parse().unwrap();
    let ip2: std::net::IpAddr = "127.0.0.5".parse().unwrap();
    let ip3: std::net::IpAddr = "127.0.0.6".parse().unwrap();
    let dns = Arc::new(ScriptedResolver::new(
        vec![Some(ip1), Some(ip2), Some(ip3)],
        Some(ip3),
    ));
    let dials = Arc::new(Mutex::new(Vec::new()));
    let ds = Arc::new(DialScheduler::new(
        static_cfg(dns.clone(), dials.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    let node = hostname_node("validator-3.test");
    assert_eq!(node.host(), "validator-3.test");
    ds.add_static(node).await;

    assert!(wait_real(|| dials.lock().unwrap().len() >= 2).await, "hostname static peer was not re-resolved after the first failed dial");
    // The dial to IP2 also fails; after the dial-history expiry the peer is retried and
    // its hostname resolved once more to IP3.
    for _ in 0..90 {
        if dials.lock().unwrap().last().and_then(|n| n.ip()) == Some(ip3) {
            break;
        }
        advance_sim(&clock, 1000).await;
    }
    // Allow the tasks to process the timers that fired at the end of the 90 s window; the
    // simulated clock stays frozen at that deadline.
    let _ = wait_real(|| dials.lock().unwrap().last().and_then(|n| n.ip()) == Some(ip3)).await;
    let d = dials.lock().unwrap().clone();
    assert_eq!(d.last().and_then(|n| n.ip()), Some(ip3), "hostname static peer was not re-resolved and re-dialed after repeated failures: {d:?}");
    assert_eq!(d[0].ip(), Some(ip1));
    assert_eq!(d[1].ip(), Some(ip2));
    assert!(d.iter().all(|n| n.host() == "validator-3.test"), "dialed nodes keep the hostname");
    assert!(d.iter().all(|n| n.ip().is_some()), "dialed nodes carry the resolved IP");
    assert!(dns.hosts.lock().unwrap().iter().all(|h| h == "validator-3.test"));
    assert!(dns.call_count() >= 3, "each failed dial must look up the static hostname again");
    ds.stop().await;
}

/// KNOWN-ISSUES.md #2: a static DNS peer whose dials keep failing is re-resolved and
/// redialed on every dial-history cycle (~35 s), not throttled out of every other cycle by
/// the resolve delay. The regression: after a successful resolve the resolve delay was
/// reset to Go's 60 s, longer than the 35 s history expiry, so the peer was only dialed
/// every ~70 s.
#[tokio::test(flavor = "multi_thread")]
async fn static_dial_hostname_redials_every_history_cycle() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let ip: std::net::IpAddr = "127.0.0.9".parse().unwrap();
    let dns = Arc::new(ScriptedResolver::new(vec![Some(ip)], Some(ip)));
    let dials = Arc::new(Mutex::new(Vec::new()));
    let ds = Arc::new(DialScheduler::new(
        static_cfg(dns.clone(), dials.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    ds.add_static(hostname_node("down.test")).await;
    assert!(wait_real(|| dials.lock().unwrap().len() >= 2).await, "initial dial and forced re-resolve dial did not happen");
    let before = dials.lock().unwrap().len();
    let calls_before = dns.call_count();
    // One dial-history cycle (35 s) plus 1 s of margin. A static DNS peer must be retried
    // and re-resolved within it.
    for _ in 0..36 {
        if dials.lock().unwrap().len() > before {
            break;
        }
        advance_sim(&clock, 1000).await;
    }
    // The last simulated second of the 36 s window may have fired the history timer just
    // before the loop exited; wait in real time for the scheduler to run it while the
    // simulated clock stays frozen at 36 s (so a slower, real regression still fails here).
    let _ = wait_real(|| dials.lock().unwrap().len() > before).await;
    let after = dials.lock().unwrap().len();
    assert!(after > before, "static DNS peer was not redialed on the next 35 s dial-history cycle (dials {before} -> {after}, dns calls {calls_before} -> {})", dns.call_count());
    assert!(dns.call_count() > calls_before, "the static hostname was not re-resolved on the retry");
    assert!(dials.lock().unwrap().iter().all(|n| n.ip() == Some(ip) && n.host() == "down.test"));
    ds.stop().await;
}

/// Netrestrict must still apply to DNS static peers: an unresolved hostname is allowed into
/// the static pool so it can be resolved, but it is dialed only when the resolved IP is in
/// the whitelist; a resolved address outside it is not dialed.
#[tokio::test(flavor = "multi_thread")]
async fn static_dial_hostname_net_restrict_checks_resolved_ip() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let allowed: std::net::IpAddr = "127.0.2.10".parse().unwrap();
    let blocked: std::net::IpAddr = "127.0.3.10".parse().unwrap();
    let mut nr = Netlist::default();
    nr.add("127.0.2.0/24");

    // Unresolved at add time, then resolves to an allowed address: must be dialed.
    let dns_ok = Arc::new(ScriptedResolver::new(vec![None, Some(allowed)], Some(allowed)));
    let dials_ok = Arc::new(Mutex::new(Vec::new()));
    let ds_ok = Arc::new(DialScheduler::new(
        static_cfg_with_resolver(dns_ok.clone(), Some(nr.clone()), dials_ok.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    ds_ok.add_static(hostname_node("allowed.test")).await;
    for _ in 0..40 {
        if !dials_ok.lock().unwrap().is_empty() {
            break;
        }
        advance_sim(&clock, 1000).await;
    }
    let _ = wait_real(|| !dials_ok.lock().unwrap().is_empty()).await;
    let d = dials_ok.lock().unwrap().clone();
    assert_eq!(d.first().and_then(|n| n.ip()), Some(allowed), "allowed DNS static peer was not dialed after netrestrict deferred check");
    ds_ok.stop().await;

    // Unresolved at add time, then resolves to a blocked address: never dialed.
    let clock2 = Simulated::new();
    advance_sim(&clock2, 1000).await;
    let dns_bad = Arc::new(ScriptedResolver::new(vec![None, Some(blocked)], Some(blocked)));
    let dials_bad = Arc::new(Mutex::new(Vec::new()));
    let ds_bad = Arc::new(DialScheduler::new(
        static_cfg_with_resolver(dns_bad.clone(), Some(nr), dials_bad.clone(), &clock2),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    ds_bad.add_static(hostname_node("blocked.test")).await;
    // Let the first lookup, failure and retry cycle run; no dial may happen at any point.
    advance_sim(&clock2, 1000).await;
    advance_sim(&clock2, 5000).await;
    for _ in 0..4 {
        advance_sim(&clock2, 10_000).await;
    }
    // Wait for the retry cycle's DNS lookup to actually happen (it is followed by the
    // netrestrict check), so a starved scheduler cannot make an illegal dial go unnoticed.
    let retried = wait_real(|| dns_bad.call_count() >= 2).await;
    assert!(dials_bad.lock().unwrap().is_empty(), "DNS static peer resolving to a non-whitelisted IP must not be dialed");
    assert!(retried, "the blocked static peer's retry DNS lookup did not run within the simulated window");
    ds_bad.stop().await;
}

/// Production DNS wiring: a static peer URL parsed with `Node::parse_static` (as the node
/// config does for static-nodes.json) goes through `static_dial_resolver` into the real
/// `ServerResolver` with an injected DNS lookup (no real DNS/sockets), and the dial
/// scheduler re-resolves the hostname to the new IP after the first dial fails. This covers
/// the production path `parse_static -> cfg.static_nodes -> has_static_hostname ->
/// ServerResolver`, not only an injected fake scheduler resolver.
#[tokio::test(flavor = "multi_thread")]
async fn dns_wiring_static_hostname_reresolves_through_server_resolver() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let ip1: std::net::IpAddr = "127.0.4.1".parse().unwrap();
    let ip2: std::net::IpAddr = "127.0.4.2".parse().unwrap();
    let url = format!("enode://{STATIC_PK}@validator-wire.test:30303?discport=0");
    let node = Node::parse_static(&url).expect("static URL with DNS name must parse");
    assert_eq!(node.host(), "validator-wire.test");
    assert_eq!(node.stored_ip(), None, "static parser keeps the hostname instead of resolving it once");

    let lookups = Arc::new(Mutex::new(Vec::<String>::new()));
    let answers = Arc::new(Mutex::new(VecDeque::from(vec![vec![ip1], vec![ip2]])));
    let lookups2 = lookups.clone();
    let lookup: crate::server::DnsLookupFn = Arc::new(move |host: &str| {
        lookups2.lock().unwrap().push(host.to_string());
        let mut a = answers.lock().unwrap();
        Ok(a.pop_front().unwrap_or_else(|| vec![ip2]))
    });
    let resolver = crate::server::static_dial_resolver_with_lookup(&[node.clone()], None, lookup)
        .expect("static DNS hostname must select the production ServerResolver");
    let dials = Arc::new(Mutex::new(Vec::new()));
    let ds = Arc::new(DialScheduler::new(
        static_cfg_with_resolver(resolver.clone(), None, dials.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    ds.add_static(node.clone()).await;
    assert!(wait_real(|| dials.lock().unwrap().len() >= 2).await, "wired ServerResolver did not re-resolve the static hostname after the failed dial");
    let d = dials.lock().unwrap().clone();
    assert_eq!(d[0].ip(), Some(ip1));
    assert_eq!(d[1].ip(), Some(ip2), "production ServerResolver must resolve the hostname to its new IP");
    assert_eq!(d[1].host(), "validator-wire.test");
    assert!(lookups.lock().unwrap().iter().all(|h| h == "validator-wire.test"), "lookups used the parsed hostname: {:?}", lookups.lock().unwrap());
    assert!(lookups.lock().unwrap().len() >= 2, "DNS lookup was not repeated after the failed dial");
    ds.stop().await;
}

/// `ServerResolver` tries the other A records of a multi-address name when the current
/// address is still in the list: a dead first address does not pin the peer forever.
#[tokio::test(flavor = "multi_thread")]
async fn dns_wiring_server_resolver_rotates_multi_a_records() {
    let ip1: std::net::IpAddr = "127.0.5.1".parse().unwrap();
    let ip2: std::net::IpAddr = "127.0.5.2".parse().unwrap();
    let node = Node::parse_static(&format!("enode://{STATIC_PK}@multi.test:30303?discport=0")).unwrap();
    let lookup: crate::server::DnsLookupFn = Arc::new(move |_host: &str| Ok(vec![ip1, ip2]));
    let resolver = crate::server::static_dial_resolver_with_lookup(&[node.clone()], None, lookup).unwrap();
    let r1 = resolver.resolve(&node).await.expect("first resolution");
    assert_eq!(r1.stored_ip(), Some(ip1));
    let r2 = resolver.resolve(&r1).await.expect("second resolution");
    assert_eq!(r2.stored_ip(), Some(ip2), "second resolution should move off the dead first A record");
    let r3 = resolver.resolve(&r2).await.expect("third resolution");
    assert_eq!(r3.stored_ip(), Some(ip1), "resolutions should keep cycling through the A records");
}

/// A static list without hostnames keeps the discovery resolver as-is (no DNS wrapper).
#[tokio::test(flavor = "multi_thread")]
async fn dns_wiring_ip_static_peer_uses_discovery_resolver() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let resolved = n(0x42, "127.0.6.2:30303");
    struct DiscoveryResolver {
        seen: Arc<Mutex<Vec<ID>>>,
        out: Node,
    }
    impl NodeResolver for DiscoveryResolver {
        fn resolve<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Option<Node>> {
            Box::pin(async move {
                self.seen.lock().unwrap().push(n.id());
                Some(self.out.clone())
            })
        }
    }
    let discovery: Arc<dyn NodeResolver> = Arc::new(DiscoveryResolver { seen: seen2, out: resolved.clone() });
    let ip_node = Node::parse_static(&format!("enode://{STATIC_PK}@127.0.6.1:30303?discport=0")).unwrap();
    let resolver = crate::server::static_dial_resolver(&[ip_node.clone()], Some(discovery)).expect("discovery resolver is passed through");
    let got = resolver.resolve(&ip_node).await.expect("discovery answer");
    assert_eq!(got.id(), resolved.id());
    assert_eq!(*seen.lock().unwrap(), vec![ip_node.id()], "an IP static peer must delegate to discovery, not DNS");
}


/// KNOWN-ISSUES.md #2: a static node parsed for the static/trusted peer list keeps its DNS name
/// and does not do a blocking DNS lookup in `Node::ip()`; the dial scheduler resolves it.
#[test]
fn static_node_ip_does_not_resolve_blocking() {
    let n = Node::parse_static(&format!("enode://{STATIC_PK}@localhost:30303?discport=0")).expect("static hostname parses");
    assert_eq!(n.host(), "localhost");
    assert_eq!(n.stored_ip(), None, "the static parser must not resolve the name at parse time");
    assert_eq!(n.ip(), None, "Node::ip() must not perform a blocking DNS lookup for a static hostname");
}

/// KNOWN-ISSUES.md #2: a static DNS peer whose first resolution is rejected by netrestrict must
/// stay in the static pool, be re-resolved, and connect when the name later resolves to an
/// allowed address.
#[tokio::test(flavor = "multi_thread")]
async fn static_dial_hostname_rejected_by_net_restrict_retries_and_connects() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let blocked: std::net::IpAddr = "127.0.3.10".parse().unwrap();
    let allowed: std::net::IpAddr = "127.0.2.10".parse().unwrap();
    let mut nr = Netlist::default();
    nr.add("127.0.2.0/24");
    let dns = Arc::new(ScriptedResolver::new(vec![Some(blocked), Some(allowed)], Some(allowed)));
    let dials = Arc::new(Mutex::new(Vec::new()));
    let ds = Arc::new(DialScheduler::new(
        static_cfg_with_resolver(dns.clone(), Some(nr), dials.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    ds.add_static(hostname_node("moved.test")).await;
    // The first resolution (blocked) must not be dialed; after the dial-history expiry the
    // static peer is retried and re-resolved through DNS to the allowed address.
    for _ in 0..80 {
        if !dials.lock().unwrap().is_empty() {
            break;
        }
        advance_sim(&clock, 1000).await;
    }
    let _ = wait_real(|| !dials.lock().unwrap().is_empty()).await;
    let d = dials.lock().unwrap().clone();
    assert_eq!(d.first().and_then(|n| n.ip()), Some(allowed), "static DNS peer rejected by netrestrict was not re-resolved and connected when its IP became valid: {d:?}");
    assert!(d.iter().all(|n| n.ip() != Some(blocked)), "the non-whitelisted address must never be dialed");
    assert!(dns.call_count() >= 2, "DNS was not looked up again after the rejected address");
    ds.stop().await;
}

/// Production `ServerResolver` must rotate through every A record of a static hostname, not
/// just bounce between two addresses: a name with two blocked addresses followed by an
/// allowed one must reach the allowed address when the earlier ones are rejected by
/// netrestrict.
#[tokio::test(flavor = "multi_thread")]
async fn dns_wiring_multi_a_net_restrict_reaches_allowed_record() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let blocked1: std::net::IpAddr = "127.0.3.1".parse().unwrap();
    let blocked2: std::net::IpAddr = "127.0.3.2".parse().unwrap();
    let allowed: std::net::IpAddr = "127.0.2.10".parse().unwrap();
    let mut nr = Netlist::default();
    nr.add("127.0.2.0/24");
    let node = Node::parse_static(&format!("enode://{STATIC_PK}@multi-blocked.test:30303?discport=0")).unwrap();
    let lookups = Arc::new(Mutex::new(Vec::<String>::new()));
    let lookups2 = lookups.clone();
    let lookup: crate::server::DnsLookupFn = Arc::new(move |host: &str| {
        lookups2.lock().unwrap().push(host.to_string());
        Ok(vec![blocked1, blocked2, allowed])
    });
    let resolver = crate::server::static_dial_resolver_with_lookup(&[node.clone()], None, lookup)
        .expect("static DNS hostname must select the production ServerResolver");
    let dials = Arc::new(Mutex::new(Vec::new()));
    let ds = Arc::new(DialScheduler::new(
        static_cfg_with_resolver(resolver, Some(nr), dials.clone(), &clock),
        Arc::new(EmptyIterator),
        test_setup(),
    ));
    ds.add_static(node).await;
    // Three 35 s dial-history cycles: two rejected addresses, then the allowed one.
    for _ in 0..120 {
        if !dials.lock().unwrap().is_empty() {
            break;
        }
        advance_sim(&clock, 1000).await;
    }
    let _ = wait_real(|| !dials.lock().unwrap().is_empty()).await;
    let d = dials.lock().unwrap().clone();
    assert_eq!(
        d.first().and_then(|n| n.ip()),
        Some(allowed),
        "static DNS peer with two blocked A records before an allowed one never reached the allowed address: {d:?}"
    );
    assert!(d.iter().all(|n| n.ip() != Some(blocked1) && n.ip() != Some(blocked2)), "a non-whitelisted address must never be dialed");
    assert!(lookups.lock().unwrap().len() >= 3, "the DNS name was not re-resolved once per dial-history cycle: {:?}", lookups.lock().unwrap());
    ds.stop().await;
}

/// KNOWN-ISSUES.md #2: a static DNS peer whose dials time out (or whose DNS lookup takes a
/// while) must still be redialed on the very next 35 s dial-history cycle. The regression:
/// the forced re-resolve after a failed dial updated `last_resolved` in the middle of the
/// cycle, and with the resolve delay equal to the history expiration the next cycle was
/// skipped, redialing every ~70 s.
#[tokio::test(flavor = "multi_thread")]
async fn static_dial_hostname_slow_dial_redials_each_history_cycle() {
    let clock = Simulated::new();
    advance_sim(&clock, 1000).await;
    let ip: std::net::IpAddr = "127.0.0.9".parse().unwrap();
    let dns = Arc::new(ScriptedResolver::new(vec![Some(ip)], Some(ip)));
    let dials = Arc::new(Mutex::new(Vec::new()));
    let cfg = DialConfig {
        self_id: ID::default(),
        max_dial_peers: 1,
        max_active_dials: 1,
        net_restrict: None,
        resolver: Some(dns.clone()),
        dialer: Arc::new(SlowDialer { clock: clock.clone(), delay: Duration(15_000_000_000), dials: dials.clone() }),
        clock: Some(Arc::new(clock.clone())),
        rand: Some(GoRand::new(0x1111)),
        history_expiration: None,
        history_jitter: None,
    };
    let ds = Arc::new(DialScheduler::new(cfg, Arc::new(EmptyIterator), test_setup()));
    ds.add_static(hostname_node("slow.test")).await;
    // The initial dial times out after 15 s and the forced re-resolve dial after another
    // 15 s, so the dial task occupies the first 30 s of the 35 s history cycle.
    assert!(wait_real(|| dials.lock().unwrap().len() >= 2).await, "initial dial and forced re-resolve dial did not happen");
    let first_start = dials.lock().unwrap()[0].0;
    assert!(wait_real(|| clock.now().0 >= first_start + 30_000_000_000).await, "the two 15 s dials did not finish");
    // Advancing at most 20 more simulated seconds (to 50 s after the first dial) covers the
    // next 35 s history cycle but not the one after it (70 s).
    for _ in 0..20 {
        if dials.lock().unwrap().len() > 2 {
            break;
        }
        advance_sim(&clock, 1000).await;
    }
    let _ = wait_real(|| dials.lock().unwrap().len() > 2).await;
    let recs = dials.lock().unwrap().clone();
    assert!(recs.len() >= 3, "static DNS peer was not redialed on the next 35 s dial-history cycle after slow dials (dials: {})", recs.len());
    let cycle_ms = (recs[2].0 - first_start) / 1_000_000;
    assert!(cycle_ms <= 36_000, "next dial started after {cycle_ms} ms; expected within one 35 s history cycle");
    assert!(recs.iter().all(|(_, n)| n.ip() == Some(ip) && n.host() == "slow.test"), "every dial must target the resolved static peer");
    ds.stop().await;
}
