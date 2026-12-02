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
use quorum_common::mclock::Simulated;
use std::collections::HashMap;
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
