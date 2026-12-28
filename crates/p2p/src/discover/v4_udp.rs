//! Port of `p2p/discover/v4_udp.go`: the Node Discovery Protocol v4 over UDP.

use super::lookup::{Lookup, LookupFunc, LookupIterator, QueryFunc};
use super::node::{DNode, UdpAddr};
use super::table::{Table, TableTransport, BUCKET_SIZE};
use super::v4wire::{self, Packet, Pubkey};
use super::{Config, DiscError, ReadPacket, UdpConn};
use crate::enode::{new_v4, LocalNode, Node, NodeIterator, Secp256k1, DB, ID};
use crate::enr::IdentityScheme;
use crate::netutil::{self, Netlist};
use crate::util::{BoxFuture, Signal};
use quorum_crypto::{self as crypto, PrivateKey, PublicKey};
use quorum_rlp::RawValue;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

pub(crate) const RESP_TIMEOUT: Duration = Duration::from_millis(500);
pub(crate) const EXPIRATION: Duration = Duration::from_secs(20);
pub(crate) const BOND_EXPIRATION: Duration = Duration::from_secs(24 * 3600);

pub(crate) use super::lookup::MAX_FINDNODE_FAILURES;
const NTP_FAILURE_THRESHOLD: i32 = 32; // Continuous timeouts after which to check NTP
const NTP_WARNING_COOLDOWN: Duration = Duration::from_secs(10 * 60); // Minimum amount of time to pass before repeating NTP warning

/// Go `maxPacketSize`: maximum UDP packet size (1280 bytes: the IPv6 minimum MTU).
pub(crate) const MAX_PACKET_SIZE: usize = 1280;

type ReplyMatchFunc = Box<dyn FnMut(&Packet) -> (bool, bool) + Send>;

/// Go `replyMatcher`: represents a pending reply.
struct ReplyMatcher {
    // these fields must match in the reply.
    from: ID,
    ip: Option<IpAddr>,
    ptype: u8,

    // time when the request must complete
    deadline: Instant,

    // callback is called when a matching reply arrives. If it returns matched == true, the
    // reply was acceptable. The second return value indicates whether the callback should be
    // removed from the pending reply queue. If it returns false, the reply is considered
    // incomplete and the callback will be invoked again for the next matching reply.
    callback: ReplyMatchFunc,

    // errc receives nil when the callback indicates completion or an error if no further
    // reply is received within the timeout.
    errc: Option<oneshot::Sender<Result<(), DiscError>>>,

    // reply contains the most recent reply. This field is safe for reading after errc has
    // received a value.
    reply: Arc<Mutex<Option<Packet>>>,
    id: u64,

    // added is signalled by loop_ after the matcher has been appended to the pending list.
    // Go's addReplyMatcher channel is unbuffered: pending() blocks until loop_ has received
    // the matcher, so a request sent after pending() returns cannot be answered before its
    // matcher is registered.
    added: Option<oneshot::Sender<()>>,
}

/// The caller's side of a [`ReplyMatcher`].
pub(crate) struct Pending {
    errc: oneshot::Receiver<Result<(), DiscError>>,
    reply: Arc<Mutex<Option<Packet>>>,
}

impl Pending {
    pub(crate) async fn wait(self) -> (Result<(), DiscError>, Option<Packet>) {
        let r = self.errc.await.unwrap_or(Err(DiscError::Closed));
        let reply = self.reply.lock().unwrap().clone();
        (r, reply)
    }

    fn failed(e: DiscError) -> Pending {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(Err(e));
        Pending { errc: rx, reply: Arc::new(Mutex::new(None)) }
    }
}

/// Go `reply`: a reply packet.
struct Reply {
    from: ID,
    ip: Option<IpAddr>,
    data: Packet,
    // loop indicates whether there was a matching request by sending on this channel.
    matched: oneshot::Sender<bool>,
}

pub(crate) struct V4Inner {
    conn: Arc<dyn UdpConn>,
    netrestrict: Option<Netlist>,
    priv_: PrivateKey,
    local_node: Arc<LocalNode>,
    db: Arc<DB>,
    tab: OnceLock<Table>,
    close_once: AtomicBool,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,

    add_reply_matcher: mpsc::UnboundedSender<ReplyMatcher>,
    gotreply: mpsc::UnboundedSender<Reply>,
    close_ctx: Signal,
    next_matcher_id: std::sync::atomic::AtomicU64,
    valid_schemes: Arc<dyn IdentityScheme + Send + Sync>,
}

/// Go `UDPv4`: implements the v4 wire protocol.
#[derive(Clone)]
pub struct UdpV4 {
    pub(crate) inner: Arc<V4Inner>,
}

/// The table's view of the transport; it does not keep the socket alive.
struct V4Transport(Weak<V4Inner>);

impl TableTransport for V4Transport {
    fn self_node(&self) -> Node {
        self.0.upgrade().map(|t| t.local_node.node()).expect("transport dropped")
    }

    fn request_enr<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<Node, DiscError>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV4 { inner: t }.request_enr(n).await,
                None => Err(DiscError::Closed),
            }
        })
    }

    fn lookup_random(&self) -> BoxFuture<'_, Vec<Node>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV4 { inner: t }.lookup_random().await,
                None => vec![],
            }
        })
    }

    fn lookup_self(&self) -> BoxFuture<'_, Vec<Node>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV4 { inner: t }.lookup_self().await,
                None => vec![],
            }
        })
    }

    fn ping<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<u64, DiscError>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(t) => UdpV4 { inner: t }.ping_seq(n).await,
                None => Err(DiscError::Closed),
            }
        })
    }
}

/// Go `ListenV4`: starts listening for discovery packets on the given UDP socket. Must be called
/// from within a tokio runtime.
pub fn listen_v4(c: Arc<dyn UdpConn>, ln: Arc<LocalNode>, cfg: Config) -> Result<UdpV4, String> {
    let priv_ = cfg.private_key.ok_or_else(|| "discover: Config.PrivateKey must be set".to_string())?;
    let (add_tx, add_rx) = mpsc::unbounded_channel();
    let (got_tx, got_rx) = mpsc::unbounded_channel();
    let valid_schemes: Arc<dyn IdentityScheme + Send + Sync> = match cfg.valid_schemes {
        Some(s) => s,
        None => Arc::new(super::ValidSchemes),
    };
    let inner = Arc::new(V4Inner {
        conn: c,
        netrestrict: cfg.net_restrict,
        priv_,
        db: ln.database().clone(),
        local_node: ln,
        tab: OnceLock::new(),
        close_once: AtomicBool::new(false),
        tasks: Mutex::new(vec![]),
        add_reply_matcher: add_tx,
        gotreply: got_tx,
        close_ctx: Signal::new(),
        next_matcher_id: std::sync::atomic::AtomicU64::new(0),
        valid_schemes,
    });
    let tab = Table::new(Arc::new(V4Transport(Arc::downgrade(&inner))), inner.db.clone(), &cfg.bootnodes)?;
    let _ = inner.tab.set(tab.clone());
    tab.start();

    let t = UdpV4 { inner: inner.clone() };
    let h1 = tokio::spawn(t.clone().loop_(add_rx, got_rx));
    let h2 = tokio::spawn(t.clone().read_loop(cfg.unhandled));
    inner.tasks.lock().unwrap().extend([h1, h2]);
    Ok(t)
}

fn since(t: SystemTime) -> Duration {
    SystemTime::now().duration_since(t).unwrap_or(Duration::ZERO)
}

fn unix_after(d: Duration) -> u64 {
    (SystemTime::now() + d).duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl UdpV4 {
    fn tab(&self) -> &Table {
        self.inner.tab.get().expect("table not set")
    }

    /// The routing table (for tests and diagnostics).
    pub fn table(&self) -> &Table {
        self.tab()
    }

    /// Go `Self`: returns the local node.
    pub fn self_node(&self) -> Node {
        self.inner.local_node.node()
    }

    /// Go `Close`: shuts down the socket and aborts any running queries.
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

    /// Go `Resolve`: searches for a specific node with the given ID and tries to get the most
    /// recent version of the node record for it. It returns n if the node could not be
    /// resolved.
    pub async fn resolve(&self, n: &Node) -> Node {
        // Try asking directly. This works if the node is still responding on the endpoint we
        // have.
        if let Ok(rn) = self.request_enr(n).await {
            return rn;
        }
        // Check table for the ID, we might have a newer version there.
        let mut n = n.clone();
        if let Some(intable) = self.tab().get_node(&n.id()) {
            if intable.seq() > n.seq() {
                n = intable;
                if let Ok(rn) = self.request_enr(&n).await {
                    return rn;
                }
            }
        }
        // Otherwise perform a network lookup.
        let mut key = Secp256k1(None);
        if n.load(&mut key).is_err() {
            return n; // no secp256k1 key
        }
        let result = self.lookup_pubkey(&key.0.unwrap()).await;
        for rn in result {
            if rn.id() == n.id() {
                if let Ok(rn) = self.request_enr(&rn).await {
                    return rn;
                }
            }
        }
        n
    }

    pub(crate) fn our_endpoint(&self) -> v4wire::Endpoint {
        let n = self.self_node();
        let ip = n.ip().map(super::canon_ip).unwrap_or(IpAddr::from([0, 0, 0, 0]));
        let mut ep = v4wire::Endpoint::new(&SocketAddr::new(ip, n.udp()), n.tcp());
        if n.ip().is_none() {
            ep.ip = vec![];
        }
        ep
    }

    /// Go `Ping`: sends a ping message to the given node.
    pub async fn ping(&self, n: &Node) -> Result<(), DiscError> {
        self.ping_seq(n).await.map(|_| ())
    }

    /// Go `ping`: sends a ping message to the given node and waits for a reply.
    pub(crate) async fn ping_seq(&self, n: &Node) -> Result<u64, DiscError> {
        let addr = UdpAddr { ip: n.ip().map(super::canon_ip), port: n.udp() };
        let rm = self.send_ping(n.id(), addr, None).await;
        let (r, reply) = rm.wait().await;
        r?;
        match reply {
            Some(Packet::Pong(p)) => Ok(p.enr_seq()),
            _ => Ok(0),
        }
    }

    /// Go `sendPing`: sends a ping message to the given node and invokes the callback when the
    /// reply arrives.
    pub(crate) async fn send_ping(&self, toid: ID, toaddr: UdpAddr, callback: Option<Box<dyn FnOnce() + Send>>) -> Pending {
        let req = self.make_ping(&toaddr);
        let pkt = Packet::Ping(req);
        let (packet, hash) = match v4wire::encode(&self.inner.priv_, &pkt) {
            Ok(x) => x,
            Err(e) => return Pending::failed(DiscError::Other(e.to_string())),
        };
        let mut callback = callback;
        let hash2 = hash.clone();
        let rm = self.pending(
            toid,
            toaddr.ip,
            v4wire::PONG_PACKET,
            Box::new(move |p| {
                let matched = matches!(p, Packet::Pong(pong) if pong.reply_tok == hash2);
                if matched {
                    if let Some(cb) = callback.take() {
                        cb();
                    }
                }
                (matched, matched)
            }),
        ).await;
        if let Some(sa) = toaddr.socket() {
            self.inner.local_node.udp_contact(&sa);
        }
        self.write(&toaddr, toid, pkt.name(), &packet).await;
        rm
    }

    fn make_ping(&self, toaddr: &UdpAddr) -> v4wire::Ping {
        let seq = quorum_rlp::encode(&self.inner.local_node.node().seq());
        let to = match toaddr.socket() {
            Some(sa) => v4wire::Endpoint::new(&sa, 0),
            None => v4wire::Endpoint { ip: vec![], udp: toaddr.port, tcp: 0 },
        };
        v4wire::Ping { version: 4, from: self.our_endpoint(), to, expiration: unix_after(EXPIRATION), rest: vec![RawValue(seq)] }
    }

    /// Go `LookupPubkey`: finds the closest nodes to the given public key.
    pub async fn lookup_pubkey(&self, key: &PublicKey) -> Vec<Node> {
        if self.tab().is_empty() {
            // No nodes in the table, so the lookup would be pointless. Wait for table refresh.
            self.tab().refresh().await;
        }
        self.new_lookup(self.inner.close_ctx.clone(), v4wire::encode_pubkey(key)).run().await
    }

    /// Go `RandomNodes`: an iterator that finds random nodes in the DHT.
    pub fn random_nodes(&self) -> Arc<dyn NodeIterator> {
        let t = self.clone();
        let next: LookupFunc = Arc::new(move |ctx| t.new_random_lookup(ctx));
        Arc::new(LookupIterator::new(tokio::runtime::Handle::current(), self.inner.close_ctx.clone(), next))
    }

    /// Go `lookupRandom`: implements transport.
    pub(crate) async fn lookup_random(&self) -> Vec<Node> {
        self.new_random_lookup(self.inner.close_ctx.clone()).run().await
    }

    /// Go `lookupSelf`: implements transport.
    pub(crate) async fn lookup_self(&self) -> Vec<Node> {
        let key = v4wire::encode_pubkey(&self.inner.priv_.public_key());
        self.new_lookup(self.inner.close_ctx.clone(), key).run().await
    }

    pub(crate) fn new_random_lookup(&self, ctx: Signal) -> Lookup {
        let mut target = Pubkey::default();
        getrandom::fill(&mut target.0).expect("system randomness unavailable");
        self.new_lookup(ctx, target)
    }

    pub(crate) fn new_lookup(&self, ctx: Signal, target_key: Pubkey) -> Lookup {
        let target = ID(crypto::keccak256(&target_key.0).0);
        let t = self.clone();
        let q: QueryFunc = Arc::new(move |n: DNode| {
            let t = t.clone();
            Box::pin(async move {
                match t.findnode(n.id(), n.addr(), target_key).await {
                    Ok(r) => (r, None),
                    Err(e) => (vec![], Some(e)),
                }
            })
        });
        Lookup::new(ctx, self.tab().clone(), target, q)
    }

    /// Go `findnode`: sends a findnode request to the given node and waits until the node has
    /// sent up to k neighbors.
    pub(crate) async fn findnode(&self, toid: ID, toaddr: UdpAddr, target: Pubkey) -> Result<Vec<DNode>, DiscError> {
        self.ensure_bond(toid, toaddr).await;

        // Add a matcher for 'neighbours' replies to the pending reply queue. The matcher is
        // called when a neighbours packet arrives from the node.
        let nodes: Arc<Mutex<Vec<DNode>>> = Arc::new(Mutex::new(Vec::with_capacity(BUCKET_SIZE)));
        let nreceived = Arc::new(Mutex::new(0usize));
        let (nodes2, nrecv2, t) = (nodes.clone(), nreceived.clone(), self.clone());
        let rm = self.pending(
            toid,
            toaddr.ip,
            v4wire::NEIGHBORS_PACKET,
            Box::new(move |r| {
                let Packet::Neighbors(reply) = r else { return (false, false) };
                let mut recv = nrecv2.lock().unwrap();
                for rn in &reply.nodes {
                    *recv += 1;
                    match t.node_from_rpc(&toaddr, rn) {
                        Ok(n) => nodes2.lock().unwrap().push(n),
                        Err(e) => {
                            crate::log::trace_v("Invalid neighbor node received", &[("addr", toaddr.to_string().into()), ("err", e.to_string().into())]);
                        }
                    }
                }
                (true, *recv >= BUCKET_SIZE)
            }),
        ).await;

        // Send the packet.
        let req = Packet::Findnode(v4wire::Findnode { target, expiration: unix_after(EXPIRATION), rest: vec![] });
        self.send(&toaddr, toid, &req).await;

        // Ensure that callback is called once the last reply is received or the request times
        // out. (A partial result with a timeout is not an error.)
        let (err, reply) = rm.wait().await;
        let err = match err {
            Err(DiscError::Timeout) if reply.is_some() => Ok(()),
            e => e,
        };
        let nodes = std::mem::take(&mut *nodes.lock().unwrap());
        err.map(|_| nodes)
    }

    /// Go `RequestENR`: sends an ENRRequest packet to the given node and waits for a response.
    pub async fn request_enr(&self, n: &Node) -> Result<Node, DiscError> {
        let addr = UdpAddr { ip: n.ip().map(super::canon_ip), port: n.udp() };
        self.ensure_bond(n.id(), addr).await;

        let req = Packet::EnrRequest(v4wire::EnrRequest { expiration: unix_after(EXPIRATION), rest: vec![] });
        let (packet, hash) = v4wire::encode(&self.inner.priv_, &req).map_err(|e| DiscError::Other(e.to_string()))?;

        // Add a matcher for the reply to the pending reply queue. Responses are matched if
        // they reference the request packet.
        let hash2 = hash.clone();
        let rm = self.pending(
            n.id(),
            addr.ip,
            v4wire::ENR_RESPONSE_PACKET,
            Box::new(move |r| {
                let matched = matches!(r, Packet::EnrResponse(p) if p.reply_tok == hash2);
                (matched, matched)
            }),
        ).await;
        // Send the packet and wait for the reply.
        self.write(&addr, n.id(), req.name(), &packet).await;
        let (err, reply) = rm.wait().await;
        err?;

        // Verify the response record.
        let Some(Packet::EnrResponse(resp)) = reply else { return Err(DiscError::other("no reply")) };
        let resp_n = Node::new(&*self.inner.valid_schemes, &resp.record).map_err(|e| DiscError::Other(e.to_string()))?;
        if resp_n.id() != n.id() {
            return Err(DiscError::other("invalid ID in response record"));
        }
        if resp_n.seq() < n.seq() {
            return Ok(n.clone()); // response record is older
        }
        if let (Some(ip), Some(rip)) = (addr.ip, resp_n.ip()) {
            netutil::check_relay_ip(&ip, &rip).map_err(|e| DiscError::Other(format!("invalid IP in response record: {e}")))?;
        }
        Ok(resp_n)
    }

    /// Go `pending`: adds a reply matcher to the pending reply queue.
    ///
    /// Go's `addReplyMatcher` channel is unbuffered, so `pending` does not return until
    /// `loop_` has queued the matcher. Waiting for the acknowledgement here preserves that
    /// ordering: a reply to a request sent after this call cannot be handled as unsolicited
    /// just because `loop_` has not yet drained the add queue.
    pub(crate) async fn pending(&self, id: ID, ip: Option<IpAddr>, ptype: u8, callback: ReplyMatchFunc) -> Pending {
        let (tx, rx) = oneshot::channel();
        let reply = Arc::new(Mutex::new(None));
        let (added_tx, mut added_rx) = oneshot::channel();
        let p = ReplyMatcher {
            from: id,
            ip,
            ptype,
            deadline: Instant::now(),
            callback,
            errc: Some(tx),
            reply: reply.clone(),
            id: self.inner.next_matcher_id.fetch_add(1, Ordering::SeqCst),
            added: Some(added_tx),
        };
        if self.inner.close_ctx.is_fired() {
            let _ = p.errc.unwrap().send(Err(DiscError::Closed));
        } else if let Err(e) = self.inner.add_reply_matcher.send(p) {
            let _ = e.0.errc.unwrap().send(Err(DiscError::Closed));
        } else {
            tokio::select! {
                _ = &mut added_rx => {}
                _ = self.inner.close_ctx.wait() => {}
            }
        }
        Pending { errc: rx, reply }
    }

    /// Go `handleReply`: dispatches a reply packet, invoking reply matchers. It returns
    /// whether any matcher considered the packet acceptable.
    pub(crate) async fn handle_reply(&self, from: ID, from_ip: Option<IpAddr>, req: Packet) -> bool {
        let (tx, rx) = oneshot::channel();
        if self.inner.gotreply.send(Reply { from, ip: from_ip, data: req, matched: tx }).is_err() {
            return false;
        }
        tokio::select! {
            r = rx => r.unwrap_or(false),
            _ = self.inner.close_ctx.wait() => false,
        }
    }

    /// Go `loop`: runs in its own task. It keeps track of the pending reply queue.
    async fn loop_(self, mut add_rx: mpsc::UnboundedReceiver<ReplyMatcher>, mut got_rx: mpsc::UnboundedReceiver<Reply>) {
        let mut plist: Vec<ReplyMatcher> = Vec::new();
        let mut next_timeout: Option<u64> = None; // head of plist when timeout was last reset
        let mut cont_timeouts = 0; // number of continuous timeouts to do NTP checks
        let mut ntp_warn_time: Option<Instant> = None;
        let mut timeout = Box::pin(tokio::time::sleep(Duration::from_secs(3600 * 24 * 365)));
        let mut timer_active = false;

        loop {
            // reset_timeout
            if !plist.is_empty() && next_timeout != Some(plist[0].id) {
                let now = Instant::now();
                let i = 0;
                next_timeout = None;
                timer_active = false;
                while i < plist.len() {
                    let id = plist[i].id;
                    let dist = plist[i].deadline.saturating_duration_since(now);
                    if plist[i].deadline < now + 2 * RESP_TIMEOUT {
                        next_timeout = Some(id);
                        timeout.as_mut().reset(now + dist);
                        timer_active = true;
                        break;
                    }
                    let mut rm = plist.remove(i);
                    if let Some(c) = rm.errc.take() {
                        let _ = c.send(Err(DiscError::ClockWarp));
                    }
                }
                let _ = dist_unused();
            } else if plist.is_empty() {
                timer_active = false;
                next_timeout = None;
            }

            tokio::select! {
                _ = self.inner.close_ctx.wait() => {
                    for mut p in plist.drain(..) {
                        if let Some(c) = p.errc.take() { let _ = c.send(Err(DiscError::Closed)); }
                    }
                    return;
                }

                Some(mut p) = add_rx.recv() => {
                    p.deadline = Instant::now() + RESP_TIMEOUT;
                    plist.push(p);
                    if let Some(added) = plist.last_mut().unwrap().added.take() {
                        let _ = added.send(());
                    }
                }

                Some(r) = got_rx.recv() => {
                    // A reply arrived. Find the matching request(s).
                    let mut matched = false; // whether any replyMatcher considered the reply acceptable.
                    let mut i = 0;
                    while i < plist.len() {
                        let p = &mut plist[i];
                        if p.from == r.from && p.ptype == r.data.kind() && p.ip == r.ip {
                            let (ok, request_done) = (p.callback)(&r.data);
                            matched = matched || ok;
                            *p.reply.lock().unwrap() = Some(r.data.clone());
                            if request_done {
                                if let Some(c) = p.errc.take() { let _ = c.send(Ok(())); }
                                plist.remove(i);
                                cont_timeouts = 0;
                                continue;
                            }
                            cont_timeouts = 0;
                        }
                        i += 1;
                    }
                    let _ = r.matched.send(matched);
                }

                _ = &mut timeout, if timer_active => {
                    next_timeout = None;
                    timer_active = false;
                    // Notify and remove callbacks whose deadline is in the past.
                    let now = Instant::now();
                    let mut i = 0;
                    while i < plist.len() {
                        if now >= plist[i].deadline {
                            let mut p = plist.remove(i);
                            if let Some(c) = p.errc.take() { let _ = c.send(Err(DiscError::Timeout)); }
                            cont_timeouts += 1;
                        } else {
                            i += 1;
                        }
                    }
                    // If we've accumulated too many timeouts, do an NTP time sync check
                    if cont_timeouts > NTP_FAILURE_THRESHOLD {
                        if ntp_warn_time.map(|t| t.elapsed() >= NTP_WARNING_COOLDOWN).unwrap_or(true) {
                            ntp_warn_time = Some(Instant::now());
                            tokio::task::spawn_blocking(super::ntp::check_clock_drift);
                        }
                        cont_timeouts = 0;
                    }
                }
            }
        }
    }

    /// Go `send`: sends a packet.
    pub(crate) async fn send(&self, toaddr: &UdpAddr, toid: ID, req: &Packet) -> Option<Vec<u8>> {
        let (packet, hash) = match v4wire::encode(&self.inner.priv_, req) {
            Ok(x) => x,
            Err(_) => return None,
        };
        self.write(toaddr, toid, req.name(), &packet).await;
        Some(hash)
    }

    async fn write(&self, toaddr: &UdpAddr, toid: ID, what: &str, packet: &[u8]) {
        let res = match toaddr.socket() {
            Some(sa) => self.inner.conn.write_to_udp(packet, sa).await.map(|_| ()),
            None => Err(std::io::Error::other("missing address")),
        };
        crate::log::trace_v(
            &format!(">> {what}"),
            &[("id", crate::log::LogVal::id(&toid)), ("addr", toaddr.to_string().into()), ("err", (res.err().map(|e| e.to_string()).unwrap_or_default()).into())],
        );
    }

    /// Go `readLoop`: runs in its own task. It handles incoming UDP packets.
    async fn read_loop(self, unhandled: Option<mpsc::Sender<ReadPacket>>) {
        let mut buf = vec![0u8; MAX_PACKET_SIZE];
        loop {
            let (nbytes, from) = match self.inner.conn.read_from_udp(&mut buf).await {
                Ok(x) => x,
                Err(e) if netutil::is_temporary_error(&e) => {
                    crate::log::debug_v("Temporary UDP read error", &[("err", e.to_string().into())]);
                    continue;
                }
                Err(e) => {
                    if e.kind() != std::io::ErrorKind::UnexpectedEof {
                        crate::log::debug_v("UDP read error", &[("err", e.to_string().into())]);
                    }
                    return;
                }
            };
            if self.handle_packet(from, &buf[..nbytes]).await.is_err() {
                if let Some(u) = &unhandled {
                    let _ = u.try_send(ReadPacket { data: buf[..nbytes].to_vec(), addr: from });
                }
            }
        }
    }

    pub(crate) async fn handle_packet(&self, from: SocketAddr, buf: &[u8]) -> Result<(), DiscError> {
        let (packet, from_key, hash) = match v4wire::decode(buf) {
            Ok(x) => x,
            Err(e) => {
                crate::log::debug_v("Bad discv4 packet", &[("addr", from.to_string().into()), ("err", e.err.to_string().into())]);
                return Err(DiscError::Other(e.err.to_string()));
            }
        };
        let from_id = from_key.id();
        let from = super::canon_addr(from);
        let pre = self.preverify(&packet, from, from_id, &from_key).await;
        crate::log::trace_v(
            &format!("<< {}", packet.name()),
            &[("id", crate::log::LogVal::id(&from_id)), ("addr", from.to_string().into()), ("err", (pre.as_ref().err().map(|e| e.to_string()).unwrap_or_default()).into())],
        );
        let sender_key = pre?;
        self.handle(&packet, from, from_id, &hash, sender_key).await;
        Ok(())
    }

    // Packet handlers.

    async fn preverify(&self, p: &Packet, from: SocketAddr, from_id: ID, from_key: &Pubkey) -> Result<Option<PublicKey>, DiscError> {
        match p {
            Packet::Ping(req) => {
                let sender_key = v4wire::decode_pubkey(from_key).map_err(|e| DiscError::Other(e.to_string()))?;
                if v4wire::expired(req.expiration) {
                    return Err(DiscError::Expired);
                }
                Ok(Some(sender_key))
            }
            Packet::Pong(req) => {
                if v4wire::expired(req.expiration) {
                    return Err(DiscError::Expired);
                }
                if !self.handle_reply(from_id, Some(from.ip()), p.clone()).await {
                    return Err(DiscError::UnsolicitedReply);
                }
                let to = req.to.ip_addr().map(|ip| SocketAddr::new(ip, req.to.udp));
                if let Some(to) = to {
                    self.inner.local_node.udp_endpoint_statement(&from, &to);
                }
                let _ = self.inner.db.update_last_pong_received(&from_id, Some(from.ip()), SystemTime::now());
                Ok(None)
            }
            Packet::Findnode(req) => {
                if v4wire::expired(req.expiration) {
                    return Err(DiscError::Expired);
                }
                if !self.check_bond(from_id, from.ip()) {
                    // No endpoint proof pong exists, we don't process the packet. This prevents
                    // an attack vector where the discovery protocol could be used to amplify
                    // traffic in a DDOS attack.
                    return Err(DiscError::UnknownNode);
                }
                Ok(None)
            }
            Packet::Neighbors(req) => {
                if v4wire::expired(req.expiration) {
                    return Err(DiscError::Expired);
                }
                if !self.handle_reply(from_id, Some(from.ip()), p.clone()).await {
                    return Err(DiscError::UnsolicitedReply);
                }
                Ok(None)
            }
            Packet::EnrRequest(req) => {
                if v4wire::expired(req.expiration) {
                    return Err(DiscError::Expired);
                }
                if !self.check_bond(from_id, from.ip()) {
                    return Err(DiscError::UnknownNode);
                }
                Ok(None)
            }
            Packet::EnrResponse(_) => {
                if !self.handle_reply(from_id, Some(from.ip()), p.clone()).await {
                    return Err(DiscError::UnsolicitedReply);
                }
                Ok(None)
            }
        }
    }

    async fn handle(&self, p: &Packet, from: SocketAddr, from_id: ID, mac: &[u8], sender_key: Option<PublicKey>) {
        let fromaddr = UdpAddr::from(from);
        match p {
            Packet::Ping(req) => {
                // Reply.
                let seq = quorum_rlp::encode(&self.inner.local_node.node().seq());
                let pong = Packet::Pong(v4wire::Pong {
                    to: v4wire::Endpoint::new(&from, req.from.tcp),
                    reply_tok: mac.to_vec(),
                    expiration: unix_after(EXPIRATION),
                    rest: vec![RawValue(seq)],
                });
                self.send(&fromaddr, from_id, &pong).await;

                // Ping back if our last pong on file is too far in the past.
                let n = DNode::wrap(&new_v4(&sender_key.expect("ping preverified"), Some(from.ip()), req.from.tcp, from.port()));
                if since(self.inner.db.last_pong_received(&n.id(), Some(from.ip()))) > BOND_EXPIRATION {
                    let t = self.clone();
                    let n2 = n.clone();
                    self.send_ping(from_id, fromaddr, Some(Box::new(move || t.tab().add_verified_node(n2)))).await;
                } else {
                    self.tab().add_verified_node(n.clone());
                }

                // Update node database and endpoint predictor.
                let _ = self.inner.db.update_last_ping_received(&n.id(), Some(from.ip()), SystemTime::now());
                if let Some(to) = req.to.ip_addr() {
                    self.inner.local_node.udp_endpoint_statement(&from, &SocketAddr::new(to, req.to.udp));
                }
            }
            Packet::Findnode(req) => {
                // Determine closest nodes.
                let target = ID(crypto::keccak256(&req.target.0).0);
                let closest = self.tab().findnode_by_id(target, BUCKET_SIZE, true).entries;

                // Send neighbors in chunks with at most maxNeighbors per packet to stay below the
                // packet size limit.
                let mut p = v4wire::Neighbors { nodes: vec![], expiration: unix_after(EXPIRATION), rest: vec![] };
                let mut sent = false;
                for n in &closest {
                    let ok = match n.ip() {
                        Some(ip) => netutil::check_relay_ip(&from.ip(), &ip).is_ok(),
                        None => false,
                    };
                    if ok {
                        p.nodes.push(node_to_rpc(n));
                    }
                    if p.nodes.len() == v4wire::MAX_NEIGHBORS {
                        self.send(&fromaddr, from_id, &Packet::Neighbors(p.clone())).await;
                        p.nodes.clear();
                        sent = true;
                    }
                }
                if !p.nodes.is_empty() || !sent {
                    self.send(&fromaddr, from_id, &Packet::Neighbors(p)).await;
                }
            }
            Packet::EnrRequest(_) => {
                let record = self.inner.local_node.node().record();
                self.send(&fromaddr, from_id, &Packet::EnrResponse(v4wire::EnrResponse { reply_tok: mac.to_vec(), record, rest: vec![] })).await;
            }
            Packet::Pong(_) | Packet::Neighbors(_) | Packet::EnrResponse(_) => {}
        }
    }

    /// Go `checkBond`: checks if the given node has a recent enough endpoint proof.
    fn check_bond(&self, id: ID, ip: IpAddr) -> bool {
        since(self.inner.db.last_pong_received(&id, Some(ip))) < BOND_EXPIRATION
    }

    /// Go `ensureBond`: solicits a ping from a node if we haven't seen a ping from it for a
    /// while. This ensures there is a valid endpoint proof on the remote end.
    async fn ensure_bond(&self, toid: ID, toaddr: UdpAddr) {
        let too_old = since(self.inner.db.last_ping_received(&toid, toaddr.ip)) > BOND_EXPIRATION;
        if too_old || self.inner.db.find_fails(&toid, toaddr.ip) > MAX_FINDNODE_FAILURES {
            let rm = self.send_ping(toid, toaddr, None).await;
            let _ = rm.wait().await;
            // Wait for them to ping back and process our pong.
            tokio::time::sleep(RESP_TIMEOUT).await;
        }
    }

    /// Go `nodeFromRPC`.
    fn node_from_rpc(&self, sender: &UdpAddr, rn: &v4wire::Node) -> Result<DNode, DiscError> {
        if rn.udp <= 1024 {
            return Err(DiscError::LowPort);
        }
        if let Some(sip) = sender.ip {
            netutil::check_relay_ip_bytes(&sip, &rn.ip).map_err(|e| DiscError::Other(e.to_string()))?;
        }
        let rip = v4wire::ip_from_bytes(&rn.ip);
        if let (Some(nr), Some(ip)) = (&self.inner.netrestrict, rip) {
            if !nr.contains(&ip) {
                return Err(DiscError::other("not contained in netrestrict whitelist"));
            }
        }
        let key = v4wire::decode_pubkey(&rn.id).map_err(|e| DiscError::Other(e.to_string()))?;
        let n = new_v4(&key, rip, rn.tcp, rn.udp);
        n.validate_complete().map_err(|e| DiscError::Other(e.to_string()))?;
        Ok(DNode::wrap(&n))
    }
}

fn dist_unused() {}

/// Go `nodeToRPC`.
pub(crate) fn node_to_rpc(n: &DNode) -> v4wire::Node {
    let mut key = Secp256k1(None);
    let ekey = if n.node.load(&mut key).is_ok() { key.0.map(|k| v4wire::encode_pubkey(&k)).unwrap_or_default() } else { Pubkey::default() };
    let ip = match n.node.ip() {
        Some(IpAddr::V4(a)) => a.octets().to_vec(),
        Some(IpAddr::V6(a)) => a.octets().to_vec(),
        None => vec![],
    };
    v4wire::Node { id: ekey, ip, udp: n.node.udp(), tcp: n.node.tcp() }
}

#[allow(dead_code)]
fn _unused(_: HashMap<u8, u8>) {}
