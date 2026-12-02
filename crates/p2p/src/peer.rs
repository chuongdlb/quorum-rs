//! Port of `p2p/peer.go`: protocol multiplexing, ping/pong and peer lifecycle.

use crate::conn::{Addr, Conn, INBOUND_CONN, STATIC_DIALED_CONN, TRUSTED_CONN};
use crate::enode::{Node, ID};
use crate::enr::Record;
use crate::event::Feed;
use crate::message::{send_items, Msg, MsgReadWriter, MsgReader, MsgWriter};
use crate::metrics;
use crate::peer_error::{DiscReason, Error, PeerError, Result, ERR_INVALID_MSG_CODE};
use crate::protocol::{Cap, Protocol};
use crate::transport::decode_disc_reason;
use crate::util::{BoxFuture, Signal};
use quorum_common::mclock::{self, AbsTime};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, Semaphore};

pub(crate) const BASE_PROTOCOL_VERSION: u64 = 5;
pub(crate) const BASE_PROTOCOL_LENGTH: u64 = 16;
pub(crate) const BASE_PROTOCOL_MAX_MSG_SIZE: u32 = 2 * 1024;

pub(crate) const SNAPPY_PROTOCOL_VERSION: u64 = 5;

/// Go `pingInterval`: the interval of ping messages (the Go default; tests of this port may
/// shorten it through [`set_ping_interval`]).
pub(crate) const PING_INTERVAL: Duration = Duration::from_secs(15);

pub(crate) const HANDSHAKE_MSG: u64 = 0x00;
pub(crate) const DISC_MSG: u64 = 0x01;
pub(crate) const PING_MSG: u64 = 0x02;
pub(crate) const PONG_MSG: u64 = 0x03;

/// Go `PeerEventType`.
pub type PeerEventType = &'static str;
pub const PEER_EVENT_TYPE_ADD: &str = "add";
pub const PEER_EVENT_TYPE_DROP: &str = "drop";
pub const PEER_EVENT_TYPE_MSG_SEND: &str = "msgsend";
pub const PEER_EVENT_TYPE_MSG_RECV: &str = "msgrecv";

fn is_zero(s: &str) -> bool {
    s.is_empty()
}

/// Go `PeerEvent`: an event emitted when peers are either added or dropped from a p2p.Server
/// or when a message is sent or received on a peer connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeerEvent {
    #[serde(rename = "type")]
    pub type_: String,
    pub peer: ID,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub error: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_code: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_size: Option<u32>,
    #[serde(default, rename = "local", skip_serializing_if = "is_zero")]
    pub local_address: String,
    #[serde(default, rename = "remote", skip_serializing_if = "is_zero")]
    pub remote_address: String,
}

impl PeerEvent {
    pub(crate) fn new(type_: &str, peer: ID) -> PeerEvent {
        PeerEvent {
            type_: type_.to_string(),
            peer,
            error: String::new(),
            protocol: String::new(),
            msg_code: None,
            msg_size: None,
            local_address: String::new(),
            remote_address: String::new(),
        }
    }
}

/// A bounded(1) channel carrying `()`, used for Quorum's `EthPeerRegistered` and
/// `EthPeerDisconnected` notifications.
pub struct Notify1 {
    tx: mpsc::Sender<()>,
    rx: tokio::sync::Mutex<mpsc::Receiver<()>>,
}

impl Notify1 {
    fn new() -> Notify1 {
        let (tx, rx) = mpsc::channel(1);
        Notify1 { tx, rx: tokio::sync::Mutex::new(rx) }
    }

    /// `ch <- struct{}{}` (blocks while full).
    pub async fn send(&self) {
        let _ = self.tx.send(()).await;
    }

    /// `select { case ch <- struct{}{}: default: }`.
    pub fn try_send(&self) -> bool {
        self.tx.try_send(()).is_ok()
    }

    /// `<-ch`.
    pub async fn recv(&self) {
        let _ = self.rx.lock().await.recv().await;
    }
}

/// Go `Peer`: represents a connected remote node.
pub struct Peer {
    pub(crate) rw: Arc<Conn>,
    caps: Vec<Cap>,
    pub(crate) running: HashMap<String, Arc<ProtoRW>>,
    created: AbsTime,

    proto_err_tx: mpsc::UnboundedSender<Error>,
    proto_err_rx: Mutex<Option<mpsc::UnboundedReceiver<Error>>>,
    closed: Signal,
    disc_tx: mpsc::Sender<DiscReason>,
    disc_rx: Mutex<Option<mpsc::Receiver<DiscReason>>>,

    pub(crate) events: Option<Feed<PeerEvent>>,

    test_pipe: Option<Arc<crate::message::MsgPipeRW>>, // for testing
    /// Quorum: signalled by the eth handler when the peer was registered.
    pub eth_peer_registered: Notify1,
    /// Quorum: signalled when the peer was disconnected before registration.
    pub eth_peer_disconnected: Notify1,
}

/// Go `NewPeer`: returns a peer for testing purposes.
pub fn new_peer(id: ID, name: &str, caps: Vec<Cap>) -> Arc<Peer> {
    let mut record = Record::default();
    let node = crate::enode::sign_null(&mut record, id);
    let mut conn = Conn::new(Addr::Pipe, Addr::Pipe, None, node, 0);
    conn.caps = caps;
    conn.name = name.to_string();
    let peer = Peer::from_conn(Arc::new(conn), &[]);
    peer.closed.fire(); // ensures Disconnect doesn't block
    Arc::new(peer)
}

/// Like [`new_peer`] for an existing node (e.g. one that has a public key, which `new_peer`'s
/// null-signed node does not). Not in Go, where tests build such peers through a full server.
pub fn new_peer_with_node(node: crate::enode::Node, name: &str, caps: Vec<Cap>) -> Arc<Peer> {
    let mut conn = Conn::new(Addr::Pipe, Addr::Pipe, None, node, 0);
    conn.caps = caps;
    conn.name = name.to_string();
    let peer = Peer::from_conn(Arc::new(conn), &[]);
    peer.closed.fire(); // ensures Disconnect doesn't block
    Arc::new(peer)
}

/// Go `NewPeerPipe`: returns a peer for testing purposes. The message pipe given as the last
/// parameter is closed when Disconnect is called on the peer.
pub fn new_peer_pipe(id: ID, name: &str, caps: Vec<Cap>, pipe: Arc<crate::message::MsgPipeRW>) -> Arc<Peer> {
    let mut record = Record::default();
    let node = crate::enode::sign_null(&mut record, id);
    let mut conn = Conn::new(Addr::Pipe, Addr::Pipe, None, node, 0);
    conn.caps = caps;
    conn.name = name.to_string();
    let mut peer = Peer::from_conn(Arc::new(conn), &[]);
    peer.closed.fire();
    peer.test_pipe = Some(pipe);
    Arc::new(peer)
}

impl Peer {
    /// Go `newPeer`.
    pub(crate) fn from_conn(conn: Arc<Conn>, protocols: &[Protocol]) -> Peer {
        let mut caps = conn.caps.clone();
        let protomap = match_protocols(protocols, &mut caps, Some(conn.clone() as Arc<dyn MsgWriter>));
        let (proto_err_tx, proto_err_rx) = mpsc::unbounded_channel();
        let (disc_tx, disc_rx) = mpsc::channel(1);
        Peer {
            rw: conn,
            caps,
            running: protomap.into_iter().map(|(k, v)| (k, Arc::new(v))).collect(),
            created: mclock::now(),
            proto_err_tx,
            proto_err_rx: Mutex::new(Some(proto_err_rx)),
            closed: Signal::new(),
            disc_tx,
            disc_rx: Mutex::new(Some(disc_rx)),
            events: None,
            test_pipe: None,
            eth_peer_registered: Notify1::new(),
            eth_peer_disconnected: Notify1::new(),
        }
    }

    /// Go `ID`: the node's public key.
    pub fn id(&self) -> ID {
        self.rw.node.id()
    }

    /// Go `Node`: the peer's node descriptor.
    pub fn node(&self) -> &Node {
        &self.rw.node
    }

    /// Go `Name`: the node name that the remote node advertised (truncated to 20 bytes).
    pub fn name(&self) -> String {
        let s = &self.rw.name;
        if s.len() > 20 {
            return format!("{}...", String::from_utf8_lossy(&s.as_bytes()[..20]));
        }
        s.clone()
    }

    /// Go `Fullname`.
    pub fn fullname(&self) -> &str {
        &self.rw.name
    }

    /// Go `Caps`: the capabilities (supported subprotocols) of the remote peer.
    pub fn caps(&self) -> Vec<Cap> {
        self.caps.clone()
    }

    /// Go `RunningCap`: returns true if the peer is actively connected using any of the
    /// enumerated versions of a specific protocol.
    pub fn running_cap(&self, protocol: &str, versions: &[u64]) -> bool {
        if let Some(proto) = self.running.get(protocol) {
            return versions.iter().any(|v| proto.protocol.version == *v);
        }
        false
    }

    /// Go `RemoteAddr`.
    pub fn remote_addr(&self) -> Addr {
        self.rw.remote_addr
    }

    /// Go `LocalAddr`.
    pub fn local_addr(&self) -> Addr {
        self.rw.local_addr
    }

    /// Go `Disconnect`: terminates the peer connection with the given reason. It returns
    /// immediately and does not wait until the connection is closed.
    pub async fn disconnect(&self, reason: DiscReason) {
        if let Some(p) = &self.test_pipe {
            p.close();
        }
        tokio::select! {
            _ = self.disc_tx.send(reason) => {}
            _ = self.closed.wait() => {}
        }
        // if a quorum eth service subprotocol is waiting on EthPeerRegistered, notify the
        // peer that it was not registered.
        self.eth_peer_disconnected.try_send();
    }

    /// Go `Inbound`: returns true if the peer is an inbound connection.
    pub fn inbound(&self) -> bool {
        self.rw.is(INBOUND_CONN)
    }

    /// Go `Peer.String`.
    pub fn to_peer_string(&self) -> String {
        let id = self.id();
        format!("Peer {} {}", hex::encode(&id.0[..8]), self.remote_addr())
    }

    /// Go `Peer.run`: runs the peer until it terminates. Returns whether the remote side
    /// requested the disconnect and the error that ended the peer.
    pub(crate) async fn run(self: &Arc<Peer>) -> (bool, Error) {
        let (write_start_tx, mut write_err_rx) = {
            let (tx, rx) = mpsc::unbounded_channel::<Result<()>>();
            (tx, rx)
        };
        let write_start = Arc::new(Semaphore::new(0));
        let mut proto_err_rx = self.proto_err_rx.lock().unwrap().take().expect("peer already run");
        let mut disc_rx = self.disc_rx.lock().unwrap().take().expect("peer already run");
        let (read_err_tx, mut read_err_rx) = mpsc::channel::<Error>(1);

        let mut handles = Vec::new();
        {
            let p = self.clone();
            handles.push(tokio::spawn(async move { p.read_loop(read_err_tx).await }));
            let p = self.clone();
            handles.push(tokio::spawn(async move { p.ping_loop().await }));
        }

        write_start.add_permits(1);
        self.start_protocols(&write_start, &write_start_tx, &mut handles);

        let mut remote_requested = false;
        let reason;
        let err;
        loop {
            tokio::select! {
                Some(r) = write_err_rx.recv() => {
                    if let Err(e) = r {
                        err = e;
                        reason = DiscReason::DiscNetworkError;
                        break;
                    }
                    write_start.add_permits(1);
                }
                Some(e) = read_err_rx.recv() => {
                    if let Error::Disc(r) = &e {
                        remote_requested = true;
                        reason = *r;
                    } else {
                        reason = DiscReason::DiscNetworkError;
                    }
                    err = e;
                    break;
                }
                Some(e) = proto_err_rx.recv() => {
                    reason = e.disc_reason();
                    err = e;
                    break;
                }
                Some(d) = disc_rx.recv() => {
                    reason = d;
                    err = Error::Disc(d);
                    break;
                }
            }
        }
        self.close_and_wait(reason, handles).await;
        (remote_requested, err)
    }

    async fn close_and_wait(&self, reason: DiscReason, handles: Vec<tokio::task::JoinHandle<()>>) {
        self.closed.fire();
        self.rw.close_reason(reason).await;
        for h in handles {
            let _ = h.await;
        }
    }

    async fn ping_loop(self: Arc<Peer>) {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(PING_INTERVAL) => {
                    if let Err(e) = send_items(&*self.rw, PING_MSG, &[]).await {
                        let _ = self.proto_err_tx.send(e);
                        return;
                    }
                }
                _ = self.closed.wait() => return,
            }
        }
    }

    async fn read_loop(self: Arc<Peer>, errc: mpsc::Sender<Error>) {
        loop {
            let r = tokio::select! {
                r = self.rw.read_msg() => r,
                _ = self.closed.wait() => return,
            };
            let mut msg = match r {
                Ok(m) => m,
                Err(e) => {
                    let _ = errc.send(e).await;
                    return;
                }
            };
            msg.received_at = Some(std::time::Instant::now());
            if let Err(e) = self.handle(msg).await {
                let _ = errc.send(e).await;
                return;
            }
        }
    }

    async fn handle(self: &Arc<Peer>, msg: Msg) -> Result<()> {
        if msg.code == PING_MSG {
            let _ = msg.discard();
            let rw = self.rw.clone();
            tokio::spawn(async move {
                let _ = send_items(&*rw, PONG_MSG, &[]).await;
            });
        } else if msg.code == DISC_MSG {
            // This is the last message. We don't need to discard or check errors because, the
            // connection will be closed after this point.
            return Err(Error::Disc(decode_disc_reason(&msg.payload)));
        } else if msg.code < BASE_PROTOCOL_LENGTH {
            // ignore other base protocol messages
            return msg.discard();
        } else {
            // it's a subprotocol message
            let proto = match self.get_proto(msg.code) {
                Ok(p) => p,
                Err(_) => return Err(Error::Msg(format!("msg code out of range: {}", msg.code))),
            };
            if metrics::enabled() {
                let m = format!("{}/{}/{}/{:#04x}", metrics::INGRESS_METER_NAME, proto.protocol.name, proto.protocol.version, msg.code - proto.offset);
                metrics::meter(&m).mark(msg.meter_size as i64);
                metrics::meter(&format!("{m}/packets")).mark(1);
            }
            tokio::select! {
                r = proto.in_tx.send(msg) => {
                    if r.is_err() { return Err(Error::Eof); }
                }
                _ = self.closed.wait() => return Err(Error::Eof),
            }
        }
        Ok(())
    }

    fn start_protocols(
        self: &Arc<Peer>,
        write_start: &Arc<Semaphore>,
        write_err: &mpsc::UnboundedSender<Result<()>>,
        handles: &mut Vec<tokio::task::JoinHandle<()>>,
    ) {
        for proto in self.running.values() {
            let _ = proto.links.set(Links { closed: self.closed.clone(), wstart: write_start.clone(), werr: write_err.clone() });
            let mut rw: Arc<dyn MsgReadWriter> = proto.clone();
            if let Some(feed) = &self.events {
                let info = self.info();
                rw = Arc::new(MsgEventer {
                    rw,
                    feed: feed.clone(),
                    peer_id: self.id(),
                    protocol: proto.protocol.name.clone(),
                    remote_address: info.network.remote_address.clone(),
                    local_address: info.network.local_address.clone(),
                });
            }
            crate::log::trace_v(&format!("Starting protocol {}/{}", proto.protocol.name, proto.protocol.version), &[]);
            let p = self.clone();
            let proto = proto.clone();
            handles.push(tokio::spawn(async move {
                let res = (proto.protocol.run)(p.clone(), rw).await;
                let err = match res {
                    Ok(()) => {
                        crate::log::trace_v(&format!("Protocol {}/{} returned", proto.protocol.name, proto.protocol.version), &[]);
                        Error::ProtocolReturned
                    }
                    Err(e) => {
                        if !e.is_eof() {
                            crate::log::trace_v(&format!("Protocol {}/{} failed: {}", proto.protocol.name, proto.protocol.version, e), &[]);
                        }
                        e
                    }
                };
                let _ = p.proto_err_tx.send(err);
            }));
        }
    }

    /// Go `getProto`.
    fn get_proto(&self, code: u64) -> Result<Arc<ProtoRW>> {
        for proto in self.running.values() {
            if code >= proto.offset && code < proto.offset + proto.protocol.length {
                return Ok(proto.clone());
            }
        }
        Err(Error::Peer(PeerError::new(ERR_INVALID_MSG_CODE, &code.to_string())))
    }

    /// Go `Info`: gathers metadata about the peer.
    pub fn info(&self) -> PeerInfo {
        let mut info = PeerInfo {
            enr: String::new(),
            enode: self.node().url_v4(),
            id: self.id().to_string(),
            name: self.fullname().to_string(),
            caps: self.caps.iter().map(|c| c.to_string()).collect(),
            network: PeerInfoNetwork {
                local_address: self.local_addr().to_string(),
                remote_address: self.remote_addr().to_string(),
                inbound: self.rw.is(INBOUND_CONN),
                trusted: self.rw.is(TRUSTED_CONN),
                static_: self.rw.is(STATIC_DIALED_CONN),
            },
            protocols: BTreeMap::new(),
        };
        if self.node().seq() > 0 {
            info.enr = self.node().to_string();
        }
        for proto in self.running.values() {
            let proto_info = match &proto.protocol.peer_info {
                Some(query) => match query(self.id()) {
                    Some(m) => m,
                    None => serde_json::Value::String("handshake".into()),
                },
                None => serde_json::Value::String("unknown".into()),
            };
            info.protocols.insert(proto.protocol.name.clone(), proto_info);
        }
        info
    }

    pub fn created(&self) -> AbsTime {
        self.created
    }
}

/// Go `PeerInfo`: represents a short summary of the information known about a connected peer.
/// Other protocols may extend it with custom metadata fields.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PeerInfo {
    /// Ethereum Node Record
    #[serde(default, skip_serializing_if = "is_zero")]
    pub enr: String,
    /// Node URL
    pub enode: String,
    /// Unique node identifier
    pub id: String,
    /// Name of the node, including client type, version, OS, custom data
    pub name: String,
    /// Protocols advertised by this peer
    #[serde(deserialize_with = "null_default")]
    pub caps: Vec<String>,
    pub network: PeerInfoNetwork,
    /// Sub-protocol specific metadata fields
    pub protocols: BTreeMap<String, serde_json::Value>,
}

fn null_default<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> std::result::Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PeerInfoNetwork {
    /// Local endpoint of the TCP data connection
    #[serde(rename = "localAddress")]
    pub local_address: String,
    /// Remote endpoint of the TCP data connection
    #[serde(rename = "remoteAddress")]
    pub remote_address: String,
    pub inbound: bool,
    pub trusted: bool,
    #[serde(rename = "static")]
    pub static_: bool,
}

/// Go `countMatchingProtocols`.
pub fn count_matching_protocols(protocols: &[Protocol], caps: &[Cap]) -> usize {
    let mut n = 0;
    for cap in caps {
        for proto in protocols {
            if proto.name == cap.name && proto.version == cap.version {
                n += 1;
            }
        }
    }
    n
}

/// Go `matchProtocols`: creates structures for matching named subprotocols. Sorts `caps`.
pub(crate) fn match_protocols(protocols: &[Protocol], caps: &mut [Cap], rw: Option<Arc<dyn MsgWriter>>) -> HashMap<String, ProtoRW> {
    caps.sort();
    let mut offset = BASE_PROTOCOL_LENGTH;
    let mut result: HashMap<String, ProtoRW> = HashMap::new();
    'outer: for cap in caps.iter() {
        for proto in protocols {
            if proto.name == cap.name && proto.version == cap.version {
                // If an old protocol version matched, revert it
                if let Some(old) = result.get(&cap.name) {
                    offset -= old.protocol.length;
                }
                // Assign the new match
                result.insert(cap.name.clone(), ProtoRW::new(proto.clone(), offset, rw.clone()));
                offset += proto.length;
                continue 'outer;
            }
        }
    }
    result
}

pub(crate) struct Links {
    closed: Signal,
    wstart: Arc<Semaphore>,
    werr: mpsc::UnboundedSender<Result<()>>,
}

/// Go `protoRW`: a message reader/writer for a single subprotocol, with the message codes
/// offset into the shared code space.
pub struct ProtoRW {
    pub(crate) protocol: Protocol,
    in_tx: mpsc::Sender<Msg>,
    in_rx: tokio::sync::Mutex<mpsc::Receiver<Msg>>,
    links: OnceLock<Links>,
    pub(crate) offset: u64,
    w: Option<Arc<dyn MsgWriter>>,
}

impl ProtoRW {
    fn new(protocol: Protocol, offset: u64, w: Option<Arc<dyn MsgWriter>>) -> ProtoRW {
        let (in_tx, in_rx) = mpsc::channel(1);
        ProtoRW { protocol, in_tx, in_rx: tokio::sync::Mutex::new(in_rx), links: OnceLock::new(), offset, w }
    }
}

impl MsgWriter for ProtoRW {
    fn write_msg(&self, mut msg: Msg) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if msg.code >= self.protocol.length {
                return Err(Error::Peer(PeerError::new(ERR_INVALID_MSG_CODE, "not handled")));
            }
            msg.meter_cap = self.protocol.cap();
            msg.meter_code = msg.code;
            msg.code += self.offset;

            let links = self.links.get().expect("protocol not started");
            tokio::select! {
                permit = links.wstart.acquire() => {
                    // The permit is returned by the peer's run loop after a successful write.
                    permit.expect("semaphore closed").forget();
                    let w = self.w.as_ref().expect("no writer");
                    let r = w.write_msg(msg).await;
                    let _ = links.werr.send(r.clone());
                    r
                }
                _ = links.closed.wait() => Err(Error::ShuttingDown),
            }
        })
    }
}

impl MsgReader for ProtoRW {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        Box::pin(async move {
            let links = self.links.get().expect("protocol not started");
            let mut rx = self.in_rx.lock().await;
            tokio::select! {
                m = rx.recv() => match m {
                    Some(mut msg) => { msg.code -= self.offset; Ok(msg) }
                    None => Err(Error::Eof),
                },
                _ = links.closed.wait() => Err(Error::Eof),
            }
        })
    }
}

/// Go `msgEventer`: wraps a MsgReadWriter and sends events whenever a message is sent or
/// received.
pub(crate) struct MsgEventer {
    rw: Arc<dyn MsgReadWriter>,
    feed: Feed<PeerEvent>,
    peer_id: ID,
    protocol: String,
    local_address: String,
    remote_address: String,
}

impl MsgEventer {
    fn event(&self, type_: &str, msg: &Msg) -> PeerEvent {
        PeerEvent {
            type_: type_.to_string(),
            peer: self.peer_id,
            error: String::new(),
            protocol: self.protocol.clone(),
            msg_code: Some(msg.code),
            msg_size: Some(msg.size),
            local_address: self.local_address.clone(),
            remote_address: self.remote_address.clone(),
        }
    }
}

impl MsgReader for MsgEventer {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        Box::pin(async move {
            let msg = self.rw.read_msg().await?;
            self.feed.send(self.event(PEER_EVENT_TYPE_MSG_RECV, &msg));
            Ok(msg)
        })
    }
}

impl MsgWriter for MsgEventer {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let ev = self.event(PEER_EVENT_TYPE_MSG_SEND, &msg);
            self.rw.write_msg(msg).await?;
            self.feed.send(ev);
            Ok(())
        })
    }
}
