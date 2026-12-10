//! Port of `p2p/discover/v5_udp.go`: the Node Discovery Protocol v5 over UDP.

use super::lookup::{Lookup, LookupFunc, LookupIterator, QueryFunc};
use super::node::DNode;
use super::table::{NodesByDistance, Table, TableTransport};
use super::v4_udp::MAX_PACKET_SIZE;
use super::v5wire::{self, Codec, CodecV5, Nonce, Packet, Whoareyou};
use super::{canon_ip, Config, DiscError, ReadPacket, UdpConn};
use crate::enode::{self, log_dist, LocalNode, Node, NodeIterator, DB, ID};
use crate::enr::{IdentityScheme, Record};
use crate::netutil::{self, Netlist};
use crate::util::{BoxFuture, Signal};
use quorum_crypto::PrivateKey;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio::task::{AbortHandle, JoinHandle};

/// max requests against a single node during lookup
const LOOKUP_REQUEST_LIMIT: usize = 3;
/// applies in FINDNODE handler
const FINDNODE_RESULT_LIMIT: usize = 16;
/// applies in waitForNodes
const TOTAL_NODES_RESPONSE_LIMIT: usize = 5;
/// applies in sendNodes
const NODES_RESPONSE_ITEM_LIMIT: usize = 3;

pub(crate) const RESP_TIMEOUT_V5: Duration = Duration::from_millis(700);

/// Go `TalkRequestHandler`: processes a talk request and optionally returns a reply.
pub type TalkRequestHandler = Arc<dyn Fn(ID, SocketAddr, &[u8]) -> Option<Vec<u8>> + Send + Sync>;

/// Go `callV5` (the dispatch side): represents a remote procedure call against another node.
struct CallV5 {
    id: u64,
    node: Node,
    packet: Packet,
    /// expected packet type of response
    response_type: u8,
    reqid: Vec<u8>,
    /// responses sent here
    ch: mpsc::UnboundedSender<Packet>,
    /// errors sent here
    err: mpsc::UnboundedSender<DiscError>,

    // Valid for active calls only:
    /// nonce of request packet
    nonce: Nonce,
    /// # times we attempted handshake for this call
    handshake_count: u32,
    /// last sent handshake challenge
    challenge: Option<Whoareyou>,
    timeout: Option<AbortHandle>,
    timeout_gen: u64,
}

/// The caller's side of a call.
pub(crate) struct CallHandle {
    id: u64,
    node_id: ID,
    ch: mpsc::UnboundedReceiver<Packet>,
    err: mpsc::UnboundedReceiver<DiscError>,
}

enum Cmd {
    Call(Box<CallV5>),
    CallDone(ID, u64),
    RespTimeout { node: ID, call: u64, gen: u64 },
    /// Not in Go: asks the dispatch loop for a description of its state (see `debug_dump`).
    Dump(tokio::sync::oneshot::Sender<String>),
}

/// Not in Go: progress counters of the packet pipeline, always on (relaxed atomics). They make a
/// stuck transport diagnosable after the fact: which stage stopped counting?
#[derive(Default)]
struct Diag {
    /// read_loop received the token that arms a read
    tokens_taken: AtomicU64,
    /// datagrams read from the socket
    reads: AtomicU64,
    /// datagrams accepted by the dispatch channel
    forwarded: AtomicU64,
    /// packets processed by dispatch
    handled: AtomicU64,
    /// read tokens sent by dispatch
    armed: AtomicU64,
    /// commands processed by dispatch
    cmds: AtomicU64,
    /// calls put on the wire
    calls_sent: AtomicU64,
    lookups_started: AtomicU64,
    lookups_finished: AtomicU64,
    read_loop_exited: AtomicBool,
    dispatch_exited: AtomicBool,
}

/// Sets a flag when dropped, whichever way the task ends.
struct ExitFlag<'a>(&'a AtomicBool);

impl Drop for ExitFlag<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Fires a signal when dropped.
struct FireOnDrop(Signal);

impl Drop for FireOnDrop {
    fn drop(&mut self) {
        self.0.fire();
    }
}

#[derive(Default)]
struct DispatchState {
    active_call_by_node: HashMap<ID, CallV5>,
    active_call_by_auth: HashMap<Nonce, ID>,
    call_queue: HashMap<ID, VecDeque<CallV5>>,
}

pub(crate) struct V5Inner {
    // static fields
    conn: Arc<dyn UdpConn>,
    tab: OnceLock<Table>,
    #[allow(dead_code)]
    netrestrict: Option<Netlist>,
    #[allow(dead_code)]
    priv_: PrivateKey,
    local_node: Arc<LocalNode>,
    db: Arc<DB>,
    valid_schemes: Arc<dyn IdentityScheme + Send + Sync>,

    // talkreq handler registry
    trhandlers: Mutex<HashMap<String, TalkRequestHandler>>,

    // channels into dispatch
    packet_in_tx: mpsc::Sender<ReadPacket>,
    read_next_tx: mpsc::Sender<()>,
    read_next_rx: AsyncMutex<mpsc::Receiver<()>>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    next_call_id: AtomicU64,
    diag: Diag,

    codec: Mutex<Box<dyn CodecV5>>,

    // shutdown stuff
    close_once: AtomicBool,
    pub(crate) close_ctx: Signal,
    /// Not in Go: fired when `dispatch` has returned. Go closes `readNextCh` there, which releases
    /// whoever waits for the next read token (the tests' `<-test.udp.readNextCh`).
    dispatch_done: Signal,
    /// Not in Go (tests): microseconds `dispatch` waits after handling a packet, before it arms the
    /// next read, to make the close race of the tests reproducible.
    #[cfg(test)]
    pub(crate) after_handle_delay_us: AtomicU64,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

/// Describes the dispatch state for `UdpV5::debug_dump`.
fn dump_state(st: &DispatchState) -> String {
    let mut out = format!("  dispatch: {} active calls, {} by auth, {} queues\n", st.active_call_by_node.len(), st.active_call_by_auth.len(), st.call_queue.len());
    for (id, c) in &st.active_call_by_node {
        out.push_str(&format!(
            "    active call {} to {} packet={} reqid={} nonce={} handshakes={} timeout_gen={} timer_armed={} timer_finished={}\n",
            c.id,
            id,
            c.packet.name(),
            hex::encode(&c.reqid),
            hex::encode(c.nonce),
            c.handshake_count,
            c.timeout_gen,
            c.timeout.is_some(),
            c.timeout.as_ref().map(|t| t.is_finished()).unwrap_or(false),
        ));
    }
    for (id, q) in &st.call_queue {
        out.push_str(&format!("    queue for {}: {} calls\n", id, q.len()));
    }
    out
}

/// Go `UDPv5`: the implementation of protocol version 5.
#[derive(Clone)]
pub struct UdpV5 {
    pub(crate) inner: Arc<V5Inner>,
}

/// The table's view of the transport; it does not keep the socket alive.
struct V5Transport(Weak<V5Inner>);

impl TableTransport for V5Transport {
    fn self_node(&self) -> Node {
        self.0.upgrade().map(|t| t.local_node.node()).expect("transport dropped")
    }

    fn request_enr<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<Node, DiscError>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV5 { inner: t }.request_enr(n).await,
                None => Err(DiscError::Closed),
            }
        })
    }

    fn lookup_random(&self) -> BoxFuture<'_, Vec<Node>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV5 { inner: t }.lookup_random().await,
                None => vec![],
            }
        })
    }

    fn lookup_self(&self) -> BoxFuture<'_, Vec<Node>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV5 { inner: t }.lookup_self().await,
                None => vec![],
            }
        })
    }

    fn ping<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<u64, DiscError>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV5 { inner: t }.ping(n).await,
                None => Err(DiscError::Closed),
            }
        })
    }
}

/// Go `ListenV5`: listens on the given connection. Must be called from within a tokio runtime.
pub fn listen_v5(conn: Arc<dyn UdpConn>, ln: Arc<LocalNode>, cfg: Config) -> Result<UdpV5, String> {
    let key = cfg.private_key.clone().ok_or_else(|| "discover: Config.PrivateKey must be set".to_string())?;
    let clock = cfg.clock.clone().unwrap_or_else(|| Arc::new(quorum_common::mclock::System));
    let codec: Box<dyn CodecV5> = Box::new(Codec::new(ln.clone(), key, clock));
    listen_v5_with_codec(conn, ln, cfg, codec)
}

/// `ListenV5` with a custom packet codec (used by the protocol tests, which replace the codec
/// right after construction).
pub(crate) fn listen_v5_with_codec(conn: Arc<dyn UdpConn>, ln: Arc<LocalNode>, cfg: Config, codec: Box<dyn CodecV5>) -> Result<UdpV5, String> {
    let (t, cmd_rx, packet_in_rx) = new_udpv5(conn, ln, cfg, codec)?;
    t.tab().start();
    let h1 = tokio::spawn(t.clone().read_loop());
    let h2 = tokio::spawn(t.clone().dispatch(cmd_rx, packet_in_rx));
    t.inner.tasks.lock().unwrap().extend([h1, h2]);
    Ok(t)
}

/// Go `newUDPv5`: creates a UDPv5 transport, but doesn't start any tasks.
#[allow(clippy::type_complexity)]
fn new_udpv5(conn: Arc<dyn UdpConn>, ln: Arc<LocalNode>, cfg: Config, codec: Box<dyn CodecV5>) -> Result<(UdpV5, mpsc::UnboundedReceiver<Cmd>, mpsc::Receiver<ReadPacket>), String> {
    let priv_ = cfg.private_key.ok_or_else(|| "discover: Config.PrivateKey must be set".to_string())?;
    let valid_schemes: Arc<dyn IdentityScheme + Send + Sync> = match cfg.valid_schemes {
        Some(s) => s,
        None => Arc::new(super::ValidSchemes),
    };
    let (packet_in_tx, packet_in_rx) = mpsc::channel(1);
    let (read_next_tx, read_next_rx) = mpsc::channel(1);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let inner = Arc::new(V5Inner {
        conn,
        tab: OnceLock::new(),
        netrestrict: cfg.net_restrict,
        priv_,
        db: ln.database().clone(),
        local_node: ln,
        valid_schemes,
        trhandlers: Mutex::new(HashMap::new()),
        packet_in_tx,
        read_next_tx,
        read_next_rx: AsyncMutex::new(read_next_rx),
        cmd_tx,
        next_call_id: AtomicU64::new(1),
        diag: Diag::default(),
        codec: Mutex::new(codec),
        close_once: AtomicBool::new(false),
        close_ctx: Signal::new(),
        dispatch_done: Signal::new(),
        #[cfg(test)]
        after_handle_delay_us: AtomicU64::new(0),
        tasks: Mutex::new(vec![]),
    });
    let tab = Table::new(Arc::new(V5Transport(Arc::downgrade(&inner))), inner.db.clone(), &cfg.bootnodes)?;
    let _ = inner.tab.set(tab);
    Ok((UdpV5 { inner }, cmd_rx, packet_in_rx))
}

/// Go `lookupDistances`: computes the distance parameter for FINDNODE calls to dest. It chooses
/// distances adjacent to logdist(target, dest), e.g. for a target with logdist(target, dest) =
/// 255 the result is [255, 256, 254].
pub(crate) fn lookup_distances(target: &ID, dest: &ID) -> Vec<usize> {
    let td = log_dist(target, dest) as i64;
    let mut dists = vec![td as usize];
    let mut i = 1;
    while dists.len() < LOOKUP_REQUEST_LIMIT {
        if td + i < 256 {
            dists.push((td + i) as usize);
        }
        if td - i > 0 {
            dists.push((td - i) as usize);
        }
        i += 1;
    }
    dists
}

fn contains_uint(x: usize, xs: &[usize]) -> bool {
    xs.contains(&x)
}

/// Go `packNodes`: creates NODES response packets for the given node list.
pub(crate) fn pack_nodes(reqid: &[u8], nodes: &[Node]) -> Vec<v5wire::Nodes> {
    if nodes.is_empty() {
        return vec![v5wire::Nodes { req_id: reqid.to_vec(), total: 1, nodes: vec![] }];
    }
    let total = (nodes.len() as f64 / 3.0).ceil() as u8;
    let mut resp = vec![];
    let mut nodes = nodes;
    while !nodes.is_empty() {
        let items = NODES_RESPONSE_ITEM_LIMIT.min(nodes.len());
        let p = v5wire::Nodes { req_id: reqid.to_vec(), total, nodes: nodes[..items].iter().map(|n| n.record()).collect() };
        nodes = &nodes[items..];
        resp.push(p);
    }
    resp
}

/// `CheckRelayIP` for optional addresses: a missing address is invalid; a missing sender behaves
/// like a plain WAN host.
fn check_relay(sender: Option<IpAddr>, addr: Option<IpAddr>) -> Result<(), String> {
    let Some(addr) = addr else { return Err(netutil::RelayError::Invalid.to_string()) };
    let sender = sender.unwrap_or(IpAddr::from([8, 8, 8, 8]));
    netutil::check_relay_ip(&sender, &addr).map_err(|e| e.to_string())
}

fn ip_equal(a: Option<IpAddr>, b: Option<IpAddr>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => canon_ip(a) == canon_ip(b),
        (None, None) => true,
        _ => false,
    }
}

impl UdpV5 {
    pub(crate) fn tab(&self) -> &Table {
        self.inner.tab.get().expect("table not set")
    }

    /// The routing table (for tests and diagnostics).
    pub fn table(&self) -> &Table {
        self.tab()
    }

    /// Go `Self`: returns the local node record.
    pub fn self_node(&self) -> Node {
        self.inner.local_node.node()
    }

    /// Go `LocalNode`: returns the current local node running the protocol.
    pub fn local_node(&self) -> &Arc<LocalNode> {
        &self.inner.local_node
    }

    /// Go `Close`: shuts down packet processing.
    pub async fn close(&self) {
        if self.inner.close_once.swap(true, Ordering::SeqCst) {
            return;
        }
        self.inner.close_ctx.fire();
        let _ = self.inner.conn.close();
        let tasks: Vec<_> = std::mem::take(&mut *self.inner.tasks.lock().unwrap());
        for t in tasks {
            let _ = t.await;
        }
        self.tab().close().await;
    }

    /// Go `Ping`: sends a ping message to the given node.
    pub async fn ping_node(&self, n: &Node) -> Result<(), DiscError> {
        self.ping(n).await.map(|_| ())
    }

    /// Go `Resolve`: searches for a specific node with the given ID and tries to get the most
    /// recent version of the node record for it. It returns n if the node could not be resolved.
    pub async fn resolve(&self, n: &Node) -> Node {
        let mut n = n.clone();
        if let Some(intable) = self.tab().get_node(&n.id()) {
            if intable.seq() > n.seq() {
                n = intable;
            }
        }
        // Try asking directly. This works if the node is still responding on the endpoint we
        // have.
        if let Ok(resp) = self.request_enr(&n).await {
            return resp;
        }
        // Otherwise do a network lookup.
        let result = self.lookup(n.id()).await;
        for rn in result {
            if rn.id() == n.id() && rn.seq() > n.seq() {
                return rn;
            }
        }
        n
    }

    /// Go `AllNodes`: returns all the nodes stored in the local table.
    pub fn all_nodes(&self) -> Vec<Node> {
        let st = self.tab().state();
        let mut nodes = vec![];
        for b in &st.buckets {
            for n in &b.entries {
                nodes.push(n.node.clone());
            }
        }
        nodes
    }

    /// Go `RegisterTalkHandler`: adds a handler for 'talk requests'. The handler function is
    /// called whenever a request for the given protocol is received and should return the
    /// response data or None.
    pub fn register_talk_handler(&self, protocol: &str, handler: TalkRequestHandler) {
        self.inner.trhandlers.lock().unwrap().insert(protocol.to_string(), handler);
    }

    /// Go `TalkRequest`: sends a talk request to n and waits for a response.
    pub async fn talk_request(&self, n: &Node, protocol: &str, request: &[u8]) -> Result<Vec<u8>, DiscError> {
        let req = Packet::TalkRequest(v5wire::TalkRequest { req_id: vec![], protocol: protocol.to_string(), message: request.to_vec() });
        let mut resp = self.call(n, v5wire::TALK_RESPONSE_MSG, req);
        let r = self.wait_one(&mut resp).await;
        self.call_done(&resp);
        match r? {
            Packet::TalkResponse(m) => Ok(m.message),
            _ => unreachable!("response type checked by dispatch"),
        }
    }

    async fn wait_one(&self, c: &mut CallHandle) -> Result<Packet, DiscError> {
        tokio::select! {
            Some(p) = c.ch.recv() => Ok(p),
            Some(e) = c.err.recv() => Err(e),
            _ = self.inner.close_ctx.wait() => Err(DiscError::Closed),
        }
    }

    /// Go `RandomNodes`: returns an iterator that finds random nodes in the DHT.
    pub async fn random_nodes(&self) -> Arc<dyn NodeIterator> {
        if self.tab().len() == 0 {
            // All nodes were dropped, refresh. The very first query will hit this case and run
            // the bootstrapping logic.
            self.tab().refresh().await;
        }
        let t = self.clone();
        let next: LookupFunc = Arc::new(move |ctx| t.new_random_lookup(ctx));
        Arc::new(LookupIterator::new(tokio::runtime::Handle::current(), self.inner.close_ctx.clone(), next))
    }

    /// Go `Lookup`: performs a recursive lookup for the given target. It returns the closest
    /// nodes to target.
    pub async fn lookup(&self, target: ID) -> Vec<Node> {
        self.inner.diag.lookups_started.fetch_add(1, Ordering::Relaxed);
        let r = self.new_lookup(self.inner.close_ctx.clone(), target).run().await;
        self.inner.diag.lookups_finished.fetch_add(1, Ordering::Relaxed);
        r
    }

    /// Go `lookupRandom`: looks up a random target. This is needed to satisfy the transport
    /// interface.
    pub(crate) async fn lookup_random(&self) -> Vec<Node> {
        self.new_random_lookup(self.inner.close_ctx.clone()).run().await
    }

    /// Go `lookupSelf`: looks up our own node ID.
    pub(crate) async fn lookup_self(&self) -> Vec<Node> {
        self.new_lookup(self.inner.close_ctx.clone(), self.self_node().id()).run().await
    }

    pub(crate) fn new_random_lookup(&self, ctx: Signal) -> Lookup {
        let mut target = ID::default();
        getrandom::fill(&mut target.0).expect("system randomness unavailable");
        self.new_lookup(ctx, target)
    }

    pub(crate) fn new_lookup(&self, ctx: Signal, target: ID) -> Lookup {
        let t = self.clone();
        let q: QueryFunc = Arc::new(move |n: DNode| {
            let t = t.clone();
            Box::pin(async move { t.lookup_worker(n, target).await })
        });
        Lookup::new(ctx, self.tab().clone(), target, q)
    }

    /// Go `lookupWorker`: performs FINDNODE calls against a single node during lookup.
    async fn lookup_worker(&self, dest_node: DNode, target: ID) -> (Vec<DNode>, Option<DiscError>) {
        let dists = lookup_distances(&target, &dest_node.id());
        let mut nodes = NodesByDistance::new(target);
        let (r, err) = self.findnode(&dest_node.node, &dists).await;
        if err == Some(DiscError::Closed) {
            return (vec![], err);
        }
        let self_id = self.self_node().id();
        for n in r {
            if n.id() != self_id {
                nodes.push(DNode::wrap(&n), FINDNODE_RESULT_LIMIT);
            }
        }
        (nodes.entries, err)
    }

    /// Go `ping`: calls PING on a node and waits for a PONG response.
    pub(crate) async fn ping(&self, n: &Node) -> Result<u64, DiscError> {
        let req = Packet::Ping(v5wire::Ping { req_id: vec![], enr_seq: self.inner.local_node.node().seq() });
        let mut resp = self.call(n, v5wire::PONG_MSG, req);
        let r = self.wait_one(&mut resp).await;
        self.call_done(&resp);
        match r? {
            Packet::Pong(p) => Ok(p.enr_seq),
            _ => unreachable!("response type checked by dispatch"),
        }
    }

    /// Go `RequestENR`: requests n's record.
    pub async fn request_enr(&self, n: &Node) -> Result<Node, DiscError> {
        let (nodes, err) = self.findnode(n, &[0]).await;
        if let Some(e) = err {
            return Err(e);
        }
        if nodes.len() != 1 {
            return Err(DiscError::Other(format!("{} nodes in response for distance zero", nodes.len())));
        }
        Ok(nodes.into_iter().next().unwrap())
    }

    /// Go `findnode`: calls FINDNODE on a node and waits for responses. Like Go, a partial
    /// result may accompany an error.
    pub(crate) async fn findnode(&self, n: &Node, distances: &[usize]) -> (Vec<Node>, Option<DiscError>) {
        let resp = self.call(n, v5wire::NODES_MSG, Packet::Findnode(v5wire::Findnode { req_id: vec![], distances: distances.to_vec() }));
        self.wait_for_nodes(resp, n, distances).await
    }

    /// Go `waitForNodes`: waits for NODES responses to the given call.
    async fn wait_for_nodes(&self, mut c: CallHandle, dest: &Node, distances: &[usize]) -> (Vec<Node>, Option<DiscError>) {
        let mut nodes: Vec<Node> = vec![];
        let mut seen: HashSet<ID> = HashSet::new();
        let (mut received, mut total): (usize, i64) = (0, -1);
        let result = loop {
            let r = self.wait_one(&mut c).await;
            match r {
                Ok(Packet::Nodes(response)) => {
                    for record in &response.nodes {
                        match self.verify_response_node(dest, record, Some(distances), &mut seen) {
                            Ok(n) => nodes.push(n),
                            Err(e) => {
                                crate::log::debug_v(&format!("Invalid record in {}", "NODES/v5"), &[("id", crate::log::LogVal::id(&dest.id())), ("err", e.into())]);
                            }
                        }
                    }
                    if total == -1 {
                        total = (response.total as usize).min(TOTAL_NODES_RESPONSE_LIMIT) as i64;
                    }
                    received += 1;
                    if received as i64 == total {
                        break None;
                    }
                }
                Ok(_) => unreachable!("response type checked by dispatch"),
                Err(e) => break Some(e),
            }
        };
        self.call_done(&c);
        (nodes, result)
    }

    /// Go `verifyResponseNode`: checks validity of a record in a NODES response.
    fn verify_response_node(&self, dest: &Node, r: &Record, distances: Option<&[usize]>, seen: &mut HashSet<ID>) -> Result<Node, String> {
        let node = Node::new(&*self.inner.valid_schemes, r).map_err(|e| e.to_string())?;
        check_relay(dest.ip(), node.ip())?;
        if dest.udp() <= 1024 {
            return Err(DiscError::LowPort.to_string());
        }
        if let Some(distances) = distances {
            let nd = log_dist(&dest.id(), &node.id());
            if !contains_uint(nd as usize, distances) {
                return Err("does not match any requested distance".into());
            }
        }
        if !seen.insert(node.id()) {
            return Err("duplicate record".into());
        }
        Ok(node)
    }

    /// Go `call`: sends the given call and sets up a handler for response packets (of message
    /// type response_type). Responses are dispatched to the call's response channel.
    pub(crate) fn call(&self, node: &Node, response_type: u8, mut packet: Packet) -> CallHandle {
        let (ch_tx, ch_rx) = mpsc::unbounded_channel();
        let (err_tx, err_rx) = mpsc::unbounded_channel();
        // Assign request ID.
        let mut reqid = vec![0u8; 8];
        getrandom::fill(&mut reqid).expect("system randomness unavailable");
        packet.set_request_id(reqid.clone());
        let id = self.inner.next_call_id.fetch_add(1, Ordering::Relaxed);
        let handle = CallHandle { id, node_id: node.id(), ch: ch_rx, err: err_rx };
        let c = CallV5 {
            id,
            node: node.clone(),
            packet,
            response_type,
            reqid,
            ch: ch_tx,
            err: err_tx.clone(),
            nonce: [0; 12],
            handshake_count: 0,
            challenge: None,
            timeout: None,
            timeout_gen: 0,
        };
        // Send call to dispatch.
        if self.inner.close_ctx.is_fired() || self.inner.cmd_tx.send(Cmd::Call(Box::new(c))).is_err() {
            let _ = err_tx.send(DiscError::Closed);
        }
        handle
    }

    /// Go `callDone`: tells dispatch that the active call is done.
    pub(crate) fn call_done(&self, c: &CallHandle) {
        let _ = self.inner.cmd_tx.send(Cmd::CallDone(c.node_id, c.id));
    }

    /// Go `dispatch`: runs in its own task, handles incoming packets and deals with calls.
    ///
    /// For any destination node there is at most one 'active call', stored in the active_call_*
    /// maps. A call is made active when it is sent. The active call can be answered by a
    /// matching response, in which case c.ch receives the response; or by timing out, in which
    /// case c.err receives the error. When the function that created the call signals the
    /// active call is done through call_done, the next call from the call queue is started.
    ///
    /// Calls may also be answered by a WHOAREYOU packet referencing the call packet's authTag.
    /// When that happens the call is simply re-sent to complete the handshake. We allow one
    /// handshake attempt per call.
    async fn dispatch(self, mut cmd_rx: mpsc::UnboundedReceiver<Cmd>, mut packet_in_rx: mpsc::Receiver<ReadPacket>) {
        let mut st = DispatchState::default();
        let _exit = ExitFlag(&self.inner.diag.dispatch_exited);
        let _done = FireOnDrop(self.inner.dispatch_done.clone());

        // Arm first read.
        let _ = self.inner.read_next_tx.send(()).await;
        self.inner.diag.armed.fetch_add(1, Ordering::Relaxed);

        loop {
            tokio::select! {
                Some(cmd) = cmd_rx.recv() => {
                    self.inner.diag.cmds.fetch_add(1, Ordering::Relaxed);
                    match cmd {
                    Cmd::Dump(reply) => {
                        let _ = reply.send(dump_state(&st));
                    }
                    Cmd::Call(c) => {
                        let id = c.node.id();
                        st.call_queue.entry(id).or_default().push_back(*c);
                        self.send_next_call(&mut st, id).await;
                    }
                    Cmd::RespTimeout { node, call, gen } => {
                        if let Some(active) = st.active_call_by_node.get(&node) {
                            if active.id == call && active.timeout_gen == gen {
                                let _ = active.err.send(DiscError::Timeout);
                            }
                        }
                    }
                    Cmd::CallDone(node, call) => {
                        match st.active_call_by_node.get(&node) {
                            Some(active) if active.id == call => {}
                            _ => {
                                if self.inner.close_ctx.is_fired() {
                                    continue;
                                }
                                panic!("BUG: callDone for inactive call");
                            }
                        }
                        let c = st.active_call_by_node.remove(&node).unwrap();
                        if let Some(t) = &c.timeout {
                            t.abort();
                        }
                        st.active_call_by_auth.remove(&c.nonce);
                        self.send_next_call(&mut st, node).await;
                    }
                    }
                },
                Some(p) = packet_in_rx.recv() => {
                    let _ = self.handle_packet(&mut st, p.data, p.addr).await;
                    self.inner.diag.handled.fetch_add(1, Ordering::Relaxed);
                    #[cfg(test)]
                    {
                        let d = self.inner.after_handle_delay_us.load(Ordering::Relaxed);
                        if d > 0 {
                            tokio::time::sleep(Duration::from_micros(d)).await;
                        }
                    }
                    // Arm next read. Go sends unconditionally (the channel holds one token); the
                    // token is put in the free slot even when the transport is being closed
                    // (a select with the close signal would drop it half of the time and leave a
                    // waiter of the token, the tests' `inner_read_next`, without it).
                    match self.inner.read_next_tx.try_send(()) {
                        Ok(()) => {
                            self.inner.diag.armed.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {
                            tokio::select! {
                                _ = self.inner.read_next_tx.send(()) => {
                                    self.inner.diag.armed.fetch_add(1, Ordering::Relaxed);
                                }
                                _ = self.inner.close_ctx.wait() => {}
                            }
                        }
                    }
                },
                _ = self.inner.close_ctx.wait() => {
                    for (_, queue) in st.call_queue.drain() {
                        for c in queue {
                            let _ = c.err.send(DiscError::Closed);
                        }
                    }
                    for (_, c) in st.active_call_by_node.drain() {
                        let _ = c.err.send(DiscError::Closed);
                        if let Some(t) = &c.timeout {
                            t.abort();
                        }
                    }
                    st.active_call_by_auth.clear();
                    return;
                }
            }
        }
    }

    /// Go `startResponseTimeout`: sets the response timer for a call.
    fn start_response_timeout(&self, c: &mut CallV5) {
        if let Some(t) = c.timeout.take() {
            t.abort();
        }
        c.timeout_gen += 1;
        let (node, call, gen) = (c.node.id(), c.id, c.timeout_gen);
        let tx = self.inner.cmd_tx.clone();
        let h = tokio::spawn(async move {
            tokio::time::sleep(RESP_TIMEOUT_V5).await;
            let _ = tx.send(Cmd::RespTimeout { node, call, gen });
        });
        c.timeout = Some(h.abort_handle());
    }

    /// Go `sendNextCall`: sends the next call in the call queue if there is no active call.
    async fn send_next_call(&self, st: &mut DispatchState, id: ID) {
        if st.active_call_by_node.contains_key(&id) {
            return;
        }
        let Some(queue) = st.call_queue.get_mut(&id) else { return };
        let Some(c) = queue.pop_front() else { return };
        if queue.is_empty() {
            st.call_queue.remove(&id);
        }
        self.send_call(st, c).await;
    }

    /// Go `sendCall`: encodes and sends a request packet to the call's recipient node. This
    /// performs a handshake if needed. The call becomes (or stays) the active call of its node.
    async fn send_call(&self, st: &mut DispatchState, mut c: CallV5) {
        // The call might have a nonce from a previous handshake attempt. Remove the entry for
        // the old nonce because we're about to generate a new nonce for this call.
        if c.nonce != [0; 12] {
            st.active_call_by_auth.remove(&c.nonce);
        }

        let addr = udp_addr(&c.node);
        let mut packet = c.packet.clone();
        let (new_nonce, _) = self.send(&c.node.id(), &addr, &mut packet, c.challenge.as_ref()).await;
        c.nonce = new_nonce;
        st.active_call_by_auth.insert(new_nonce, c.node.id());
        self.start_response_timeout(&mut c);
        self.inner.diag.calls_sent.fetch_add(1, Ordering::Relaxed);
        st.active_call_by_node.insert(c.node.id(), c);
    }

    /// Go `sendResponse`: sends a response packet to the given node. This doesn't trigger a
    /// handshake even if no keys are available.
    pub(crate) async fn send_response(&self, to_id: &ID, to_addr: SocketAddr, packet: &mut Packet) -> Result<(), String> {
        self.send(to_id, &UdpTarget { ip: Some(to_addr.ip()), port: to_addr.port() }, packet, None).await.1
    }

    /// Go `send`: sends a packet to the given node.
    async fn send(&self, to_id: &ID, to: &UdpTarget, packet: &mut Packet, c: Option<&Whoareyou>) -> (Nonce, Result<(), String>) {
        let addr = to.to_string();
        let enc = {
            let mut codec = self.inner.codec.lock().unwrap();
            codec.encode(to_id, &addr, packet, c)
        };
        let (enc, nonce) = match enc {
            Ok(r) => r,
            Err(e) => {
                crate::log::warn_v(&format!(">> {}", packet.name()), &[("id", crate::log::LogVal::id(&to_id)), ("addr", addr.into()), ("err", e.to_string().into())]);
                return ([0; 12], Err(e.to_string()));
            }
        };
        let res = match to.ip {
            Some(ip) => self.inner.conn.write_to_udp(&enc, SocketAddr::new(ip, to.port)).await.map(|_| ()).map_err(|e| e.to_string()),
            None => Err("no IP address".to_string()),
        };
        crate::log::trace_v(&format!(">> {}", packet.name()), &[("id", crate::log::LogVal::id(&to_id)), ("addr", addr.into())]);
        (nonce, res)
    }

    /// Go `readLoop`: runs in its own task and reads packets from the network.
    async fn read_loop(self) {
        let mut buf = vec![0u8; MAX_PACKET_SIZE];
        let _exit = ExitFlag(&self.inner.diag.read_loop_exited);
        loop {
            // Wait until dispatch armed the next read.
            let token = tokio::select! {
                mut rx = self.inner.read_next_rx.lock() => {
                    tokio::select! {
                        t = rx.recv() => t,
                        _ = self.inner.close_ctx.wait() => None,
                    }
                }
                _ = self.inner.close_ctx.wait() => None,
            };
            if token.is_none() {
                return;
            }
            self.inner.diag.tokens_taken.fetch_add(1, Ordering::Relaxed);
            loop {
                match self.inner.conn.read_from_udp(&mut buf).await {
                    Ok((n, from)) => {
                        self.inner.diag.reads.fetch_add(1, Ordering::Relaxed);
                        self.dispatch_read_packet(from, buf[..n].to_vec()).await;
                        break;
                    }
                    Err(e) if netutil::is_temporary_error(&e) => {
                        // Ignore temporary read errors.
                        crate::log::debug_v("Temporary UDP read error", &[("err", e.to_string().into())]);
                        continue;
                    }
                    Err(e) => {
                        // Shut down the loop for permament errors.
                        if e.kind() != std::io::ErrorKind::UnexpectedEof {
                            crate::log::debug_v("UDP read error", &[("err", e.to_string().into())]);
                        }
                        return;
                    }
                }
            }
        }
    }

    /// Go `dispatchReadPacket`: sends a packet into the dispatch loop.
    pub(crate) async fn dispatch_read_packet(&self, from: SocketAddr, content: Vec<u8>) -> bool {
        tokio::select! {
            r = self.inner.packet_in_tx.send(ReadPacket { data: content, addr: from }) => {
                self.inner.diag.forwarded.fetch_add(1, Ordering::Relaxed);
                r.is_ok()
            }
            _ = self.inner.close_ctx.wait() => false,
        }
    }

    /// Not in Go: a description of the transport for diagnosing a hang (tests): the packet
    /// pipeline counters, the routing table and, from the dispatch loop itself (with a 2 s
    /// timeout, which is itself a finding), the active calls with their timers and the call
    /// queues.
    pub async fn debug_dump(&self) -> String {
        let d = &self.inner.diag;
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let mut out = format!(
            "node {} closed={} read_loop_exited={} dispatch_exited={}\n  counters: tokens_taken={} reads={} forwarded={} handled={} armed={} cmds={} calls_sent={} lookups_started={} lookups_finished={}\n",
            self.self_node().id(),
            self.inner.close_ctx.is_fired(),
            d.read_loop_exited.load(Ordering::SeqCst),
            d.dispatch_exited.load(Ordering::SeqCst),
            g(&d.tokens_taken),
            g(&d.reads),
            g(&d.forwarded),
            g(&d.handled),
            g(&d.armed),
            g(&d.cmds),
            g(&d.calls_sent),
            g(&d.lookups_started),
            g(&d.lookups_finished),
        );
        let tab = self.tab();
        out.push_str(&format!("  table: init_done={} {} nodes\n", tab.is_init_done(), tab.len()));
        {
            // the table lock is only held while formatting
            let st = tab.state();
            for (i, b) in st.buckets.iter().enumerate() {
                if b.entries.is_empty() && b.replacements.is_empty() {
                    continue;
                }
                let ids: Vec<String> = b.entries.iter().map(|n| format!("{}(live={})", &n.id().to_string()[..8], n.liveness_checks)).collect();
                out.push_str(&format!("    bucket {i}: entries [{}] replacements {}\n", ids.join(" "), b.replacements.len()));
            }
            out.push_str(&format!("    nursery: {}\n", st.nursery.len()));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self.inner.cmd_tx.send(Cmd::Dump(tx)).is_err() {
            out.push_str("  dispatch: command channel closed\n");
        } else {
            match tokio::time::timeout(Duration::from_secs(2), rx).await {
                Ok(Ok(s)) => out.push_str(&s),
                Ok(Err(_)) => out.push_str("  dispatch: dropped the dump request\n"),
                Err(_) => out.push_str("  dispatch: NO ANSWER within 2 s (the dispatch loop is stuck or gone)\n"),
            }
        }
        out
    }

    /// Go `handlePacket`: decodes and processes an incoming packet from the network.
    async fn handle_packet(&self, st: &mut DispatchState, mut rawpacket: Vec<u8>, from_addr: SocketAddr) -> Result<(), String> {
        let addr = enode::udp_addr_string(&from_addr);
        let (from_id, res) = {
            let mut codec = self.inner.codec.lock().unwrap();
            codec.decode(&mut rawpacket, &addr)
        };
        let (from_node, packet) = match res {
            Ok(r) => r,
            Err(e) => {
                crate::log::debug_v("Bad discv5 packet", &[("id", crate::log::LogVal::id(&from_id)), ("addr", addr.into()), ("err", e.to_string().into())]);
                return Err(e.to_string());
            }
        };
        if let Some(n) = from_node {
            // Handshake succeeded, add to table.
            self.tab().add_seen_node(DNode::wrap(&n));
        }
        if packet.kind() != v5wire::WHOAREYOU_PACKET {
            // WHOAREYOU logged separately to report errors.
            crate::log::trace_v(&format!("<< {}", packet.name()), &[("id", crate::log::LogVal::id(&from_id)), ("addr", addr.into())]);
        }
        self.handle(st, packet, from_id, from_addr).await;
        Ok(())
    }

    /// Go `handleCallResponse`: dispatches a response packet to the call waiting for it.
    fn handle_call_response(&self, st: &mut DispatchState, from_id: &ID, from_addr: SocketAddr, p: &Packet) -> bool {
        let Some(ac) = st.active_call_by_node.get_mut(from_id) else {
            crate::log::debug_v(&format!("Unsolicited/late {} response", p.name()), &[("id", crate::log::LogVal::id(&from_id)), ("addr", from_addr.to_string().into())]);
            return false;
        };
        if p.request_id() != Some(&ac.reqid[..]) {
            crate::log::debug_v(&format!("Unsolicited/late {} response", p.name()), &[("id", crate::log::LogVal::id(&from_id)), ("addr", from_addr.to_string().into())]);
            return false;
        }
        if !ip_equal(Some(from_addr.ip()), ac.node.ip()) || from_addr.port() != ac.node.udp() {
            crate::log::debug_v(&format!("{} from wrong endpoint", p.name()), &[("id", crate::log::LogVal::id(&from_id)), ("addr", from_addr.to_string().into())]);
            return false;
        }
        if p.kind() != ac.response_type {
            crate::log::debug_v(&format!("Wrong discv5 response type {}", p.name()), &[("id", crate::log::LogVal::id(&from_id)), ("addr", from_addr.to_string().into())]);
            return false;
        }
        self.start_response_timeout(ac);
        let _ = ac.ch.send(p.clone());
        true
    }

    /// Go `getNode`: looks for a node record in table and database.
    fn get_node(&self, id: &ID) -> Option<Node> {
        if let Some(n) = self.tab().get_node(id) {
            return Some(n);
        }
        self.inner.local_node.database().node(id)
    }

    /// Go `handle`: processes incoming packets according to their message type.
    async fn handle(&self, st: &mut DispatchState, p: Packet, from_id: ID, from_addr: SocketAddr) {
        match &p {
            Packet::Unknown(u) => self.handle_unknown(u.nonce, from_id, from_addr).await,
            Packet::Whoareyou(w) => self.handle_whoareyou(st, w.clone(), from_id, from_addr).await,
            Packet::Ping(ping) => self.handle_ping(ping, from_id, from_addr).await,
            Packet::Pong(pong) => {
                if self.handle_call_response(st, &from_id, from_addr, &p) {
                    let ip = match pong.to_ip.len() {
                        4 => Some(IpAddr::from(<[u8; 4]>::try_from(&pong.to_ip[..]).unwrap())),
                        16 => Some(IpAddr::from(<[u8; 16]>::try_from(&pong.to_ip[..]).unwrap())),
                        _ => None,
                    };
                    if let Some(ip) = ip {
                        self.inner.local_node.udp_endpoint_statement(&from_addr, &SocketAddr::new(ip, pong.to_port));
                    }
                }
            }
            Packet::Findnode(f) => self.handle_findnode(f, from_id, from_addr).await,
            Packet::Nodes(_) => {
                self.handle_call_response(st, &from_id, from_addr, &p);
            }
            Packet::TalkRequest(t) => self.handle_talk_request(t, from_id, from_addr).await,
            Packet::TalkResponse(_) => {
                self.handle_call_response(st, &from_id, from_addr, &p);
            }
            _ => {}
        }
    }

    /// Go `handleUnknown`: initiates a handshake by responding with WHOAREYOU.
    async fn handle_unknown(&self, nonce: Nonce, from_id: ID, from_addr: SocketAddr) {
        let mut challenge = Whoareyou { nonce, ..Default::default() };
        let _ = getrandom::fill(&mut challenge.id_nonce);
        if let Some(n) = self.get_node(&from_id) {
            challenge.record_seq = n.seq();
            challenge.node = Some(n);
        }
        let mut p = Packet::Whoareyou(challenge);
        let _ = self.send_response(&from_id, from_addr, &mut p).await;
    }

    /// Go `handleWhoareyou`: resends the active call as a handshake packet.
    async fn handle_whoareyou(&self, st: &mut DispatchState, mut p: Whoareyou, from_id: ID, from_addr: SocketAddr) {
        let node_id = match self.match_with_call(st, &from_id, &p.nonce) {
            Ok(id) => id,
            Err(e) => {
                crate::log::debug_v("Invalid WHOAREYOU/v5", &[("addr", from_addr.to_string().into()), ("err", e.to_string().into())]);
                return;
            }
        };
        // Resend the call that was answered by WHOAREYOU.
        let mut c = st.active_call_by_node.remove(&node_id).expect("matched above");
        crate::log::trace_v("<< WHOAREYOU/v5", &[("id", crate::log::LogVal::id(&c.node.id())), ("addr", from_addr.to_string().into())]);
        c.handshake_count += 1;
        p.node = Some(c.node.clone());
        c.challenge = Some(p);
        self.send_call(st, c).await;
    }

    /// Go `matchWithCall`: checks whether a handshake attempt matches the active call.
    fn match_with_call(&self, st: &DispatchState, _from_id: &ID, nonce: &Nonce) -> Result<ID, &'static str> {
        let Some(node_id) = st.active_call_by_auth.get(nonce) else { return Err("no matching call") };
        let Some(c) = st.active_call_by_node.get(node_id) else { return Err("no matching call") };
        if c.handshake_count > 0 {
            return Err("second handshake");
        }
        Ok(*node_id)
    }

    /// Go `handlePing`: sends a PONG response.
    pub(crate) async fn handle_ping(&self, p: &v5wire::Ping, from_id: ID, from_addr: SocketAddr) {
        let remote_ip = canon_ip(from_addr.ip());
        // Handle IPv4 mapped IPv6 addresses in the event the local node is binded to an ipv6
        // interface.
        let to_ip = match remote_ip {
            IpAddr::V4(a) => a.octets().to_vec(),
            IpAddr::V6(a) => a.octets().to_vec(),
        };
        let mut resp = Packet::Pong(v5wire::Pong { req_id: p.req_id.clone(), to_ip, to_port: from_addr.port(), enr_seq: self.inner.local_node.node().seq() });
        let _ = self.send_response(&from_id, from_addr, &mut resp).await;
    }

    /// Go `handleFindnode`: returns nodes to the requester.
    async fn handle_findnode(&self, p: &v5wire::Findnode, from_id: ID, from_addr: SocketAddr) {
        let nodes = self.collect_table_nodes(from_addr.ip(), &p.distances, FINDNODE_RESULT_LIMIT);
        for resp in pack_nodes(&p.req_id, &nodes) {
            let mut pk = Packet::Nodes(resp);
            let _ = self.send_response(&from_id, from_addr, &mut pk).await;
        }
    }

    /// Go `collectTableNodes`: creates a FINDNODE result set for the given distances.
    pub(crate) fn collect_table_nodes(&self, rip: IpAddr, distances: &[usize], limit: usize) -> Vec<Node> {
        let mut nodes = vec![];
        let mut processed: HashSet<usize> = HashSet::new();
        for &dist in distances {
            // Reject duplicate / invalid distances.
            if processed.contains(&dist) || dist > 256 {
                continue;
            }

            // Get the nodes.
            let bn: Vec<Node> = if dist == 0 {
                vec![self.self_node()]
            } else {
                let st = self.tab().state();
                st.buckets[Table::bucket_index_at_distance(dist as i32)].entries.iter().map(|n| n.node.clone()).collect()
            };
            processed.insert(dist);

            // Apply some pre-checks to avoid sending invalid nodes.
            for n in bn {
                // TODO livenessChecks > 1
                if check_relay(Some(rip), n.ip()).is_err() {
                    continue;
                }
                nodes.push(n);
                if nodes.len() >= limit {
                    return nodes;
                }
            }
        }
        nodes
    }

    /// Go `handleTalkRequest`: runs the talk request handler of the requested protocol.
    async fn handle_talk_request(&self, p: &v5wire::TalkRequest, from_id: ID, from_addr: SocketAddr) {
        let handler = self.inner.trhandlers.lock().unwrap().get(&p.protocol).cloned();
        let response = match handler {
            Some(h) => h(from_id, from_addr, &p.message),
            None => None,
        };
        let mut resp = Packet::TalkResponse(v5wire::TalkResponse { req_id: p.req_id.clone(), message: response.unwrap_or_default() });
        let _ = self.send_response(&from_id, from_addr, &mut resp).await;
    }
}

/// A UDP destination whose IP may be absent (Go `*net.UDPAddr` with a nil IP).
struct UdpTarget {
    ip: Option<IpAddr>,
    port: u16,
}

impl std::fmt::Display for UdpTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.ip {
            Some(ip) => f.write_str(&enode::udp_addr_string(&SocketAddr::new(ip, self.port))),
            None => write!(f, ":{}", self.port),
        }
    }
}

fn udp_addr(n: &Node) -> UdpTarget {
    UdpTarget { ip: n.ip().map(canon_ip), port: n.udp() }
}

#[cfg(test)]
impl UdpV5 {
    /// Test hook (Go `<-test.udp.readNextCh`): takes the "arm next read" token that dispatch
    /// issues after handling a packet, which proves that the packet was fully handled.
    ///
    /// Go closes `readNextCh` when `dispatch` returns, so the receive of a waiter that races with
    /// the close returns instead of blocking for ever: `None` here once dispatch is gone and no
    /// token is left.
    pub(crate) async fn inner_read_next(&self) -> Option<()> {
        let mut rx = self.inner.read_next_rx.lock().await;
        tokio::select! {
            biased;
            t = rx.recv() => t,
            _ = self.inner.dispatch_done.wait() => rx.try_recv().ok(),
        }
    }
}
