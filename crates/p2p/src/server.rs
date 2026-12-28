//! Port of `p2p/server.go` (with the Quorum additions: node permissioning, raft membership
//! check, istanbul/99 capability mapping) and `p2p/qlight_transport.go` hooks.
//!
//! The server runs as one tokio task (`run`, Go `Server.run`) plus the listener task, the
//! dial scheduler task and the discovery tasks. Each connection setup and each peer is a task;
//! there is no thread per peer.

use crate::conn::{Addr, Conn, ConnFlag, NetConn, INBOUND_CONN, TRUSTED_CONN};
use crate::dial::{self, DialConfig, DialScheduler, DialSetupFunc, NodeDialer, NodeResolver, TcpDialer, DEFAULT_MAX_PENDING_PEERS, INBOUND_THROTTLE_TIME};
use crate::discover::{self, listen_v4, ReadPacket, TokioUdp, UdpConn, UdpV4, UdpV5};
use crate::enode::{new_v4, FairMix, LocalNode, Node, NodeIterator, DB, ID};
use crate::enr;
use crate::event::{Feed, Subscription};
use crate::nat;
use crate::netutil::{self, Netlist};
use crate::peer::{self, count_matching_protocols, Peer, PeerEvent, PeerInfo, BASE_PROTOCOL_VERSION, PEER_EVENT_TYPE_ADD, PEER_EVENT_TYPE_DROP};
use crate::peer_error::{DiscReason, Error, PeerError, ERR_NOT_IN_RAFT_CLUSTER, ERR_PERMISSION_DENIED};
use crate::permission;
use crate::protocol::{Cap, Protocol};
use crate::transport::{new_rlpx, BoxStream, ProtoHandshake, Transport};
use crate::util::{BoxFuture, ExpHeap, Signal};
use quorum_common::duration::Duration;
use quorum_common::mclock::{self, Clock};
use quorum_crypto::{keccak256, PrivateKey, PublicKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{mpsc, oneshot, Semaphore};

/// Go `defaultDialTimeout`: the default timeout for dialing a peer.
pub const DEFAULT_DIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// Go `discmixTimeout`: time after which the mixer moves on to the next source.
const DISCMIX_TIMEOUT: Duration = Duration(5 * 1_000_000_000);
/// Go `defaultDialRatio`: the maximum fraction of peers that are dialed (1/3).
const DEFAULT_DIAL_RATIO: usize = 3;

/// Go `newTransport` hook.
pub type NewTransportFn = Arc<dyn Fn(BoxStream, Option<PublicKey>) -> BoxFuture<'static, Arc<dyn Transport>> + Send + Sync>;
/// Go `newPeerHook`.
pub type NewPeerHook = Arc<dyn Fn(&Arc<Peer>) + Send + Sync>;
/// Go `checkPeerInRaft`.
pub type CheckPeerInRaft = Arc<dyn Fn(&Node) -> bool + Send + Sync>;
/// Go `isNodePermissionedFunc`: `(node, nodename, currentNode, datadir, direction)`.
pub type IsNodePermissionedFn = Arc<dyn Fn(&Node, &str, &str, &str, &str) -> bool + Send + Sync>;
/// Go `listenFunc` hook.
pub type ListenFn = Arc<dyn Fn(&str) -> BoxFuture<'static, std::io::Result<Arc<dyn Listener>>> + Send + Sync>;

/// Go `net.Listener`.
pub trait Listener: Send + Sync {
    fn accept(&self) -> BoxFuture<'_, std::io::Result<NetConn>>;
    fn addr(&self) -> Addr;
    fn close(&self);
}

struct TcpListener {
    /// The socket; taken by `close`, so that it is closed once an accept in flight has ended
    /// (Go's `net.Listener.Close` closes the file descriptor, not only a flag).
    l: std::sync::Mutex<Option<Arc<tokio::net::TcpListener>>>,
    local: SocketAddr,
    closed: Signal,
}

impl Listener for TcpListener {
    fn accept(&self) -> BoxFuture<'_, std::io::Result<NetConn>> {
        Box::pin(async move {
            let Some(l) = self.l.lock().unwrap().clone() else {
                return Err(std::io::Error::other("use of closed network connection"));
            };
            tokio::select! {
                r = l.accept() => NetConn::from_tcp(r?.0),
                _ = self.closed.wait() => Err(std::io::Error::other("use of closed network connection")),
            }
        })
    }

    fn addr(&self) -> Addr {
        Addr::Tcp(discover::canon_addr(self.local))
    }

    fn close(&self) {
        self.closed.fire();
        // dropping the last reference closes the socket (an accept in flight returns at once
        // because of the signal)
        self.l.lock().unwrap().take();
    }
}

/// Go `p2p.Config`: holds Server options.
#[derive(Clone, Default)]
pub struct Config {
    /// This field must be set to a valid secp256k1 private key.
    pub private_key: Option<PrivateKey>,
    /// The maximum number of peers that can be connected. It must be greater than zero.
    pub max_peers: usize,
    /// The maximum number of peers that can be pending in the handshake phase, counted
    /// separately for inbound and outbound connections. Zero defaults to preset values.
    pub max_pending_peers: usize,
    /// The inbound/dialed connection ratio (default 3: 1/3 of the peers are dialed).
    pub dial_ratio: usize,
    /// Disables the peer discovery mechanism (manual peer addition is still possible).
    pub no_discovery: bool,
    /// Enables the experimental RLPx V5 (Topic Discovery) mechanism.
    pub discovery_v5: bool,
    /// Sets the node name of this server.
    pub name: String,
    /// Used to establish connectivity with the rest of the network.
    pub bootstrap_nodes: Vec<Node>,
    /// Used to establish connectivity with the rest of the network using the V5 discovery.
    pub bootstrap_nodes_v5: Vec<Node>,
    /// Static nodes are used as pre-configured connections which are always maintained and
    /// re-connected on disconnects.
    pub static_nodes: Vec<Node>,
    /// Trusted nodes are used as pre-configured connections which are always allowed to
    /// connect, even above the peer limit.
    pub trusted_nodes: Vec<Node>,
    /// Restricts network communication to the given IP networks.
    pub net_restrict: Option<Netlist>,
    /// The path to the database containing the previously seen live nodes in the network.
    pub node_database: String,
    /// The protocols supported by the server.
    pub protocols: Vec<Protocol>,
    /// The host:port to listen on for incoming connections. If the port is zero, the
    /// operating system will pick a port. The listener address is available through `Self`.
    pub listen_addr: String,
    /// If set, the given NAT port mapper is used to make the listening port available to the
    /// Internet.
    pub nat: Option<Arc<dyn nat::Interface>>,
    /// If set, the given dialer is used to dial outbound peer connections.
    pub dialer: Option<Arc<dyn NodeDialer>>,
    /// If true, the server will not dial any peers.
    pub no_dial: bool,
    /// If set, the server will emit PeerEvents whenever a message is sent to or received from
    /// a peer.
    pub enable_msg_events: bool,
    /// Quorum: enables the permissioned-nodes.json / disallowed-nodes.json checks.
    pub enable_node_permission: bool,
    /// Quorum: the data directory the permission files are read from.
    pub data_dir: String,

    /// Go `clock` (tests).
    pub clock: Option<Arc<dyn Clock>>,
    /// Not in Go (tests): `dialHistoryExpiration`, `None` for 35 s.
    pub dial_history_expiration: Option<Duration>,
    /// Not in Go: the largest random delay added to the expiry of a dial history entry, `None`
    /// for `dial::DIAL_HISTORY_JITTER`, zero for Go's exact redial interval. See there.
    pub dial_history_jitter: Option<Duration>,
    /// Go `newTransport` hook (tests, qlight). Defaults to RLPx.
    pub new_transport: Option<NewTransportFn>,
    /// Go `newPeerHook` (tests).
    pub new_peer_hook: Option<NewPeerHook>,
    /// Go `listenFunc` hook (tests). Defaults to TCP.
    pub listen_func: Option<ListenFn>,
}

/// Go `peerDrop`.
struct PeerDrop {
    peer: Arc<Peer>,
    err: Error,
    requested: bool,
    /// Signalled by the main loop once the peer has been removed from the peer set.
    removed: Option<oneshot::Sender<()>>,
}

type PeerMap = HashMap<ID, Arc<Peer>>;

enum RunCmd {
    AddTrusted(Node),
    RemoveTrusted(Node),
    PeerOp(Box<dyn FnOnce(&mut PeerMap) + Send>),
    /// checkpointPostHandshake: the node ID and the flags of the connection; the reply carries
    /// the flags with `TRUSTED_CONN` applied.
    PostHandshake(ID, ConnFlag, oneshot::Sender<Result<ConnFlag, Error>>),
    /// checkpointAddPeer
    AddPeer(Arc<Conn>, oneshot::Sender<Result<(), Error>>),
}

/// State that exists while the server runs (set by `start`).
pub(crate) struct Started {
    quit: Signal,
    cmd_tx: mpsc::UnboundedSender<RunCmd>,
    delpeer_tx: mpsc::UnboundedSender<PeerDrop>,
    local_node: Arc<LocalNode>,
    nodedb: Arc<DB>,
    ntab: Option<UdpV4>,
    disc_v5: Option<UdpV5>,
    discmix: Arc<FairMix>,
    dialsched: DialScheduler,
    our_handshake: ProtoHandshake,
    listener: Option<Arc<dyn Listener>>,
    clock: Arc<dyn Clock>,
    inbound_history: Mutex<ExpHeap>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    blocking_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    nat_quit: Mutex<Vec<std::sync::mpsc::Sender<()>>>,
}

struct SrvState {
    running: bool,
    started: Option<Arc<Started>>,
    listen_addr: String,
}

/// Go `Server`: manages all peer connections.
pub struct Server {
    config: Config,
    state: Mutex<SrvState>,
    peer_feed: Feed<PeerEvent>,
    check_peer_in_raft: Mutex<Option<CheckPeerInRaft>>,
    is_node_permissioned: Mutex<Option<IsNodePermissionedFn>>,
    new_transport: Mutex<Option<NewTransportFn>>,
}

/// Go `NodeInfo`: a short summary of the information known about the host.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NodeInfo {
    /// Unique node identifier (also the encryption key)
    pub id: String,
    /// Name of the node, including client type, version, OS, custom data
    pub name: String,
    /// Enode URL for adding this peer from remote peers
    pub enode: String,
    /// Ethereum Node Record
    pub enr: String,
    /// IP address of the node
    pub ip: String,
    pub ports: NodeInfoPorts,
    #[serde(rename = "listenAddr")]
    pub listen_addr: String,
    pub protocols: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct NodeInfoPorts {
    /// UDP listening port for discovery protocol
    pub discovery: i64,
    /// TCP listening port for RLPx
    pub listener: i64,
}

fn capture_err<T>(r: Result<T, std::io::Error>) -> Result<T, Error> {
    r.map_err(Error::from)
}

/// Resolves a `host:port` listen address the way Go does for `net.Listen`/`ListenUDP`. An
/// empty host means all interfaces: the dual-stack `[::]` is tried first, then `0.0.0.0`.
async fn resolve_listen_addr(addr: &str) -> std::io::Result<Vec<SocketAddr>> {
    let a = if addr.is_empty() { ":0" } else { addr };
    if let Some(port) = a.strip_prefix(':') {
        let port: u16 = port.parse().map_err(|_| std::io::Error::other(format!("invalid port {port}")))?;
        return Ok(vec![SocketAddr::from(([0u16; 8], port)), SocketAddr::from(([0, 0, 0, 0], port))]);
    }
    let all: Vec<SocketAddr> = tokio::net::lookup_host(a.to_string()).await?.collect();
    if all.is_empty() {
        return Err(std::io::Error::other("no suitable address found"));
    }
    let mut out: Vec<SocketAddr> = all.iter().filter(|s| s.is_ipv4()).copied().collect();
    out.extend(all.iter().filter(|s| s.is_ipv6()).copied());
    Ok(out)
}

async fn bind_tcp(addr: &str) -> std::io::Result<tokio::net::TcpListener> {
    let mut last = None;
    for sa in resolve_listen_addr(addr).await? {
        match tokio::net::TcpListener::bind(sa).await {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap())
}

/// Go `net.Listen("tcp", addr)`.
pub async fn listen_tcp(addr: &str) -> std::io::Result<Arc<dyn Listener>> {
    let l = bind_tcp(addr).await?;
    let local = l.local_addr().unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
    Ok(Arc::new(TcpListener { l: std::sync::Mutex::new(Some(Arc::new(l))), local, closed: Signal::new() }))
}

/// Go `sharedUDPConn`: implements a shared connection. Write sends messages to the underlying
/// connection while read returns messages that were found unprocessable and sent to the
/// unhandled channel by the primary listener.
struct SharedUdpConn {
    conn: Arc<dyn UdpConn>,
    unhandled: tokio::sync::Mutex<mpsc::Receiver<ReadPacket>>,
}

impl UdpConn for SharedUdpConn {
    fn read_from_udp<'a>(&'a self, buf: &'a mut [u8]) -> BoxFuture<'a, std::io::Result<(usize, SocketAddr)>> {
        Box::pin(async move {
            match self.unhandled.lock().await.recv().await {
                Some(packet) => {
                    let l = packet.data.len().min(buf.len());
                    buf[..l].copy_from_slice(&packet.data[..l]);
                    Ok((l, packet.addr))
                }
                None => Err(std::io::Error::other("connection was closed")),
            }
        })
    }

    fn write_to_udp<'a>(&'a self, b: &'a [u8], addr: SocketAddr) -> BoxFuture<'a, std::io::Result<usize>> {
        self.conn.write_to_udp(b, addr)
    }

    fn close(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn local_addr(&self) -> SocketAddr {
        self.conn.local_addr()
    }
}

async fn bind_udp(addr: &str) -> std::io::Result<TokioUdp> {
    let mut last = None;
    for sa in resolve_listen_addr(addr).await? {
        match TokioUdp::bind(sa).await {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap())
}

fn short_id(s: &str) -> (&str, &str) {
    (s.get(..4).unwrap_or(s), s.get(s.len().saturating_sub(4)..).unwrap_or(s))
}

impl Server {
    pub fn new(config: Config) -> Arc<Server> {
        let nt = config.new_transport.clone();
        Arc::new(Server {
            config,
            state: Mutex::new(SrvState { running: false, started: None, listen_addr: String::new() }),
            peer_feed: Feed::new(),
            check_peer_in_raft: Mutex::new(None),
            is_node_permissioned: Mutex::new(None),
            new_transport: Mutex::new(nt),
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Go `SetCheckPeerInRaft`.
    pub fn set_check_peer_in_raft(&self, f: CheckPeerInRaft) {
        *self.check_peer_in_raft.lock().unwrap() = Some(f);
    }

    /// Go `SetIsNodePermissioned`: only the first function set is kept.
    pub fn set_is_node_permissioned(&self, f: IsNodePermissionedFn) {
        let mut g = self.is_node_permissioned.lock().unwrap();
        if g.is_none() {
            *g = Some(f);
        }
    }

    /// Go `SetNewTransportFunc`.
    pub fn set_new_transport_func(&self, f: NewTransportFn) {
        *self.new_transport.lock().unwrap() = Some(f);
    }

    pub(crate) fn started(&self) -> Option<Arc<Started>> {
        self.state.lock().unwrap().started.clone()
    }

    /// Go `LocalNode`.
    pub fn local_node(&self) -> Option<Arc<LocalNode>> {
        self.started().map(|s| s.local_node.clone())
    }

    /// The listen address as updated by `start` (Go `srv.ListenAddr`).
    pub fn listen_addr(&self) -> String {
        let a = self.state.lock().unwrap().listen_addr.clone();
        if a.is_empty() {
            self.config.listen_addr.clone()
        } else {
            a
        }
    }

    /// Go `DiscV5`-less accessor for the discovery v4 table.
    pub fn discovery_v4(&self) -> Option<UdpV4> {
        self.started().and_then(|s| s.ntab.clone())
    }

    /// Go `Server.DiscV5`: the discovery v5 transport, if enabled.
    pub fn disc_v5(&self) -> Option<UdpV5> {
        self.started().and_then(|s| s.disc_v5.clone())
    }

    async fn do_peer_op<R: Send + 'static>(&self, f: impl FnOnce(&mut PeerMap) -> R + Send + 'static) -> Option<R> {
        let st = self.started()?;
        let (tx, rx) = oneshot::channel();
        let op = RunCmd::PeerOp(Box::new(move |p| {
            let _ = tx.send(f(p));
        }));
        if st.quit.is_fired() || st.cmd_tx.send(op).is_err() {
            return None;
        }
        tokio::select! {
            r = rx => r.ok(),
            _ = st.quit.wait() => None,
        }
    }

    /// Go `Peers`: returns all connected peers.
    pub async fn peers(&self) -> Vec<Arc<Peer>> {
        self.do_peer_op(|peers| peers.values().cloned().collect()).await.unwrap_or_default()
    }

    /// Go `PeerCount`: returns the number of connected peers.
    pub async fn peer_count(&self) -> usize {
        self.do_peer_op(|peers| peers.len()).await.unwrap_or(0)
    }

    /// Go `AddPeer`: adds the given node to the static node set. When there is room in the peer
    /// set, the server will connect to the node. If the connection fails for any reason, the
    /// server will attempt to reconnect the peer.
    pub async fn add_peer(&self, node: Node) {
        if let Some(st) = self.started() {
            st.dialsched.add_static(node).await;
        }
    }

    /// Go `RemovePeer`: removes a node from the static node set. It also disconnects from the
    /// given node if it is currently connected as a peer.
    ///
    /// This method blocks until all protocols have exited and the peer is removed. Do not use
    /// it in protocol implementations, call `Peer::disconnect` instead.
    pub async fn remove_peer(&self, node: &Node) {
        let Some(st) = self.started() else { return };
        // Disconnect the peer on the main loop.
        st.dialsched.remove_static(node.clone()).await;
        let id = node.id();
        let feed = self.peer_feed.clone();
        let found = self
            .do_peer_op(move |peers| {
                peers.get(&id).cloned().map(|peer| {
                    let sub = feed.subscribe();
                    (peer, sub)
                })
            })
            .await
            .flatten();
        // Wait for the peer connection to end.
        if let Some((peer, mut sub)) = found {
            peer.disconnect(DiscReason::DiscRequested).await;
            while let Some(ev) = sub.recv().await {
                if ev.peer == id && ev.type_ == PEER_EVENT_TYPE_DROP {
                    return;
                }
            }
        }
    }

    /// Go `AddTrustedPeer`: adds the given node to a reserved whitelist which allows the node
    /// to always connect, even if the slots are full.
    pub fn add_trusted_peer(&self, node: Node) {
        if let Some(st) = self.started() {
            if !st.quit.is_fired() {
                let _ = st.cmd_tx.send(RunCmd::AddTrusted(node));
            }
        }
    }

    /// Go `RemoveTrustedPeer`: removes the given node from the trusted peer set.
    pub fn remove_trusted_peer(&self, node: Node) {
        if let Some(st) = self.started() {
            if !st.quit.is_fired() {
                let _ = st.cmd_tx.send(RunCmd::RemoveTrusted(node));
            }
        }
    }

    /// Go `SubscribeEvents`: subscribes to peer events.
    pub fn subscribe_events(&self) -> Subscription<PeerEvent> {
        self.peer_feed.subscribe()
    }

    /// Go `Self`: returns the local node's endpoint information.
    pub fn self_node(&self) -> Node {
        match self.local_node() {
            Some(ln) => ln.node(),
            None => {
                let key = self.config.private_key.as_ref().expect("private key").public_key();
                new_v4(&key, Some(IpAddr::from([0, 0, 0, 0])), 0, 0)
            }
        }
    }

    /// Go `Stop`: terminates the server and all active peer connections. It blocks until all
    /// active connections have been closed.
    pub async fn stop(&self) {
        let st = {
            let mut s = self.state.lock().unwrap();
            if !s.running {
                return;
            }
            s.running = false;
            let st = s.started.clone().expect("running without state");
            if let Some(l) = &st.listener {
                // this unblocks listener Accept
                l.close();
            }
            st.quit.fire();
            st
        };
        // Go `loopWG.Wait`
        loop {
            let h = st.tasks.lock().unwrap().pop();
            match h {
                Some(h) => {
                    let _ = h.await;
                }
                None => break,
            }
        }
        // port mappings are deleted when their quit channels are dropped
        st.nat_quit.lock().unwrap().clear();
        loop {
            let h = st.blocking_tasks.lock().unwrap().pop();
            match h {
                Some(h) => {
                    let _ = h.await;
                }
                None => break,
            }
        }
    }

    /// Go `Start`: starts running the server. Servers can not be re-used after stopping.
    pub async fn start(self: &Arc<Self>) -> Result<(), Error> {
        {
            let mut s = self.state.lock().unwrap();
            if s.running {
                return Err(Error::msg("server already running"));
            }
            s.running = true;
        }
        match self.start_inner().await {
            Ok(()) => Ok(()),
            Err(e) => {
                // Go leaves `running` set on a failed start; allow the caller to retry here
                // would change observable behaviour, so keep it identical.
                Err(e)
            }
        }
    }

    async fn start_inner(self: &Arc<Self>) -> Result<(), Error> {
        let cfg = &self.config;
        let clock: Arc<dyn Clock> = cfg.clock.clone().unwrap_or_else(|| Arc::new(mclock::System));
        if cfg.no_dial && cfg.listen_addr.is_empty() {
            crate::log::warn_v("P2P server will be useless, neither dialing nor listening", &[]);
        }

        // static fields
        let Some(key) = cfg.private_key.clone() else {
            return Err(Error::msg("Server.PrivateKey must be set to a non-nil key"));
        };
        if self.new_transport.lock().unwrap().is_none() {
            let f: NewTransportFn = Arc::new(|fd, dial_dest| {
                Box::pin(async move { Arc::new(new_rlpx(fd, dial_dest)) as Arc<dyn Transport> })
            });
            *self.new_transport.lock().unwrap() = Some(f);
        }

        let quit = Signal::new();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (delpeer_tx, delpeer_rx) = mpsc::unbounded_channel();
        let mut tasks: Vec<tokio::task::JoinHandle<()>> = vec![];
        let mut blocking: Vec<tokio::task::JoinHandle<()>> = vec![];
        let mut nat_quit: Vec<std::sync::mpsc::Sender<()>> = vec![];

        // setupLocalNode
        let pubkey = key.public_key().to_uncompressed();
        let mut our_handshake = ProtoHandshake { version: BASE_PROTOCOL_VERSION, name: cfg.name.clone(), id: pubkey[1..].to_vec(), ..Default::default() };
        for p in &cfg.protocols {
            our_handshake.caps.push(Cap { name: p.name.clone(), version: p.version });
        }
        our_handshake.caps.sort();

        let db = Arc::new(DB::open(&cfg.node_database).map_err(|e| Error::msg(e.to_string()))?);
        let ln = Arc::new(LocalNode::new(db.clone(), key.clone()));
        ln.set_fallback_ip(IpAddr::from([127, 0, 0, 1]));
        // TODO(go): check conflicts
        for p in &cfg.protocols {
            for e in &p.attributes {
                ln.set(&**e);
            }
        }
        match &cfg.nat {
            None => {}
            Some(n) if n.is_ext_ip() => {
                // ExtIP doesn't block, set the IP right away.
                if let Ok(ip) = n.external_ip() {
                    ln.set_static_ip(ip);
                }
            }
            Some(n) => {
                // Ask the router about the IP. This takes a while and blocks startup, do it in
                // the background.
                let (n, ln2) = (n.clone(), ln.clone());
                blocking.push(tokio::task::spawn_blocking(move || {
                    if let Ok(ip) = n.external_ip() {
                        ln2.set_static_ip(ip);
                    }
                }));
            }
        }

        // setupListening
        let mut listener: Option<Arc<dyn Listener>> = None;
        let mut listen_addr = cfg.listen_addr.clone();
        if !cfg.listen_addr.is_empty() {
            let l: Arc<dyn Listener> = match &cfg.listen_func {
                Some(f) => f(&cfg.listen_addr).await.map_err(Error::from)?,
                None => capture_err(listen_tcp(&cfg.listen_addr).await)?,
            };
            listen_addr = l.addr().to_string();
            // Update the local node record and map the TCP listening port if NAT is configured.
            if let Addr::Tcp(tcp) = l.addr() {
                ln.set(&enr::Tcp(tcp.port()));
                if !tcp.ip().is_loopback() {
                    if let Some(n) = &cfg.nat {
                        let (tx, rx) = std::sync::mpsc::channel();
                        nat_quit.push(tx);
                        let n = n.clone();
                        let port = tcp.port();
                        blocking.push(tokio::task::spawn_blocking(move || nat::map(&*n, rx, "tcp", port, port, "ethereum p2p")));
                    }
                }
            }
            listener = Some(l);
        }

        // setupDiscovery
        let discmix = Arc::new(FairMix::new(DISCMIX_TIMEOUT));
        // Add protocol-specific discovery sources.
        let mut added: HashSet<String> = HashSet::new();
        for proto in &cfg.protocols {
            if let Some(dc) = &proto.dial_candidates {
                if !added.contains(&proto.name) {
                    discmix.add_source(dc.clone());
                    added.insert(proto.name.clone());
                }
            }
        }
        let mut ntab: Option<UdpV4> = None;
        let mut disc_v5: Option<UdpV5> = None;
        // Don't listen on UDP endpoint if DHT is disabled.
        if !cfg.no_discovery || cfg.discovery_v5 {
            // Go updates ListenAddr with the bound TCP address before this point, so UDP uses
            // the same port.
            let conn: Arc<dyn UdpConn> = Arc::new(capture_err(bind_udp(&listen_addr).await)?);
            let realaddr = UdpConn::local_addr(&*conn);
            crate::log::debug_v("UDP listener up", &[("addr", realaddr.to_string().into())]);
            if let Some(n) = &cfg.nat {
                if !realaddr.ip().is_loopback() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    nat_quit.push(tx);
                    let n = n.clone();
                    let port = realaddr.port();
                    blocking.push(tokio::task::spawn_blocking(move || nat::map(&*n, rx, "udp", port, port, "ethereum discovery")));
                }
            }
            ln.set_fallback_udp(realaddr.port());

            // Discovery V4
            let mut sconn: Option<Arc<dyn UdpConn>> = None;
            if !cfg.no_discovery {
                let mut unhandled = None;
                if cfg.discovery_v5 {
                    let (tx, rx) = tokio::sync::mpsc::channel(100);
                    unhandled = Some(tx);
                    sconn = Some(Arc::new(SharedUdpConn { conn: conn.clone(), unhandled: tokio::sync::Mutex::new(rx) }));
                }
                let dcfg = discover::Config {
                    private_key: Some(key.clone()),
                    net_restrict: cfg.net_restrict.clone(),
                    bootnodes: cfg.bootstrap_nodes.clone(),
                    unhandled,
                    ..Default::default()
                };
                let t = listen_v4(conn.clone(), ln.clone(), dcfg).map_err(Error::msg)?;
                discmix.add_source(t.random_nodes());
                ntab = Some(t);
            }

            // Discovery V5
            if cfg.discovery_v5 {
                let dcfg = discover::Config {
                    private_key: Some(key.clone()),
                    net_restrict: cfg.net_restrict.clone(),
                    bootnodes: cfg.bootstrap_nodes_v5.clone(),
                    ..Default::default()
                };
                let c5 = sconn.unwrap_or(conn.clone());
                disc_v5 = Some(discover::listen_v5(c5, ln.clone(), dcfg).map_err(Error::msg)?);
            }
        }

        // setupDialScheduler
        let weak: Weak<Server> = Arc::downgrade(self);
        let setup: DialSetupFunc = Arc::new(move |nc, flags, dest| {
            let w = weak.clone();
            Box::pin(async move {
                match w.upgrade() {
                    Some(srv) => srv.setup_conn(nc, flags, Some(dest)).await,
                    None => Err(Error::ServerStopped),
                }
            })
        });
        let dialer: Arc<dyn NodeDialer> = cfg.dialer.clone().unwrap_or_else(|| Arc::new(TcpDialer { timeout: DEFAULT_DIAL_TIMEOUT }));
        let discovery: Option<Arc<dyn NodeResolver>> = ntab.clone().map(|t| Arc::new(UdpResolver(t)) as Arc<dyn NodeResolver>);
        // Static hostname peers are resolved through DNS (node-level difference from Go,
        // KNOWN-ISSUES.md #2): wrap the discovery resolver so hostname nodes use DNS and
        // other nodes keep using discovery.
        let resolver = static_dial_resolver(&cfg.static_nodes, discovery);
        let dcfg = DialConfig {
            self_id: ln.id(),
            max_dial_peers: self.max_dialed_conns() as i64,
            max_active_dials: cfg.max_pending_peers as i64,
            net_restrict: cfg.net_restrict.clone().map(Arc::new),
            resolver,
            dialer,
            clock: Some(clock.clone()),
            rand: None,
            history_expiration: cfg.dial_history_expiration,
            history_jitter: Some(cfg.dial_history_jitter.unwrap_or(dial::DIAL_HISTORY_JITTER)),
        };
        let dialsched = DialScheduler::new(dcfg, discmix.clone(), setup);

        let st = Arc::new(Started {
            quit,
            cmd_tx,
            delpeer_tx,
            local_node: ln,
            nodedb: db,
            ntab,
            disc_v5,
            discmix,
            dialsched,
            our_handshake,
            listener: listener.clone(),
            clock,
            inbound_history: Mutex::new(ExpHeap::default()),
            tasks: Mutex::new(vec![]),
            blocking_tasks: Mutex::new(vec![]),
            nat_quit: Mutex::new(nat_quit),
        });
        {
            let mut s = self.state.lock().unwrap();
            s.started = Some(st.clone());
            s.listen_addr = listen_addr;
        }
        // The static nodes are added once the started state is published: a dial that connects
        // at once runs `setup_conn`, which needs it. Go has no such window (`SetupConn` waits for
        // the run loop on a channel); here a dial that came first failed with `ServerStopped`, the
        // connection was dropped in the middle of the handshake and the node stayed in the dial
        // history (`dialHistoryExpiration`, 35 s).
        for n in &cfg.static_nodes {
            st.dialsched.add_static(n.clone()).await;
        }
        if let Some(l) = listener {
            tasks.push(tokio::spawn(self.clone().listen_loop(st.clone(), l)));
        }
        tasks.push(tokio::spawn(self.clone().run(st.clone(), cmd_rx, delpeer_rx)));
        st.tasks.lock().unwrap().extend(tasks);
        st.blocking_tasks.lock().unwrap().extend(blocking);
        Ok(())
    }

    /// Go `maxInboundConns`.
    fn max_inbound_conns(&self) -> i64 {
        self.config.max_peers as i64 - self.max_dialed_conns() as i64
    }

    /// Go `maxDialedConns`.
    fn max_dialed_conns(&self) -> usize {
        if self.config.no_dial || self.config.max_peers == 0 {
            return 0;
        }
        let ratio = if self.config.dial_ratio == 0 { DEFAULT_DIAL_RATIO } else { self.config.dial_ratio };
        let limit = self.config.max_peers / ratio;
        if limit == 0 {
            1
        } else {
            limit
        }
    }

    /// Go `run`: the main loop of the server.
    async fn run(self: Arc<Self>, st: Arc<Started>, mut cmd_rx: mpsc::UnboundedReceiver<RunCmd>, mut delpeer_rx: mpsc::UnboundedReceiver<PeerDrop>) {
        crate::log::info_v("Started P2P networking", &[("self", (st.local_node.node().url_v4()).into())]);
        let mut peers: PeerMap = HashMap::new();
        let mut inbound_count: i64 = 0;
        // Put trusted nodes into a map to speed up checks. Trusted peers are loaded on startup
        // or added via AddTrustedPeer RPC.
        let mut trusted: HashSet<ID> = self.config.trusted_nodes.iter().map(|n| n.id()).collect();

        loop {
            tokio::select! {
                _ = st.quit.wait() => break, // The server was stopped. Run the cleanup logic.

                Some(cmd) = cmd_rx.recv() => match cmd {
                    RunCmd::AddTrusted(n) => {
                        // This is used by AddTrustedPeer to add a node to the trusted node set.
                        crate::log::trace_v("Adding trusted node", &[("node", n.to_string().into())]);
                        trusted.insert(n.id());
                        if let Some(p) = peers.get(&n.id()) {
                            p.rw.set(TRUSTED_CONN, true);
                        }
                    }
                    RunCmd::RemoveTrusted(n) => {
                        crate::log::trace_v("Removing trusted node", &[("node", n.to_string().into())]);
                        trusted.remove(&n.id());
                        if let Some(p) = peers.get(&n.id()) {
                            p.rw.set(TRUSTED_CONN, false);
                        }
                    }
                    RunCmd::PeerOp(op) => op(&mut peers), // used by Peers and PeerCount
                    RunCmd::PostHandshake(id, mut flags, reply) => {
                        // A connection has passed the encryption handshake so the remote
                        // identity is known (but hasn't been verified yet).
                        if trusted.contains(&id) {
                            // Ensure that the trusted flag is set before checking against MaxPeers.
                            flags |= TRUSTED_CONN;
                        }
                        // TODO(go): track in-progress inbound node IDs (pre-Peer) to avoid dialing them.
                        let r = self.post_handshake_checks(&peers, inbound_count, &st, id, flags).map(|_| flags);
                        let _ = reply.send(r);
                    }
                    RunCmd::AddPeer(c, reply) => {
                        // At this point the connection is past the protocol handshake. Its
                        // capabilities are known and the remote identity is verified.
                        let r = self.add_peer_checks(&peers, inbound_count, &st, &c);
                        if r.is_ok() {
                            // The handshakes are done and it passed all checks.
                            let p = self.launch_peer(&st, c.clone());
                            peers.insert(c.node.id(), p.clone());
                            crate::log::debug_v("Adding p2p peer", &[
                                ("peercount", (peers.len().to_string()).into()), ("id", crate::log::LogVal::id(&p.id())),
                                ("conn", (crate::conn::flags_string(c.flags())).into()), ("addr", (p.remote_addr().to_string()).into()), ("name", p.name().into())]);
                            st.dialsched.peer_added(&c).await;
                            if p.inbound() {
                                inbound_count += 1;
                            }
                        }
                        let _ = reply.send(r);
                    }
                },

                Some(mut pd) = delpeer_rx.recv() => {
                    // A peer disconnected.
                    let d = mclock::now().sub(pd.peer.created());
                    peers.remove(&pd.peer.id());
                    crate::log::debug_v("Removing p2p peer", &[
                        ("peercount", (peers.len().to_string()).into()), ("id", crate::log::LogVal::id(&pd.peer.id())),
                        ("duration", d.go_string().into()), ("req", pd.requested.to_string().into()), ("err", pd.err.to_string().into())]);
                    if pd.peer.inbound() {
                        inbound_count -= 1;
                    }
                    if let Some(removed) = pd.removed.take() {
                        let _ = removed.send(());
                    }
                    st.dialsched.peer_removed(&pd.peer.rw).await;
                }
            }
        }

        crate::log::trace_v("P2P networking is spinning down", &[]);

        // Terminate discovery. If there is a running lookup it will terminate soon.
        if let Some(t) = &st.ntab {
            t.close().await;
        }
        if let Some(t) = &st.disc_v5 {
            t.close().await;
        }
        // Disconnect all peers.
        for p in peers.values() {
            p.disconnect(DiscReason::DiscQuitting).await;
        }
        // Wait for peers to shut down. Pending connections and tasks are not handled here and
        // will terminate soon-ish because quit is closed.
        while !peers.is_empty() {
            match delpeer_rx.recv().await {
                Some(mut p) => {
                    crate::log::trace_v("<-delpeer (spindown)", &[]);
                    peers.remove(&p.peer.id());
                    if let Some(removed) = p.removed.take() {
                        let _ = removed.send(());
                    }
                }
                None => break,
            }
        }
        // deferred: dialsched.stop(), discmix.Close(), nodedb.Close()
        st.dialsched.stop().await;
        st.discmix.close();
        st.nodedb.close();
    }

    /// Go `postHandshakeChecks`.
    fn post_handshake_checks(&self, peers: &PeerMap, inbound_count: i64, st: &Started, id: ID, flags: ConnFlag) -> Result<(), Error> {
        let trusted = flags & TRUSTED_CONN != 0;
        let inbound = flags & INBOUND_CONN != 0;
        if !trusted && peers.len() >= self.config.max_peers {
            Err(Error::Disc(DiscReason::DiscTooManyPeers))
        } else if !trusted && inbound && inbound_count >= self.max_inbound_conns() {
            Err(Error::Disc(DiscReason::DiscTooManyPeers))
        } else if peers.contains_key(&id) {
            Err(Error::Disc(DiscReason::DiscAlreadyConnected))
        } else if id == st.local_node.id() {
            Err(Error::Disc(DiscReason::DiscSelf))
        } else {
            Ok(())
        }
    }

    /// Go `addPeerChecks`.
    fn add_peer_checks(&self, peers: &PeerMap, inbound_count: i64, st: &Started, c: &Conn) -> Result<(), Error> {
        // Drop connections with no matching protocols.
        if !self.config.protocols.is_empty() && count_matching_protocols(&self.config.protocols, &c.caps) == 0 {
            return Err(Error::Disc(DiscReason::DiscUselessPeer));
        }
        // Repeat the post-handshake checks because the peer set might have changed since those
        // checks were performed.
        self.post_handshake_checks(peers, inbound_count, st, c.node.id(), c.flags())
    }

    /// Go `listenLoop`: accepts inbound connections.
    async fn listen_loop(self: Arc<Self>, st: Arc<Started>, listener: Arc<dyn Listener>) {
        crate::log::debug_v("TCP listener up", &[("addr", (listener.addr().to_string()).into())]);

        // The slots limit accepts of new connections.
        let tokens = if self.config.max_pending_peers > 0 { self.config.max_pending_peers } else { DEFAULT_MAX_PENDING_PEERS };
        let slots = Arc::new(Semaphore::new(tokens));

        loop {
            // Wait for a free slot before accepting.
            let permit = slots.clone().acquire_owned().await.expect("semaphore closed");

            let mut last_log: Option<std::time::Instant> = None;
            let fd = loop {
                match listener.accept().await {
                    Ok(fd) => break fd,
                    Err(e) if netutil::is_temporary_error(&e) => {
                        if last_log.map(|t| t.elapsed() > std::time::Duration::from_secs(1)).unwrap_or(true) {
                            crate::log::debug_v("Temporary read error", &[("err", e.to_string().into())]);
                            last_log = Some(std::time::Instant::now());
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    Err(e) => {
                        crate::log::debug_v("Read error", &[("err", e.to_string().into())]);
                        // Wait for slots to be returned on exit. This ensures all connection
                        // tasks are down before listen_loop returns.
                        drop(permit);
                        let _ = slots.acquire_many(tokens as u32).await;
                        return;
                    }
                }
            };

            let remote_ip = match fd.remote {
                Addr::Tcp(a) => Some(a.ip()),
                Addr::Pipe => None,
            };
            if let Err(e) = self.check_inbound_conn(&st, remote_ip) {
                crate::log::debug_v("Rejected inbound connection", &[("addr", fd.remote.to_string().into()), ("err", e.into())]);
                drop(fd);
                continue;
            }
            let fd = if remote_ip.is_some() {
                let fd = crate::metrics::new_metered_conn(fd, true);
                crate::log::trace_v("Accepted connection", &[("addr", fd.remote.to_string().into())]);
                fd
            } else {
                fd
            };
            let srv = self.clone();
            tokio::spawn(async move {
                let _ = srv.setup_conn(fd, INBOUND_CONN, None).await;
                drop(permit);
            });
        }
    }

    /// Go `checkInboundConn`.
    pub(crate) fn check_inbound_conn(&self, st: &Started, remote_ip: Option<IpAddr>) -> Result<(), String> {
        let Some(remote_ip) = remote_ip else { return Ok(()) };
        // Reject connections that do not match NetRestrict.
        if let Some(nr) = &self.config.net_restrict {
            if !nr.contains(&remote_ip) {
                return Err("not whitelisted in NetRestrict".into());
            }
        }
        // Reject Internet peers that try too often.
        let now = st.clock.now();
        let mut h = st.inbound_history.lock().unwrap();
        h.expire(now, None);
        let key = remote_ip.to_string();
        if !netutil::is_lan(&remote_ip) && h.contains(&key) {
            return Err("too many attempts".into());
        }
        h.add(&key, now.add(INBOUND_THROTTLE_TIME));
        Ok(())
    }

    /// Go `SetupConn`: runs the handshakes and attempts to add the connection as a peer. It
    /// returns when the connection has been added as a peer or the handshakes have failed.
    pub async fn setup_conn(&self, nc: NetConn, flags: ConnFlag, dial_dest: Option<Node>) -> Result<(), Error> {
        let nt = self.new_transport.lock().unwrap().clone().ok_or_else(|| Error::msg("server not started"))?;
        let transport = nt(nc.stream, dial_dest.as_ref().and_then(|d| d.pubkey())).await;
        let r = self.setup_conn_inner(&transport, nc.local, nc.remote, flags, dial_dest).await;
        if let Err(e) = &r {
            transport.close(e).await;
        }
        r
    }

    async fn setup_conn_inner(&self, transport: &Arc<dyn Transport>, local: Addr, remote: Addr, flags: ConnFlag, dial_dest: Option<Node>) -> Result<(), Error> {
        // Prevent leftover pending conns from entering the handshake.
        // Go's `SetupConn` only checks `running` (set at the top of `Start`) and then waits for
        // the run loop on a channel: a dial that connects while `Start` is still wiring the
        // server up waits for it here and is not dropped.
        let wait_start = std::time::Instant::now();
        let st = loop {
            {
                let s = self.state.lock().unwrap();
                if !s.running {
                    return Err(Error::ServerStopped);
                }
                if let Some(st) = &s.started {
                    break st.clone();
                }
            }
            if wait_start.elapsed() > std::time::Duration::from_secs(30) {
                return Err(Error::ServerStopped);
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        };
        let key = self.config.private_key.as_ref().expect("private key");

        // If dialing, figure out the remote public key.
        if let Some(d) = &dial_dest {
            if d.pubkey().is_none() {
                let err = Error::msg("dial destination doesn't have a secp256k1 public key");
                crate::log::trace_v("Setting up connection failed", &[("addr", remote.to_string().into()), ("conn", (crate::conn::flags_string(flags)).into()), ("err", err.to_string().into())]);
                return Err(err);
            }
        }

        // Run the RLPx handshake.
        let remote_pubkey = match transport.do_enc_handshake(key).await {
            Ok(k) => k,
            Err(e) => {
                crate::log::trace_v("Failed RLPx handshake", &[("addr", remote.to_string().into()), ("conn", (crate::conn::flags_string(flags)).into()), ("err", e.to_string().into())]);
                return Err(e);
            }
        };

        let node = match &dial_dest {
            Some(d) => d.clone(),
            None => node_from_conn(&remote_pubkey, &remote),
        };
        let mut c = Conn::new(local, remote, Some(transport.clone()), node, flags);
        let clog = |msg: &str, extra: &[(&str, crate::log::LogVal)]| {
            let mut ctx: Vec<(&str, crate::log::LogVal)> = vec![("id", crate::log::LogVal::id(&c.node.id())), ("addr", remote.to_string().into()), ("conn", crate::conn::flags_string(c.flags()).into())];
            ctx.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
            crate::log::trace_v(msg, &ctx);
        };

        // If raft is running, check if the dialing node is in the raft cluster. A node that
        // doesn't belong to the raft cluster is not allowed to join the p2p network.
        let raft = self.check_peer_in_raft.lock().unwrap().clone();
        if let Some(check) = raft {
            if !check(&c.node) {
                let node = c.node.id().to_string();
                crate::log::trace_v("incoming connection peer is not in the raft cluster", &[("enode.id", node.clone().into())]);
                let (a, b) = short_id(&node);
                return Err(Error::Peer(PeerError::new(ERR_NOT_IN_RAFT_CLUSTER, &format!("id={a}…{b}"))));
            }
        }

        // START - QUORUM Permissioning
        let info = self.node_info();
        let (current_node, cnode_name) = (info.id.clone(), info.name.clone());
        clog(
            "Quorum permissioning",
            &[
                ("EnableNodePermission", self.config.enable_node_permission.to_string().into()),
                ("DataDir", self.config.data_dir.clone().into()),
                ("Current Node ID", current_node.clone().into()),
                ("Node Name", cnode_name.into()),
                ("Dialed Dest", dial_dest.as_ref().map(|d| d.to_string()).unwrap_or_else(|| "<nil>".to_string()).into()),
                ("Connection ID", crate::log::LogVal::id(&c.node.id())),
                ("Connection String", c.node.id().to_string().into()),
            ],
        );

        if self.config.enable_node_permission {
            clog("Node Permissioning is Enabled.", &[]);
            let mut node_id = c.node.id().to_string();
            let mut node = c.node.clone();
            let mut direction = "INCOMING";
            if let Some(d) = &dial_dest {
                node = d.clone();
                node_id = d.id().to_string();
                direction = "OUTGOING";
                crate::log::trace_v("Node Permissioning", &[("Connection Direction", direction.into())]);
            }
            let f = self.is_node_permissioned.lock().unwrap().clone();
            let allowed = match f {
                None => permission::is_node_permissioned(&node_id, &current_node, &self.config.data_dir, direction),
                Some(f) => f(&node, &node_id, &current_node, &self.config.data_dir, direction),
            };
            if !allowed {
                let (c1, c2) = short_id(&current_node);
                let (n1, n2) = short_id(&node_id);
                return Err(Error::Peer(PeerError::new(ERR_PERMISSION_DENIED, &format!("id={c1}…{c2} {direction} id={n1}…{n2}"))));
            }
        } else {
            clog("Node Permissioning is Disabled.", &[]);
        }
        // END - QUORUM Permissioning

        match self.checkpoint_post_handshake(&st, c.node.id(), c.flags()).await {
            Ok(f) => c.set(TRUSTED_CONN, f & TRUSTED_CONN != 0 || c.is(TRUSTED_CONN)),
            Err(e) => {
                clog("Rejected peer", &[("err", e.to_string().into())]);
                return Err(e);
            }
        }

        // Run the capability negotiation handshake.
        let mut phs = match transport.do_proto_handshake(&st.our_handshake).await {
            Ok(p) => p,
            Err(e) => {
                clog("Failed p2p handshake", &[("err", e.to_string().into())]);
                return Err(e);
            }
        };
        let id = c.node.id();
        if keccak256(&phs.id).0 != id.0 {
            clog("Wrong devp2p handshake identity", &[("phsid", hex::encode(&phs.id).into())]);
            return Err(Error::Disc(DiscReason::DiscUnexpectedIdentity));
        }
        // To continue support of IBFT1.0 with besu
        if phs.caps.len() == 1 && phs.caps[0].name == "istanbul" && phs.caps[0].version == 99 {
            phs.caps = vec![Cap { name: "eth".into(), version: 64 }];
        }
        c.caps = phs.caps;
        c.name = phs.name;
        let c = Arc::new(c);
        if let Err(e) = self.checkpoint_add_peer(&st, c.clone()).await {
            crate::log::trace_v("Rejected peer", &[("id", crate::log::LogVal::id(&id)), ("addr", remote.to_string().into()), ("conn", (crate::conn::flags_string(c.flags())).into()), ("err", e.to_string().into())]);
            return Err(e);
        }
        Ok(())
    }

    /// Go `checkpoint` (post-handshake stage).
    pub(crate) async fn checkpoint_post_handshake(&self, st: &Started, id: ID, flags: ConnFlag) -> Result<ConnFlag, Error> {
        let (tx, rx) = oneshot::channel();
        if st.quit.is_fired() || st.cmd_tx.send(RunCmd::PostHandshake(id, flags, tx)).is_err() {
            return Err(Error::ServerStopped);
        }
        tokio::select! {
            r = rx => r.unwrap_or(Err(Error::ServerStopped)),
            _ = st.quit.wait() => Err(Error::ServerStopped),
        }
    }

    /// Go `checkpoint` (add-peer stage).
    pub(crate) async fn checkpoint_add_peer(&self, st: &Started, c: Arc<Conn>) -> Result<(), Error> {
        let (tx, rx) = oneshot::channel();
        if st.quit.is_fired() || st.cmd_tx.send(RunCmd::AddPeer(c, tx)).is_err() {
            return Err(Error::ServerStopped);
        }
        tokio::select! {
            r = rx => r.unwrap_or(Err(Error::ServerStopped)),
            _ = st.quit.wait() => Err(Error::ServerStopped),
        }
    }

    /// Go `launchPeer`.
    fn launch_peer(self: &Arc<Self>, st: &Arc<Started>, c: Arc<Conn>) -> Arc<Peer> {
        let mut p = Peer::from_conn(c, &self.config.protocols);
        if self.config.enable_msg_events {
            // If message events are enabled, pass the peerFeed to the peer.
            p.events = Some(self.peer_feed.clone());
        }
        let p = Arc::new(p);
        tokio::spawn(self.clone().run_peer(st.clone(), p.clone()));
        p
    }

    /// Go `runPeer`: runs for each peer.
    async fn run_peer(self: Arc<Self>, st: Arc<Started>, p: Arc<Peer>) {
        if let Some(h) = &self.config.new_peer_hook {
            h(&p);
        }
        let mut ev = PeerEvent::new(PEER_EVENT_TYPE_ADD, p.id());
        ev.remote_address = p.remote_addr().to_string();
        ev.local_address = p.local_addr().to_string();
        self.peer_feed.send(ev);

        // Run the per-peer main loop.
        let (remote_requested, err) = p.run().await;

        // Announce disconnect on the main loop to update the peer set. The main loop waits for
        // existing peers to be sent on delpeer before returning, so this send does not select
        // on quit. Wait until the main loop has actually removed the peer from the set: the
        // channel is buffered here (Go's is unbuffered, where the receive happens before the
        // event is sent), so without the acknowledgement a subscriber could observe the DROP
        // event while the peer is still listed.
        let (removed_tx, removed_rx) = oneshot::channel();
        if st.delpeer_tx.send(PeerDrop { peer: p.clone(), err: err.clone(), requested: remote_requested, removed: Some(removed_tx) }).is_ok() {
            let _ = removed_rx.await;
        }

        // Broadcast peer drop to external subscribers. This needs to be after the send to
        // delpeer so subscribers have a consistent view of the peer set (i.e. peers() doesn't
        // include the peer when the event is received).
        let mut ev = PeerEvent::new(PEER_EVENT_TYPE_DROP, p.id());
        ev.error = err.to_string();
        ev.remote_address = p.remote_addr().to_string();
        ev.local_address = p.local_addr().to_string();
        self.peer_feed.send(ev);
    }

    /// Go `NodeInfo`: gathers and returns a collection of metadata known about the host.
    pub fn node_info(&self) -> NodeInfo {
        // Gather and assemble the generic node infos
        let node = self.self_node();
        let listen_addr = self.state.lock().unwrap().listen_addr.clone();
        let listen_addr = if listen_addr.is_empty() { self.config.listen_addr.clone() } else { listen_addr };
        let mut info = NodeInfo {
            name: self.config.name.clone(),
            enode: node.url_v4(),
            id: node.id().to_string(),
            ip: node.stored_ip().map(|i| i.to_string()).unwrap_or_else(|| "<nil>".into()),
            listen_addr,
            protocols: BTreeMap::new(),
            ports: NodeInfoPorts { discovery: node.udp() as i64, listener: node.tcp() as i64 },
            enr: node.to_string(),
        };
        // Gather all the running protocol infos (only once per protocol type)
        for proto in &self.config.protocols {
            if !info.protocols.contains_key(&proto.name) {
                let ni = match &proto.node_info {
                    Some(q) => q(),
                    None => serde_json::Value::String("unknown".into()),
                };
                info.protocols.insert(proto.name.clone(), ni);
            }
        }
        info
    }

    /// Go `PeersInfo`: returns an array of metadata objects describing connected peers.
    pub async fn peers_info(&self) -> Vec<PeerInfo> {
        // Gather all the generic and sub-protocol specific infos
        let mut infos: Vec<PeerInfo> = self.peers().await.iter().map(|p| p.info()).collect();
        // Sort the result array alphabetically by node identifier
        infos.sort_by(|a, b| a.id.cmp(&b.id));
        infos
    }
}

/// Go `nodeFromConn`.
fn node_from_conn(pubkey: &PublicKey, remote: &Addr) -> Node {
    let (ip, port) = match remote {
        Addr::Tcp(a) => (Some(a.ip()), a.port()),
        Addr::Pipe => (None, 0),
    };
    new_v4(pubkey, ip, port, port)
}

/// DNS lookup used by [`ServerResolver`]. Production uses the system resolver
/// (`crate::enode::lookup_ip`); tests substitute a deterministic closure.
pub(crate) type DnsLookupFn = Arc<dyn Fn(&str) -> Result<Vec<IpAddr>, String> + Send + Sync>;

/// Build the dial-scheduler resolver for a node's static node list: production wiring
/// (`parse_static` -> `cfg.static_nodes` -> `has_static_hostname` -> `ServerResolver`).
pub(crate) fn static_dial_resolver(
    static_nodes: &[Node],
    discovery: Option<Arc<dyn NodeResolver>>,
) -> Option<Arc<dyn NodeResolver>> {
    static_dial_resolver_with_lookup(
        static_nodes,
        discovery,
        Arc::new(|host| crate::enode::lookup_ip(host).map_err(|e| e.to_string())),
    )
}

/// Same wiring as [`static_dial_resolver`], with the DNS lookup injected so a test can run
/// without real DNS.
pub(crate) fn static_dial_resolver_with_lookup(
    static_nodes: &[Node],
    discovery: Option<Arc<dyn NodeResolver>>,
    lookup: DnsLookupFn,
) -> Option<Arc<dyn NodeResolver>> {
    let has_static_hostname = static_nodes.iter().any(|n| {
        let h = n.host();
        !h.is_empty() && h.parse::<std::net::IpAddr>().is_err()
    });
    if has_static_hostname {
        Some(Arc::new(ServerResolver { discovery, lookup }))
    } else {
        discovery
    }
}

struct ServerResolver {
    discovery: Option<Arc<dyn NodeResolver>>,
    lookup: DnsLookupFn,
}

impl NodeResolver for ServerResolver {
    fn resolve<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Option<Node>> {
        Box::pin(async move {
            let host = n.host();
            if !host.is_empty() && host.parse::<std::net::IpAddr>().is_err() {
                let lookup = self.lookup.clone();
                let current = n.stored_ip();
                let ips = tokio::task::spawn_blocking(move || lookup(&host)).await;
                return match ips {
                    Ok(Ok(ips)) if !ips.is_empty() => {
                        // Advance to the A record after the address that just failed, wrapping
                        // around at the end of the list, so every record of a multi-address name
                        // is tried in turn (a name with two dead addresses followed by a live
                        // one must reach the live one instead of alternating between the dead
                        // pair). If the stored address is not in the current answer, start over
                        // at the first record.
                        let ip = match current.and_then(|cur| ips.iter().position(|ip| *ip == cur)) {
                            Some(idx) => ips[(idx + 1) % ips.len()],
                            None => ips[0],
                        };
                        crate::enode::node_with_resolved_ip(n, ip)
                    }
                    _ => None,
                };
            }
            match &self.discovery {
                Some(r) => r.resolve(n).await,
                None => None,
            }
        })
    }
}

struct UdpResolver(UdpV4);

impl NodeResolver for UdpResolver {
    fn resolve<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Option<Node>> {
        Box::pin(async move { Some(self.0.resolve(n).await) })
    }
}

#[allow(dead_code)]
fn _keep(_: &dial::DialScheduler, _: &peer::PeerEventType) {}
