//! A port of the Consensys etcd `rafthttp` package (the transport GoQuorum raft uses between
//! nodes), wire compatible with the Go implementation: the pipeline (`POST /raft`), the two
//! streams (`GET /raft/stream/{msgapp,message}/<from>`), the snapshot endpoint and probing.
//!
//! Threads replace goroutines and `std::net` replaces `net/http`: see `http.rs`.
//! Differences from Go that do not change the wire protocol:
//! * the HTTP prober (`/raft/probing` GET client, two per peer as in etcd) logs only the health
//!   (a failed probe after 5 s, then every 30 s); the clock difference and the RTT metric are
//!   not tracked;
//! * `SendSnapshot` (the v3 database snapshot sender and receiver) is not implemented: GoQuorum
//!   sets no `Snapshotter` and sends `MsgSnap` through the pipeline like any message, so Go
//!   would also fail on `/raft/snapshot` (nil snapshotter);
//! * no TLS, no leader/server statistics, no prometheus metrics.

pub mod codec;
pub mod http;

use self::codec::{
    is_link_heartbeat_message, link_heartbeat_message, Decoder, Encoder, MessageDecoder, MessageEncoder, MsgAppV2Decoder,
    MsgAppV2Encoder,
};
use self::http::{ChunkedReader, ChunkedWriter, Headers};
use crate::pb::{Message, MessageType};
use crate::raft::SnapshotStatus;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

pub const VERSION: &str = "3.3.13";
pub const MIN_CLUSTER_VERSION: &str = "3.0.0";
pub const CONN_READ_TIMEOUT: Duration = Duration::from_secs(5);
pub const CONN_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
pub const STREAM_BUF_SIZE: usize = 4096;
pub const RECV_BUF_SIZE: usize = 4096;
pub const MAX_PENDING_PROPOSALS: usize = 4096;
pub const CONN_PER_PIPELINE: usize = 4;
pub const PIPELINE_BUF_SIZE: usize = 64;
const DIAL_RETRY: Duration = Duration::from_millis(100);
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);

pub const RAFT_PREFIX: &str = "/raft";
pub const PROBING_PREFIX: &str = "/raft/probing";
pub const RAFT_STREAM_PREFIX: &str = "/raft/stream";
pub const RAFT_SNAPSHOT_PREFIX: &str = "/raft/snapshot";

const ERR_INCOMPATIBLE_VERSION: &str = "incompatible version";
const ERR_CLUSTER_ID_MISMATCH: &str = "cluster ID mismatch";

/// The upcalls of the transport into the raft node (`rafthttp.Raft`).
pub trait RaftHandler: Send + Sync + 'static {
    fn process(&self, m: Message) -> Result<(), String>;
    fn is_id_removed(&self, id: u64) -> bool;
    fn report_unreachable(&self, id: u64);
    fn report_snapshot(&self, id: u64, status: SnapshotStatus);
}

/// Critical errors reported through `Transport::error_chan` (`ErrorC`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// "the member has been permanently removed from the cluster"
    MemberRemoved,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StreamType {
    Message,
    MsgAppV2,
}

impl StreamType {
    pub fn endpoint(self) -> &'static str {
        match self {
            StreamType::MsgAppV2 => "/raft/stream/msgapp",
            StreamType::Message => "/raft/stream/message",
        }
    }
    fn label(self) -> &'static str {
        match self {
            StreamType::MsgAppV2 => "stream MsgApp v2",
            StreamType::Message => "stream Message",
        }
    }
}

fn id_str(id: u64) -> String {
    format!("{:x}", id)
}

/// major, minor of a semver string
fn parse_mm(v: &str) -> Option<(u64, u64)> {
    let mut it = v.split(['.', '-', '+']);
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    Some((major, minor))
}

fn server_version(h: &Headers) -> Option<(u64, u64)> {
    let v = h.get("X-Server-Version");
    parse_mm(if v.is_empty() { "2.0.0" } else { v })
}

fn min_cluster_version(h: &Headers) -> Option<(u64, u64)> {
    let v = h.get("X-Min-Cluster-Version");
    parse_mm(if v.is_empty() { "2.0.0" } else { v })
}

/// `checkClusterCompatibilityFromHeader`
fn check_cluster_compat(h: &Headers, cid: u64) -> Result<(), &'static str> {
    let local_server = parse_mm(VERSION).unwrap();
    let local_min = parse_mm(MIN_CLUSTER_VERSION).unwrap();
    let (server, min_cluster) = match (server_version(h), min_cluster_version(h)) {
        (Some(s), Some(m)) => (s, m),
        _ => return Err(ERR_INCOMPATIBLE_VERSION),
    };
    if server < local_min {
        log::error!("request version incompatibility (remote version is too low: remote[{}]={}.{})", h.get("X-Server-From"), server.0, server.1);
        return Err(ERR_INCOMPATIBLE_VERSION);
    }
    if min_cluster > local_server {
        log::error!("request version incompatibility (local version is too low)");
        return Err(ERR_INCOMPATIBLE_VERSION);
    }
    if h.get("X-Etcd-Cluster-ID") != id_str(cid) {
        log::error!("request cluster ID mismatch (got {} want {})", h.get("X-Etcd-Cluster-ID"), id_str(cid));
        return Err(ERR_CLUSTER_ID_MISMATCH);
    }
    Ok(())
}

fn check_stream_support(v: (u64, u64), t: StreamType) -> bool {
    // supportedStream: 2.0 has none, 2.1 - 3.3 both
    let _ = t;
    v >= (2, 1) && v <= (3, 3)
}

// ---------------------------------------------------------------------------------------------
// status and url picker

#[derive(Default)]
pub struct PeerStatus {
    inner: Mutex<(bool, Option<SystemTime>)>,
}

impl PeerStatus {
    fn activate(&self, id: u64) {
        let mut g = self.inner.lock().unwrap();
        if !g.0 {
            log::info!("peer {} became active", id_str(id));
            *g = (true, Some(SystemTime::now()));
        }
    }
    fn deactivate(&self, id: u64, source: &str, action: &str, reason: &str) {
        let mut g = self.inner.lock().unwrap();
        let msg = format!("failed to {} {} on {} ({})", action, id_str(id), source, reason);
        if g.0 {
            log::error!("{}", msg);
            log::info!("peer {} became inactive (message send to peer failed)", id_str(id));
            *g = (false, None);
        } else {
            log::debug!("{}", msg);
        }
    }
    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap().0
    }
    pub fn active_since(&self) -> Option<SystemTime> {
        self.inner.lock().unwrap().1
    }
}

struct UrlPicker {
    inner: Mutex<(Vec<String>, usize)>,
}

impl UrlPicker {
    fn new(urls: Vec<String>) -> UrlPicker {
        UrlPicker { inner: Mutex::new((urls, 0)) }
    }
    fn update(&self, urls: Vec<String>) {
        *self.inner.lock().unwrap() = (urls, 0);
    }
    fn all(&self) -> Vec<String> {
        self.inner.lock().unwrap().0.clone()
    }
    fn pick(&self) -> String {
        let g = self.inner.lock().unwrap();
        g.0[g.1].clone()
    }
    fn unreachable(&self, u: &str) {
        let mut g = self.inner.lock().unwrap();
        if g.0[g.1] == u {
            g.1 = (g.1 + 1) % g.0.len();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// transport

struct Maps {
    peers: Option<HashMap<u64, Arc<Peer>>>,
    remotes: Option<HashMap<u64, Arc<Remote>>>,
}

pub struct TransportInner {
    pub id: u64,
    pub cluster_id: u64,
    urls: Mutex<Vec<String>>,
    raft: Arc<dyn RaftHandler>,
    error_tx: Mutex<Option<SyncSender<TransportError>>>,
    maps: Mutex<Maps>,
    stopped: AtomicBool,
}

#[derive(Clone)]
pub struct Transport {
    inner: Arc<TransportInner>,
}

impl Transport {
    /// `Transport{ID, ClusterID, Raft}` followed by `Start()`.
    pub fn new(id: u64, cluster_id: u64, raft: Arc<dyn RaftHandler>) -> Transport {
        Transport {
            inner: Arc::new(TransportInner {
                id,
                cluster_id,
                urls: Mutex::new(Vec::new()),
                raft,
                error_tx: Mutex::new(None),
                maps: Mutex::new(Maps { peers: Some(HashMap::new()), remotes: Some(HashMap::new()) }),
                stopped: AtomicBool::new(false),
            }),
        }
    }

    /// `ErrorC`: critical errors (a peer told us we were removed). Buffered one deep;
    /// reporting never blocks.
    pub fn error_chan(&self) -> Receiver<TransportError> {
        let (tx, rx) = sync_channel(1);
        *self.inner.error_tx.lock().unwrap() = Some(tx);
        rx
    }

    /// `Transport.URLs`: the local peer URLs advertised in `X-PeerURLs`.
    pub fn set_urls(&self, urls: Vec<String>) {
        *self.inner.urls.lock().unwrap() = urls;
    }

    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// `Send`
    pub fn send(&self, msgs: &[Message]) {
        for m in msgs {
            if m.to == 0 {
                continue;
            }
            let (p, g) = {
                let maps = self.inner.maps.lock().unwrap();
                (
                    maps.peers.as_ref().and_then(|p| p.get(&m.to).cloned()),
                    maps.remotes.as_ref().and_then(|r| r.get(&m.to).cloned()),
                )
            };
            if let Some(p) = p {
                p.send(m.clone());
            } else if let Some(g) = g {
                g.send(m.clone());
            } else {
                log::debug!("ignored message {} (sent to unknown peer {})", m.typ, id_str(m.to));
            }
        }
    }

    /// `AddRemote`: a remote only has a pipeline; it lets a newcomer receive a snapshot.
    pub fn add_remote(&self, id: u64, urls: &[String]) {
        add_remote(&self.inner, id, urls)
    }

    /// `AddPeer`
    pub fn add_peer(&self, id: u64, urls: &[String]) {
        let urls = match valid_urls(urls) {
            Some(u) => u,
            None => {
                log::error!("add_peer {}: invalid urls {:?}", id_str(id), urls);
                return;
            }
        };
        let mut maps = self.inner.maps.lock().unwrap();
        let peers = match maps.peers.as_mut() {
            Some(p) => p,
            None => panic!("transport stopped"),
        };
        if peers.contains_key(&id) {
            return;
        }
        let p = Peer::start(self.inner.clone(), urls, id);
        peers.insert(id, p);
        log::info!("added peer {}", id_str(id));
    }

    /// `RemovePeer`
    pub fn remove_peer(&self, id: u64) {
        let p = {
            let mut maps = self.inner.maps.lock().unwrap();
            match maps.peers.as_mut().and_then(|m| m.remove(&id)) {
                Some(p) => p,
                None => panic!("unexpected removal of unknown peer '{}'", id),
            }
        };
        p.stop();
        log::info!("removed peer {}", id_str(id));
    }

    pub fn remove_all_peers(&self) {
        let ps: Vec<Arc<Peer>> = {
            let mut maps = self.inner.maps.lock().unwrap();
            maps.peers.as_mut().map(|m| m.drain().map(|(_, p)| p).collect()).unwrap_or_default()
        };
        for p in ps {
            p.stop();
        }
    }

    /// `UpdatePeer`
    pub fn update_peer(&self, id: u64, urls: &[String]) {
        let urls = match valid_urls(urls) {
            Some(u) => u,
            None => return,
        };
        let p = self.inner.maps.lock().unwrap().peers.as_ref().and_then(|m| m.get(&id).cloned());
        if let Some(p) = p {
            p.picker.update(urls);
            log::info!("updated peer {}", id_str(id));
        }
    }

    pub fn has_peer(&self, id: u64) -> bool {
        self.inner.maps.lock().unwrap().peers.as_ref().map_or(false, |m| m.contains_key(&id))
    }

    /// `ActiveSince`
    pub fn active_since(&self, id: u64) -> Option<SystemTime> {
        self.inner.maps.lock().unwrap().peers.as_ref().and_then(|m| m.get(&id)).and_then(|p| p.status.active_since())
    }

    /// `ActivePeers`
    pub fn active_peers(&self) -> usize {
        self.inner.maps.lock().unwrap().peers.as_ref().map_or(0, |m| m.values().filter(|p| p.status.active_since().is_some()).count())
    }

    /// `CutPeer` / `MendPeer` (test helpers of the Go transport)
    pub fn cut_peer(&self, id: u64) {
        if let Some(p) = self.inner.maps.lock().unwrap().peers.as_ref().and_then(|m| m.get(&id)) {
            p.paused.store(true, Ordering::SeqCst);
        }
    }

    pub fn mend_peer(&self, id: u64) {
        if let Some(p) = self.inner.maps.lock().unwrap().peers.as_ref().and_then(|m| m.get(&id)) {
            p.paused.store(false, Ordering::SeqCst);
        }
    }

    /// `Stop`
    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
        let (peers, remotes) = {
            let mut maps = self.inner.maps.lock().unwrap();
            (maps.peers.take(), maps.remotes.take())
        };
        for r in remotes.into_iter().flat_map(|m| m.into_values()) {
            r.stop();
        }
        for p in peers.into_iter().flat_map(|m| m.into_values()) {
            p.stop();
        }
    }

    /// Serves the raft HTTP handler on `listener` until the returned handle is stopped
    /// (`http.Server{Handler: transport.Handler()}.Serve(listener)`).
    pub fn serve(&self, listener: TcpListener) -> io::Result<ServerHandle> {
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let tr = self.inner.clone();
        let stop2 = stop.clone();
        let t = thread::Builder::new().name("rafthttp-accept".into()).spawn(move || {
            for conn in listener.incoming() {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                match conn {
                    Ok(s) => {
                        let tr = tr.clone();
                        let _ = thread::Builder::new().name("rafthttp-conn".into()).spawn(move || serve_conn(tr, s));
                    }
                    Err(e) => {
                        log::warn!("rafthttp accept: {}", e);
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        })?;
        Ok(ServerHandle { stop, addr, thread: Mutex::new(Some(t)) })
    }
}

pub struct ServerHandle {
    stop: Arc<AtomicBool>,
    addr: std::net::SocketAddr,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> std::net::SocketAddr {
        self.addr
    }
    /// Stops accepting new connections (open ones end with their streams).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // wake the blocking accept
        let a = if self.addr.ip().is_unspecified() { std::net::SocketAddr::from(([127, 0, 0, 1], self.addr.port())) } else { self.addr };
        let _ = TcpStream::connect_timeout(&a, Duration::from_secs(1));
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

fn valid_urls(us: &[String]) -> Option<Vec<String>> {
    if us.is_empty() {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for u in us {
        let u = u.trim().to_string();
        http::parse_peer_url(&u)?;
        out.push(u);
    }
    out.sort();
    Some(out)
}

fn add_remote(tr: &Arc<TransportInner>, id: u64, urls: &[String]) {
    let urls = match valid_urls(urls) {
        Some(u) => u,
        None => return,
    };
    let mut maps = tr.maps.lock().unwrap();
    let Maps { peers, remotes } = &mut *maps;
    let (peers, remotes) = match (peers.as_ref(), remotes.as_mut()) {
        (Some(p), Some(r)) => (p, r),
        _ => return,
    };
    if peers.contains_key(&id) || remotes.contains_key(&id) {
        return;
    }
    remotes.insert(id, Remote::start(tr.clone(), urls, id));
}

fn report_critical(tr: &TransportInner, e: TransportError) {
    if let Some(tx) = tr.error_tx.lock().unwrap().as_ref() {
        let _ = tx.try_send(e);
    }
}

fn add_remote_from_request(tr: &Arc<TransportInner>, h: &Headers) {
    if let Ok(from) = u64::from_str_radix(h.get("X-Server-From"), 16) {
        let urls = h.get("X-PeerURLs");
        if !urls.is_empty() {
            let v: Vec<String> = urls.split(',').map(|s| s.to_string()).collect();
            add_remote(tr, from, &v);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// pipeline

struct Pipeline {
    peer_id: u64,
    tx: SyncSender<Message>,
    rx: Arc<Mutex<Receiver<Message>>>,
    stop: Arc<AtomicBool>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    tr: Arc<TransportInner>,
    picker: Arc<UrlPicker>,
    status: Arc<PeerStatus>,
}

impl Pipeline {
    fn start(tr: Arc<TransportInner>, picker: Arc<UrlPicker>, status: Arc<PeerStatus>, peer_id: u64) -> Pipeline {
        let (tx, rx) = sync_channel(PIPELINE_BUF_SIZE);
        let p = Pipeline {
            peer_id,
            tx,
            rx: Arc::new(Mutex::new(rx)),
            stop: Arc::new(AtomicBool::new(false)),
            workers: Mutex::new(Vec::new()),
            tr,
            picker,
            status,
        };
        p.spawn_workers();
        log::info!("started HTTP pipelining with peer {}", id_str(peer_id));
        p
    }

    fn spawn_workers(&self) {
        let mut ws = self.workers.lock().unwrap();
        self.stop.store(false, Ordering::SeqCst);
        for _ in 0..CONN_PER_PIPELINE {
            let (tr, picker, status, rx, stop, peer_id) =
                (self.tr.clone(), self.picker.clone(), self.status.clone(), self.rx.clone(), self.stop.clone(), self.peer_id);
            ws.push(
                thread::Builder::new()
                    .name("rafthttp-pipeline".into())
                    .spawn(move || pipeline_worker(tr, picker, status, rx, stop, peer_id))
                    .unwrap(),
            );
        }
    }

    fn send(&self, m: Message) -> Result<(), Message> {
        match self.tx.try_send(m) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(m)) | Err(TrySendError::Disconnected(m)) => Err(m),
        }
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let ws: Vec<_> = self.workers.lock().unwrap().drain(..).collect();
        for w in ws {
            let _ = w.join();
        }
        log::info!("stopped HTTP pipelining with peer {}", id_str(self.peer_id));
    }
}

struct PipelineConn {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    url: String,
}

fn pipeline_worker(
    tr: Arc<TransportInner>,
    picker: Arc<UrlPicker>,
    status: Arc<PeerStatus>,
    rx: Arc<Mutex<Receiver<Message>>>,
    stop: Arc<AtomicBool>,
    peer_id: u64,
) {
    let mut conn: Option<PipelineConn> = None;
    while !stop.load(Ordering::SeqCst) {
        let m = {
            let g = rx.lock().unwrap();
            match g.recv_timeout(Duration::from_millis(100)) {
                Ok(m) => m,
                Err(_) => continue,
            }
        };
        let data = m.marshal();
        match pipeline_post(&tr, &picker, &mut conn, &data, peer_id) {
            Err(e) => {
                status.deactivate(peer_id, "pipeline", "write", &e);
                tr.raft.report_unreachable(m.to);
                if m.typ == MessageType::MsgSnap {
                    tr.raft.report_snapshot(m.to, SnapshotStatus::Failure);
                }
            }
            Ok(()) => {
                status.activate(peer_id);
                if m.typ == MessageType::MsgSnap {
                    tr.raft.report_snapshot(m.to, SnapshotStatus::Finish);
                }
            }
        }
    }
}

/// `createPostRequest` headers
fn post_headers(tr: &TransportInner) -> Vec<(String, String)> {
    let mut h = vec![
        ("X-Server-From".to_string(), id_str(tr.id)),
        ("X-Server-Version".to_string(), VERSION.to_string()),
        ("X-Min-Cluster-Version".to_string(), MIN_CLUSTER_VERSION.to_string()),
        ("X-Etcd-Cluster-ID".to_string(), id_str(tr.cluster_id)),
    ];
    let urls = tr.urls.lock().unwrap();
    if !urls.is_empty() {
        h.push(("X-PeerURLs".to_string(), urls.join(",")));
    }
    h
}

fn host_header(url: &str) -> String {
    url.trim_start_matches("http://").trim_end_matches('/').to_string()
}

fn pipeline_post(
    tr: &Arc<TransportInner>,
    picker: &UrlPicker,
    conn: &mut Option<PipelineConn>,
    data: &[u8],
    to: u64,
) -> Result<(), String> {
    let u = picker.pick();
    let mut retried = false;
    loop {
        let reused = conn.as_ref().map_or(false, |c| c.url == u);
        if !reused {
            *conn = None;
            let s = match http::dial(&u, DIAL_TIMEOUT) {
                Ok(s) => s,
                Err(e) => {
                    picker.unreachable(&u);
                    return Err(e.to_string());
                }
            };
            let _ = s.set_write_timeout(Some(Duration::from_secs(60)));
            let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
            let reader = http::new_reader(&s).map_err(|e| e.to_string())?;
            *conn = Some(PipelineConn { stream: s, reader, url: u.clone() });
        }
        let c = conn.as_mut().unwrap();
        let mut head = format!("POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/protobuf\r\n", RAFT_PREFIX, host_header(&u));
        for (k, v) in post_headers(tr) {
            head.push_str(&format!("{}: {}\r\n", k, v));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", data.len()));
        let r = (|| -> io::Result<(http::ResponseHead, Vec<u8>)> {
            c.stream.write_all(head.as_bytes())?;
            c.stream.write_all(data)?;
            c.stream.flush()?;
            let h = http::read_response_head(&mut c.reader)?;
            let b = http::read_response_body(&mut c.reader, &h)?;
            Ok((h, b))
        })();
        match r {
            Err(e) => {
                *conn = None;
                // a kept-alive connection the server already closed: the request was not
                // processed, retry once on a fresh connection
                if reused && !retried {
                    retried = true;
                    continue;
                }
                picker.unreachable(&u);
                return Err(e.to_string());
            }
            Ok((h, body)) => {
                if h.headers.get("Connection").eq_ignore_ascii_case("close") {
                    *conn = None;
                }
                return match check_post_response(&h, &body, tr.cluster_id, to) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        picker.unreachable(&u);
                        if e == PostError::MemberRemoved {
                            report_critical(tr, TransportError::MemberRemoved);
                        }
                        Err(e.to_string())
                    }
                };
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PostError {
    Incompatible,
    ClusterMismatch,
    MemberRemoved,
    Other(String),
}

impl std::fmt::Display for PostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PostError::Incompatible => write!(f, "incompatible version"),
            PostError::ClusterMismatch => write!(f, "cluster ID mismatch"),
            PostError::MemberRemoved => write!(f, "the member has been permanently removed from the cluster"),
            PostError::Other(s) => write!(f, "{}", s),
        }
    }
}

/// `checkPostResponse`
fn check_post_response(h: &http::ResponseHead, body: &[u8], cid: u64, to: u64) -> Result<(), PostError> {
    match h.status {
        412 => {
            let b = String::from_utf8_lossy(body);
            match b.strip_suffix('\n').unwrap_or(&b) {
                ERR_INCOMPATIBLE_VERSION => {
                    log::error!("request sent was ignored by peer {} (server version incompatible)", id_str(to));
                    Err(PostError::Incompatible)
                }
                ERR_CLUSTER_ID_MISMATCH => {
                    log::error!(
                        "request sent was ignored (cluster ID mismatch: remote[{}]={}, local={})",
                        id_str(to),
                        h.headers.get("X-Etcd-Cluster-ID"),
                        id_str(cid)
                    );
                    Err(PostError::ClusterMismatch)
                }
                _ => Err(PostError::Other(format!("unhandled error {:?} when precondition failed", b))),
            }
        }
        403 => Err(PostError::MemberRemoved),
        204 => Ok(()),
        s => Err(PostError::Other(format!("unexpected http status {} while posting", http::status_text(s)))),
    }
}

// ---------------------------------------------------------------------------------------------
// remote

pub struct Remote {
    id: u64,
    pipeline: Pipeline,
    status: Arc<PeerStatus>,
}

impl Remote {
    fn start(tr: Arc<TransportInner>, urls: Vec<String>, id: u64) -> Arc<Remote> {
        let picker = Arc::new(UrlPicker::new(urls));
        let status = Arc::new(PeerStatus::default());
        let pipeline = Pipeline::start(tr, picker, status.clone(), id);
        Arc::new(Remote { id, pipeline, status })
    }
    fn send(&self, m: Message) {
        if self.pipeline.send(m).is_err() {
            if self.status.is_active() {
                log::warn!("dropped internal raft message to {} since sending buffer is full (bad/overloaded network)", id_str(self.id));
            }
        }
    }
    fn stop(&self) {
        self.pipeline.stop();
    }
}

// ---------------------------------------------------------------------------------------------
// stream writer

/// The server side of an established stream, handed from the HTTP handler to the writer.
pub struct OutgoingConn {
    typ: StreamType,
    writer: Box<dyn Write + Send>,
    closer: Arc<ConnCloser>,
}

pub struct ConnCloser {
    stream: TcpStream,
    done: Mutex<bool>,
    cv: Condvar,
}

impl ConnCloser {
    fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        *self.done.lock().unwrap() = true;
        self.cv.notify_all();
    }
    fn wait_closed(&self) {
        let mut g = self.done.lock().unwrap();
        while !*g {
            g = self.cv.wait(g).unwrap();
        }
    }
}

struct WriterState {
    working: bool,
    queue: VecDeque<Message>,
    pending: Option<OutgoingConn>,
    stop: bool,
}

struct StreamWriter {
    peer_id: u64,
    status: Arc<PeerStatus>,
    raft: Arc<dyn RaftHandler>,
    st: Mutex<WriterState>,
    cv: Condvar,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl StreamWriter {
    fn start(peer_id: u64, status: Arc<PeerStatus>, raft: Arc<dyn RaftHandler>) -> Arc<StreamWriter> {
        let w = Arc::new(StreamWriter {
            peer_id,
            status,
            raft,
            st: Mutex::new(WriterState { working: false, queue: VecDeque::new(), pending: None, stop: false }),
            cv: Condvar::new(),
            thread: Mutex::new(None),
        });
        let w2 = w.clone();
        *w.thread.lock().unwrap() = Some(thread::Builder::new().name("rafthttp-stream-writer".into()).spawn(move || w2.run()).unwrap());
        w
    }

    /// `writec()`: `Some(true)` queued, `Some(false)` queue full, `None` not working
    fn push(&self, m: Message) -> Option<bool> {
        let mut g = self.st.lock().unwrap();
        if !g.working {
            return None;
        }
        if g.queue.len() >= STREAM_BUF_SIZE {
            return Some(false);
        }
        g.queue.push_back(m);
        drop(g);
        self.cv.notify_all();
        Some(true)
    }

    fn attach(&self, conn: OutgoingConn) -> bool {
        let mut g = self.st.lock().unwrap();
        if g.stop {
            return false;
        }
        if let Some(old) = g.pending.replace(conn) {
            old.closer.close();
        }
        drop(g);
        self.cv.notify_all();
        true
    }

    fn close_current(&self, cur: &mut Option<(OutgoingConn, Box<dyn Encoder>)>) -> bool {
        let was = cur.take();
        let mut g = self.st.lock().unwrap();
        if let Some((c, _)) = &was {
            c.closer.close();
        }
        if !g.working {
            return false;
        }
        if !g.queue.is_empty() {
            self.raft.report_unreachable(self.peer_id);
        }
        g.queue.clear();
        g.working = false;
        true
    }

    fn run(self: Arc<StreamWriter>) {
        let interval = CONN_READ_TIMEOUT / 3;
        let mut next_hb = Instant::now() + interval;
        let mut cur: Option<(OutgoingConn, Box<dyn Encoder>)> = None;
        let mut batched = 0usize;
        log::info!("started streaming with peer {} (writer)", id_str(self.peer_id));
        loop {
            // wait for work
            enum Work {
                Stop,
                Conn(OutgoingConn),
                Msg(Message, bool),
                Heartbeat,
            }
            let work = {
                let mut g = self.st.lock().unwrap();
                loop {
                    if g.stop {
                        break Work::Stop;
                    }
                    if let Some(c) = g.pending.take() {
                        break Work::Conn(c);
                    }
                    if g.working {
                        if let Some(m) = g.queue.pop_front() {
                            let empty = g.queue.is_empty();
                            break Work::Msg(m, empty);
                        }
                    }
                    let now = Instant::now();
                    if now >= next_hb {
                        next_hb += interval;
                        if next_hb < now {
                            next_hb = now + interval;
                        }
                        if g.working {
                            break Work::Heartbeat;
                        }
                        continue;
                    }
                    g = self.cv.wait_timeout(g, next_hb - now).unwrap().0;
                }
            };
            match work {
                Work::Stop => {
                    if self.close_current(&mut cur) {
                        log::info!("closed the TCP streaming connection with peer {} (writer)", id_str(self.peer_id));
                    }
                    log::info!("stopped streaming with peer {} (writer)", id_str(self.peer_id));
                    return;
                }
                Work::Conn(conn) => {
                    let closed = self.close_current(&mut cur);
                    let enc: Box<dyn Encoder> = match conn.typ {
                        StreamType::MsgAppV2 => Box::new(MsgAppV2Encoder::default()),
                        StreamType::Message => Box::new(MessageEncoder),
                    };
                    let typ = conn.typ;
                    self.status.activate(self.peer_id);
                    {
                        let mut g = self.st.lock().unwrap();
                        g.working = true;
                    }
                    cur = Some((conn, enc));
                    batched = 0;
                    if closed {
                        log::warn!("closed an existing TCP streaming connection with peer {} ({} writer)", id_str(self.peer_id), typ.label());
                    }
                    log::info!("established a TCP streaming connection with peer {} ({} writer)", id_str(self.peer_id), typ.label());
                }
                Work::Heartbeat => {
                    if let Some((conn, enc)) = cur.as_mut() {
                        let r = enc.encode(&mut conn.writer, &link_heartbeat_message()).and_then(|_| conn.writer.flush());
                        match r {
                            Ok(()) => batched = 0,
                            Err(e) => {
                                let label = conn.typ.label();
                                self.status.deactivate(self.peer_id, label, "heartbeat", &e.to_string());
                                self.close_current(&mut cur);
                                log::warn!("lost the TCP streaming connection with peer {} ({} writer)", id_str(self.peer_id), label);
                            }
                        }
                    }
                }
                Work::Msg(m, queue_empty) => {
                    if let Some((conn, enc)) = cur.as_mut() {
                        match enc.encode(&mut conn.writer, &m) {
                            Ok(()) => {
                                if queue_empty || batched > STREAM_BUF_SIZE / 2 {
                                    if let Err(e) = conn.writer.flush() {
                                        let label = conn.typ.label();
                                        self.status.deactivate(self.peer_id, label, "write", &e.to_string());
                                        self.close_current(&mut cur);
                                        self.raft.report_unreachable(m.to);
                                        continue;
                                    }
                                    batched = 0;
                                } else {
                                    batched += 1;
                                }
                            }
                            Err(e) => {
                                let label = conn.typ.label();
                                self.status.deactivate(self.peer_id, label, "write", &e.to_string());
                                self.close_current(&mut cur);
                                log::warn!("lost the TCP streaming connection with peer {} ({} writer)", id_str(self.peer_id), label);
                                self.raft.report_unreachable(m.to);
                            }
                        }
                    }
                }
            }
        }
    }

    fn stop(&self) {
        {
            let mut g = self.st.lock().unwrap();
            g.stop = true;
            if let Some(c) = g.pending.take() {
                c.closer.close();
            }
        }
        self.cv.notify_all();
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// stream reader

struct StreamReader {
    peer_id: u64,
    typ: StreamType,
    tr: Arc<TransportInner>,
    picker: Arc<UrlPicker>,
    status: Arc<PeerStatus>,
    recv_tx: SyncSender<Message>,
    prop_tx: SyncSender<Message>,
    paused: Arc<AtomicBool>,
    stop: AtomicBool,
    closer: Mutex<Option<TcpStream>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Debug)]
enum DialError {
    Unsupported,
    Other(String),
}

impl StreamReader {
    fn start(self: &Arc<StreamReader>) {
        let r = self.clone();
        *self.thread.lock().unwrap() = Some(thread::Builder::new().name("rafthttp-stream-reader".into()).spawn(move || r.run()).unwrap());
    }

    fn run(self: Arc<StreamReader>) {
        let t = self.typ;
        log::info!("started streaming with peer {} ({} reader)", id_str(self.peer_id), t.label());
        loop {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let started = Instant::now();
            match self.dial(t) {
                Err(e) => {
                    if !matches!(e, DialError::Unsupported) {
                        let msg = match e {
                            DialError::Other(s) => s,
                            DialError::Unsupported => String::new(),
                        };
                        self.status.deactivate(self.peer_id, t.label(), "dial", &msg);
                    }
                }
                Ok((rd, stream)) => {
                    self.status.activate(self.peer_id);
                    log::info!("established a TCP streaming connection with peer {} ({} reader)", id_str(self.peer_id), t.label());
                    *self.closer.lock().unwrap() = Some(stream);
                    let err = self.decode_loop(rd, t);
                    *self.closer.lock().unwrap() = None;
                    log::warn!("lost the TCP streaming connection with peer {} ({} reader)", id_str(self.peer_id), t.label());
                    if let Some(e) = err {
                        if e.kind() != io::ErrorKind::UnexpectedEof && !self.stop.load(Ordering::SeqCst) {
                            self.status.deactivate(self.peer_id, t.label(), "read", &e.to_string());
                        }
                    }
                }
            }
            // rate limiter: at most one dial every DIAL_RETRY
            let elapsed = started.elapsed();
            if elapsed < DIAL_RETRY {
                let end = Instant::now() + (DIAL_RETRY - elapsed);
                while Instant::now() < end && !self.stop.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        log::info!("stopped streaming with peer {} ({} reader)", id_str(self.peer_id), t.label());
    }

    fn decode_loop(&self, rd: Box<dyn Read + Send>, t: StreamType) -> Option<io::Error> {
        let mut rd = rd;
        let mut dec: Box<dyn Decoder> = match t {
            StreamType::MsgAppV2 => Box::new(MsgAppV2Decoder::new(self.tr.id, self.peer_id)),
            StreamType::Message => Box::new(MessageDecoder),
        };
        loop {
            let m = match dec.decode(&mut rd) {
                Ok(m) => m,
                Err(e) => {
                    if let Some(s) = self.closer.lock().unwrap().take() {
                        let _ = s.shutdown(Shutdown::Both);
                    }
                    return Some(e);
                }
            };
            if self.paused.load(Ordering::SeqCst) {
                continue;
            }
            if is_link_heartbeat_message(&m) {
                continue;
            }
            let tx = if m.typ == MessageType::MsgProp { &self.prop_tx } else { &self.recv_tx };
            let from = m.from;
            let mt = m.typ;
            if tx.try_send(m).is_err() {
                if self.status.is_active() {
                    log::warn!("dropped internal raft message from {} since receiving buffer is full (overloaded network)", id_str(from));
                }
                log::debug!("dropped {} from {} since receiving buffer is full", mt, id_str(from));
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn dial(&self, t: StreamType) -> Result<(Box<dyn Read + Send>, TcpStream), DialError> {
        let u = self.picker.pick();
        let fail = |e: String| -> DialError {
            self.picker.unreachable(&u);
            DialError::Other(e)
        };
        if self.stop.load(Ordering::SeqCst) {
            return Err(DialError::Other("stream reader is stopped".into()));
        }
        let s = http::dial(&u, DIAL_TIMEOUT).map_err(|e| fail(e.to_string()))?;
        let _ = s.set_read_timeout(Some(CONN_READ_TIMEOUT));
        let _ = s.set_write_timeout(Some(CONN_WRITE_TIMEOUT));
        let mut head = format!("GET {}/{} HTTP/1.1\r\nHost: {}\r\n", t.endpoint(), id_str(self.tr.id), host_header(&u));
        head.push_str(&format!(
            "X-Server-From: {}\r\nX-Server-Version: {}\r\nX-Min-Cluster-Version: {}\r\nX-Etcd-Cluster-ID: {}\r\nX-Raft-To: {}\r\n",
            id_str(self.tr.id),
            VERSION,
            MIN_CLUSTER_VERSION,
            id_str(self.tr.cluster_id),
            id_str(self.peer_id)
        ));
        {
            let urls = self.tr.urls.lock().unwrap();
            if !urls.is_empty() {
                head.push_str(&format!("X-PeerURLs: {}\r\n", urls.join(",")));
            }
        }
        head.push_str("\r\n");
        let mut ws = s.try_clone().map_err(|e| fail(e.to_string()))?;
        ws.write_all(head.as_bytes()).map_err(|e| fail(e.to_string()))?;
        let mut br = http::new_reader(&s).map_err(|e| fail(e.to_string()))?;
        let resp = http::read_response_head(&mut br).map_err(|e| fail(e.to_string()))?;

        let rv = server_version(&resp.headers).unwrap_or((2, 0));
        let lv = parse_mm(VERSION).unwrap();
        if rv < lv && !check_stream_support(rv, t) {
            self.picker.unreachable(&u);
            return Err(DialError::Unsupported);
        }
        match resp.status {
            410 => {
                self.picker.unreachable(&u);
                report_critical(&self.tr, TransportError::MemberRemoved);
                Err(DialError::Other("the member has been permanently removed from the cluster".into()))
            }
            200 => {
                let chunked = resp.headers.get("Transfer-Encoding").to_ascii_lowercase().contains("chunked");
                let rd: Box<dyn Read + Send> = if chunked { Box::new(ChunkedReader::new(br)) } else { Box::new(br) };
                Ok((rd, s))
            }
            404 => Err(fail(format!("peer {} failed to find local node {}", id_str(self.peer_id), id_str(self.tr.id)))),
            412 => {
                let b = http::read_response_body(&mut br, &resp).unwrap_or_default();
                let b = String::from_utf8_lossy(&b).to_string();
                self.picker.unreachable(&u);
                match b.strip_suffix('\n').unwrap_or(&b) {
                    ERR_INCOMPATIBLE_VERSION => {
                        log::error!("request sent was ignored by peer {} (server version incompatible)", id_str(self.peer_id));
                        Err(DialError::Other(ERR_INCOMPATIBLE_VERSION.into()))
                    }
                    ERR_CLUSTER_ID_MISMATCH => {
                        log::error!(
                            "request sent was ignored (cluster ID mismatch: peer[{}]={}, local={})",
                            id_str(self.peer_id),
                            resp.headers.get("X-Etcd-Cluster-ID"),
                            id_str(self.tr.cluster_id)
                        );
                        Err(DialError::Other(ERR_CLUSTER_ID_MISMATCH.into()))
                    }
                    _ => Err(DialError::Other(format!("unhandled error {:?} when precondition failed", b))),
                }
            }
            s => Err(fail(format!("unhandled http status {}", s))),
        }
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(s) = self.closer.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// peer

pub struct Peer {
    id: u64,
    tr: Arc<TransportInner>,
    status: Arc<PeerStatus>,
    picker: Arc<UrlPicker>,
    v2w: Arc<StreamWriter>,
    w: Arc<StreamWriter>,
    pipeline: Pipeline,
    readers: Vec<Arc<StreamReader>>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl Peer {
    fn start(tr: Arc<TransportInner>, urls: Vec<String>, id: u64) -> Arc<Peer> {
        log::info!("starting peer {}...", id_str(id));
        let status = Arc::new(PeerStatus::default());
        let picker = Arc::new(UrlPicker::new(urls));
        let pipeline = Pipeline::start(tr.clone(), picker.clone(), status.clone(), id);
        let (recv_tx, recv_rx) = sync_channel::<Message>(RECV_BUF_SIZE);
        let (prop_tx, prop_rx) = sync_channel::<Message>(MAX_PENDING_PROPOSALS);
        let paused = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::new();
        for rx in [recv_rx, prop_rx] {
            let (raft, stop) = (tr.raft.clone(), stop.clone());
            workers.push(
                thread::Builder::new()
                    .name("rafthttp-process".into())
                    .spawn(move || {
                        while !stop.load(Ordering::SeqCst) {
                            match rx.recv_timeout(Duration::from_millis(100)) {
                                Ok(m) => {
                                    if let Err(e) = raft.process(m) {
                                        log::warn!("failed to process raft message ({})", e);
                                    }
                                }
                                Err(_) => continue,
                            }
                        }
                    })
                    .unwrap(),
            );
        }
        let mk_reader = |typ| {
            Arc::new(StreamReader {
                peer_id: id,
                typ,
                tr: tr.clone(),
                picker: picker.clone(),
                status: status.clone(),
                recv_tx: recv_tx.clone(),
                prop_tx: prop_tx.clone(),
                paused: paused.clone(),
                stop: AtomicBool::new(false),
                closer: Mutex::new(None),
                thread: Mutex::new(None),
            })
        };
        // `addPeerToProber` twice: the pipeline prober and the stream prober of etcd's transport
        for name in [ROUND_TRIPPER_SNAPSHOT, ROUND_TRIPPER_RAFT_MESSAGE] {
            let (picker, stop) = (picker.clone(), stop.clone());
            workers.push(thread::Builder::new().name("rafthttp-prober".into()).spawn(move || probe_peer(id, name, picker, stop)).unwrap());
        }
        let readers = vec![mk_reader(StreamType::MsgAppV2), mk_reader(StreamType::Message)];
        let p = Arc::new(Peer {
            id,
            tr: tr.clone(),
            v2w: StreamWriter::start(id, status.clone(), tr.raft.clone()),
            w: StreamWriter::start(id, status.clone(), tr.raft.clone()),
            status,
            picker,
            pipeline,
            readers,
            paused,
            stop,
            workers: Mutex::new(workers),
        });
        for r in &p.readers {
            r.start();
        }
        log::info!("started peer {}", id_str(id));
        p
    }

    fn pick_send(&self, m: Message) -> (Result<(), Message>, &'static str) {
        if m.typ == MessageType::MsgSnap {
            return (self.pipeline.send(m), "pipeline");
        }
        if m.typ == MessageType::MsgApp {
            match self.v2w.push(m.clone()) {
                Some(true) => return (Ok(()), "streamMsgAppV2"),
                Some(false) => return (Err(m), "streamMsgAppV2"),
                None => {}
            }
        }
        match self.w.push(m.clone()) {
            Some(true) => return (Ok(()), "streamMsg"),
            Some(false) => return (Err(m), "streamMsg"),
            None => {}
        }
        (self.pipeline.send(m), "pipeline")
    }

    /// `peer.send`
    fn send(&self, m: Message) {
        if self.paused.load(Ordering::SeqCst) {
            return;
        }
        let to = m.to;
        let snap = m.typ == MessageType::MsgSnap;
        let typ = m.typ;
        let (r, name) = self.pick_send(m);
        if r.is_err() {
            self.tr.raft.report_unreachable(to);
            if snap {
                self.tr.raft.report_snapshot(to, SnapshotStatus::Failure);
            }
            if self.status.is_active() {
                log::warn!("dropped internal raft message to {} since {}'s sending buffer is full (bad/overloaded network)", id_str(self.id), name);
            }
            log::debug!("dropped {} to {} since {}'s sending buffer is full", typ, id_str(self.id), name);
        }
    }

    fn attach_outgoing_conn(&self, conn: OutgoingConn) {
        let closer = conn.closer.clone();
        let ok = match conn.typ {
            StreamType::MsgAppV2 => self.v2w.attach(conn),
            StreamType::Message => self.w.attach(conn),
        };
        if !ok {
            closer.close();
        }
    }

    fn stop(&self) {
        log::info!("stopping peer {}...", id_str(self.id));
        self.stop.store(true, Ordering::SeqCst);
        self.v2w.stop();
        self.w.stop();
        self.pipeline.stop();
        for r in &self.readers {
            r.stop();
        }
        let ws: Vec<_> = self.workers.lock().unwrap().drain(..).collect();
        for w in ws {
            let _ = w.join();
        }
        let _ = &self.picker;
        log::info!("stopped peer {}", id_str(self.id));
    }
}

// ---------------------------------------------------------------------------------------------
// prober (`github.com/xiang90/probing` as used by `addPeerToProber`)

pub const ROUND_TRIPPER_RAFT_MESSAGE: &str = "ROUND_TRIPPER_RAFT_MESSAGE";
pub const ROUND_TRIPPER_SNAPSHOT: &str = "ROUND_TRIPPER_SNAPSHOT";
/// `proberInterval = ConnReadTimeout - time.Second`
pub const PROBER_INTERVAL: Duration = Duration::from_secs(4);
const STATUS_MONITORING_INTERVAL: Duration = Duration::from_secs(30);
const STATUS_ERROR_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct ProbeStatus {
    health: bool,
    err: String,
    srtt: Duration,
    clock_diff: Duration,
}

/// One GET of `<url>/raft/probing`: the round trip time and the peer's clock when it answered
/// with `{"OK":true,"Now":...}`.
fn probe_once(url: &str) -> Result<(Duration, Option<SystemTime>), String> {
    let start = Instant::now();
    let (host, _) = http::parse_peer_url(url).ok_or_else(|| format!("unsupported URL {}", url))?;
    let mut s = http::dial(url, CONN_WRITE_TIMEOUT).map_err(|e| e.to_string())?;
    let _ = s.set_read_timeout(Some(CONN_READ_TIMEOUT));
    let _ = s.set_write_timeout(Some(CONN_WRITE_TIMEOUT));
    let hostport = url.trim_start_matches("http://").trim_end_matches('/').to_string();
    let _ = host;
    write!(s, "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Go-http-client/1.1\r\nAccept-Encoding: gzip\r\n\r\n", PROBING_PREFIX, hostport).map_err(|e| e.to_string())?;
    let mut r = BufReader::new(s);
    let head = http::read_response_head(&mut r).map_err(|e| e.to_string())?;
    let body = http::read_response_body(&mut r, &head).map_err(|e| e.to_string())?;
    if head.status != 200 {
        return Err(format!("got unexpected HTTP status code {} from {}{}", head.status, url, PROBING_PREFIX));
    }
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    if v["OK"] != serde_json::Value::Bool(true) {
        return Err("peer reports unhealthy".into());
    }
    Ok((start.elapsed(), None))
}

/// The prober loop and the status monitor of one peer: every `PROBER_INTERVAL` a probe, pinned
/// to one URL until it fails; the status is logged after 5 s when unhealthy, every 30 s
/// otherwise.
fn probe_peer(id: u64, name: &'static str, picker: Arc<UrlPicker>, stop: Arc<AtomicBool>) {
    let mut status = ProbeStatus::default();
    let mut pinned = 0usize;
    let mut next_probe = Instant::now() + PROBER_INTERVAL;
    let mut next_report = Instant::now() + STATUS_ERROR_INTERVAL;
    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
        let now = Instant::now();
        if now >= next_probe {
            next_probe = now + PROBER_INTERVAL;
            let urls = picker.all();
            if urls.is_empty() {
                continue;
            }
            let u = urls[pinned % urls.len()].clone();
            match probe_once(&u) {
                Ok((rtt, _)) => {
                    status.health = true;
                    status.err.clear();
                    status.srtt = if status.srtt.is_zero() { rtt } else { (status.srtt * 7 + rtt) / 8 };
                }
                Err(e) => {
                    status.health = false;
                    status.err = e;
                    pinned = (pinned + 1) % urls.len();
                }
            }
        }
        if now >= next_report {
            if !status.health {
                log::warn!("health check for peer {} could not connect: {} (prober {:?})", id_str(id), status.err, name);
                next_report = now + STATUS_ERROR_INTERVAL;
            } else {
                next_report = now + STATUS_MONITORING_INTERVAL;
            }
            if status.clock_diff > Duration::from_secs(1) {
                log::warn!("the clock difference against peer {} is too high [{:?} > 1s] (prober {:?})", id_str(id), status.clock_diff, name);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// server

fn serve_conn(tr: Arc<TransportInner>, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(CONN_WRITE_TIMEOUT));
    let mut reader = match http::new_reader(&stream) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut w = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    loop {
        let req = match http::read_request_head(&mut reader) {
            Ok(Some(r)) => r,
            _ => return,
        };
        match route(&tr, &req, &mut reader, &mut w, &stream) {
            Ok(true) if !req.close => continue,
            _ => return,
        }
    }
}

/// Handles one request; `Ok(true)` keeps the connection alive.
fn route(tr: &Arc<TransportInner>, req: &http::Request, reader: &mut BufReader<TcpStream>, w: &mut TcpStream, stream: &TcpStream) -> io::Result<bool> {
    let path = req.path.as_str();
    if path == RAFT_PREFIX {
        return pipeline_handler(tr, req, reader, w);
    }
    if path == RAFT_SNAPSHOT_PREFIX {
        return snapshot_handler(tr, req, reader, w);
    }
    if path == PROBING_PREFIX {
        let body = format!("{{\"OK\":true,\"Now\":\"{}\"}}\n", http::rfc3339_nano(SystemTime::now()));
        let mut h = Headers::default();
        h.set("Content-Type", "text/plain; charset=utf-8");
        http::write_response(w, 200, &h, body.as_bytes())?;
        return Ok(true);
    }
    if path.starts_with("/raft/stream/") {
        return stream_handler(tr, req, w, stream);
    }
    // the unmatched pattern of http.ServeMux
    let mut h = Headers::default();
    h.set("Content-Type", "text/plain; charset=utf-8");
    http::write_error(w, h, 404, "404 page not found")?;
    Ok(true)
}

fn method_not_allowed(w: &mut dyn Write, allow: &str) -> io::Result<bool> {
    let mut h = Headers::default();
    h.set("Allow", allow);
    http::write_error(w, h, 405, "Method Not Allowed")?;
    Ok(false)
}

fn pipeline_handler(tr: &Arc<TransportInner>, req: &http::Request, reader: &mut BufReader<TcpStream>, w: &mut TcpStream) -> io::Result<bool> {
    if req.method != "POST" {
        return method_not_allowed(w, "POST");
    }
    let mut h = Headers::default();
    h.set("X-Etcd-Cluster-ID", &id_str(tr.cluster_id));
    if let Err(e) = check_cluster_compat(&req.headers, tr.cluster_id) {
        // the body of the request is not consumed: close the connection afterwards
        http::write_error(w, h, 412, e)?;
        return Ok(false);
    }
    add_remote_from_request(tr, &req.headers);
    let b = match http::read_body(reader, &req.headers) {
        Ok(b) => b,
        Err(e) => {
            log::error!("failed to read raft message ({})", e);
            http::write_error(w, h, 400, "error reading raft message")?;
            return Ok(false);
        }
    };
    let m = match Message::unmarshal(&b) {
        Ok(m) => m,
        Err(e) => {
            log::error!("failed to unmarshal raft message ({:?})", e);
            http::write_error(w, h, 400, "error unmarshaling raft message")?;
            return Ok(true);
        }
    };
    if let Err(e) = tr.raft.process(m) {
        log::warn!("failed to process raft message ({})", e);
        http::write_error(w, h, 500, "error processing raft message")?;
        return Ok(false);
    }
    http::write_response(w, 204, &h, b"")?;
    Ok(true)
}

fn snapshot_handler(tr: &Arc<TransportInner>, req: &http::Request, reader: &mut BufReader<TcpStream>, w: &mut TcpStream) -> io::Result<bool> {
    if req.method != "POST" {
        return method_not_allowed(w, "POST");
    }
    let mut h = Headers::default();
    h.set("X-Etcd-Cluster-ID", &id_str(tr.cluster_id));
    if let Err(e) = check_cluster_compat(&req.headers, tr.cluster_id) {
        http::write_error(w, h, 412, e)?;
        return Ok(false);
    }
    add_remote_from_request(tr, &req.headers);
    let m = match MessageDecoder::decode_limit(reader, 1u64 << 63) {
        Ok(m) => m,
        Err(e) => {
            http::write_error(w, h, 400, &format!("failed to decode raft message ({})", e))?;
            return Ok(false);
        }
    };
    if m.typ != MessageType::MsgSnap {
        http::write_error(w, h, 400, "wrong raft message type")?;
        return Ok(false);
    }
    // GoQuorum sets no Snapshotter: the database part of a v3 snapshot cannot be stored
    http::write_error(w, h, 500, "failed to save KV snapshot (snapshotter is not configured)")?;
    Ok(false)
}

fn stream_handler(tr: &Arc<TransportInner>, req: &http::Request, w: &mut TcpStream, stream: &TcpStream) -> io::Result<bool> {
    if req.method != "GET" {
        return method_not_allowed(w, "GET");
    }
    let mut h = Headers::default();
    h.set("X-Server-Version", VERSION);
    h.set("X-Etcd-Cluster-ID", &id_str(tr.cluster_id));
    if let Err(e) = check_cluster_compat(&req.headers, tr.cluster_id) {
        http::write_error(w, h, 412, e)?;
        return Ok(true);
    }
    let (dir, base) = match req.path.rsplit_once('/') {
        Some(x) => x,
        None => ("", ""),
    };
    let t = if dir == StreamType::MsgAppV2.endpoint() {
        StreamType::MsgAppV2
    } else if dir == StreamType::Message.endpoint() {
        StreamType::Message
    } else {
        http::write_error(w, h, 404, "invalid path")?;
        return Ok(true);
    };
    let from = match u64::from_str_radix(base, 16) {
        Ok(f) => f,
        Err(_) => {
            log::error!("failed to parse from {} into ID", base);
            http::write_error(w, h, 404, "invalid from")?;
            return Ok(true);
        }
    };
    if tr.raft.is_id_removed(from) {
        log::warn!("rejected the stream from peer {} since it was removed", id_str(from));
        http::write_error(w, h, 410, "removed member")?;
        return Ok(true);
    }
    let p = tr.maps.lock().unwrap().peers.as_ref().and_then(|m| m.get(&from).cloned());
    let p = match p {
        Some(p) => p,
        None => {
            let urls = req.headers.get("X-PeerURLs");
            if !urls.is_empty() {
                let v: Vec<String> = urls.split(',').map(|s| s.to_string()).collect();
                add_remote(tr, from, &v);
            }
            log::error!("failed to find member {} in cluster {}", id_str(from), id_str(tr.cluster_id));
            http::write_error(w, h, 404, "error sender not found")?;
            return Ok(true);
        }
    };
    let wto = id_str(tr.id);
    let gto = req.headers.get("X-Raft-To");
    if gto != wto {
        log::error!("streaming request ignored (ID mismatch got {} want {})", gto, wto);
        http::write_error(w, h, 412, "to field mismatch")?;
        return Ok(true);
    }
    // 200 with a chunked body, flushed
    let mut head = String::from("HTTP/1.1 200 OK\r\n");
    for (k, v) in &h.0 {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    head.push_str(&format!("Date: {}\r\nTransfer-Encoding: chunked\r\n\r\n", http::http_date(SystemTime::now())));
    w.write_all(head.as_bytes())?;
    w.flush()?;
    let closer = Arc::new(ConnCloser { stream: stream.try_clone()?, done: Mutex::new(false), cv: Condvar::new() });
    let conn = OutgoingConn { typ: t, writer: Box::new(ChunkedWriter::new(w.try_clone()?)), closer: closer.clone() };
    p.attach_outgoing_conn(conn);
    closer.wait_closed();
    Ok(false)
}

#[allow(dead_code)]
fn _assert_traits(_: &dyn BufRead) {}
