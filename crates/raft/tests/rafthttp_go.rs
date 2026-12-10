//! rafthttp against the real etcd `rafthttp.Transport` (pinned Consensys fork) built into the Go
//! oracle as `rafthttp-node`: recorded Go streams are replayed through the Rust codecs and
//! re-encoded byte for byte, the HTTP error responses are compared with the Go handlers, and a
//! Rust and a Go transport exchange messages in both directions.

mod common;

use common::*;
use quorum_raft::pb::*;
use quorum_raft::raft::SnapshotStatus;
use quorum_raft::rafthttp::codec::*;
use quorum_raft::rafthttp::*;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CID: u64 = 0x1000;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct GoNode {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    rx: Receiver<String>,
    pub port: u16,
}

impl GoNode {
    fn start(id: u64, cid: u64) -> GoNode {
        let port = free_port();
        let mut child = Command::new(oracle_bin().expect("oracle disabled"))
            .args(["rafthttp-node", &format!("{:x}", id), &format!("{:x}", cid), &format!("127.0.0.1:{}", port)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines() {
                match l {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        let mut n = GoNode { child, stdin: Arc::new(Mutex::new(stdin)), rx, port };
        assert_eq!(n.line(Duration::from_secs(20)), "READY");
        n
    }
    fn stdin_handle(&self) -> Arc<Mutex<ChildStdin>> {
        self.stdin.clone()
    }
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn cmd(&mut self, c: &str) {
        let mut g = self.stdin.lock().unwrap();
        writeln!(g, "{}", c).unwrap();
        g.flush().unwrap();
    }
    fn line(&mut self, d: Duration) -> String {
        self.rx.recv_timeout(d).expect("no output from the Go node in time")
    }
    fn send(&mut self, m: &Message) {
        self.cmd(&format!("send {}", hex_enc(&m.marshal())));
    }
    /// Collects lines until `pred` accepts the collected lines or the time is over.
    fn collect_until(&mut self, d: Duration, mut pred: impl FnMut(&[String]) -> bool) -> Vec<String> {
        let end = Instant::now() + d;
        let mut got = Vec::new();
        while !pred(&got) {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(l) => got.push(l),
                Err(_) => break,
            }
        }
        got
    }
}

impl Drop for GoNode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct TestRaft {
    got: Mutex<Vec<Message>>,
    removed: Mutex<Vec<u64>>,
    unreach: Mutex<Vec<u64>>,
    snaps: Mutex<Vec<(u64, SnapshotStatus)>>,
}

impl RaftHandler for TestRaft {
    fn process(&self, m: Message) -> Result<(), String> {
        self.got.lock().unwrap().push(m);
        Ok(())
    }
    fn is_id_removed(&self, id: u64) -> bool {
        self.removed.lock().unwrap().contains(&id)
    }
    fn report_unreachable(&self, id: u64) {
        self.unreach.lock().unwrap().push(id);
    }
    fn report_snapshot(&self, id: u64, s: SnapshotStatus) {
        self.snaps.lock().unwrap().push((id, s));
    }
}

fn wait_for(d: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + d;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    f()
}

fn entry(index: u64, term: u64, n: usize) -> Entry {
    Entry { term, index, typ: EntryType(0), data: Some((0..n).map(|i| (i * 7 + index as usize) as u8).collect()), ..Default::default() }
}

fn msg_app(from: u64, to: u64, term: u64, log_term: u64, index: u64, entries: Vec<Entry>, commit: u64) -> Message {
    Message { typ: MessageType::MsgApp, from, to, term, log_term, index, entries, commit, ..Default::default() }
}

/// What a Go peer sends / what we expect to see, in the order of one stream.
fn app_sequence(from: u64, to: u64) -> Vec<Message> {
    vec![
        // first MsgApp is a full message (no previous one)
        msg_app(from, to, 2, 2, 10, vec![entry(11, 2, 5), entry(12, 2, 0)], 9),
        // continues: Index == 12, LogTerm == Term == 2 -> msgAppEntries
        msg_app(from, to, 2, 2, 12, vec![entry(13, 2, 100)], 11),
        msg_app(from, to, 2, 2, 13, vec![entry(14, 2, 3), entry(15, 2, 3), entry(16, 2, 3)], 13),
        // heartbeat-like empty append with matching index
        msg_app(from, to, 2, 2, 16, vec![], 16),
        // term changes: full message again
        msg_app(from, to, 3, 2, 16, vec![entry(17, 3, 4)], 16),
        msg_app(from, to, 3, 3, 17, vec![entry(18, 3, 4)], 17),
    ]
}

fn other_messages(from: u64, to: u64) -> Vec<Message> {
    vec![
        Message { typ: MessageType::MsgHeartbeat, from, to, term: 3, commit: 17, ..Default::default() },
        Message { typ: MessageType::MsgHeartbeatResp, from, to, term: 3, ..Default::default() },
        Message { typ: MessageType::MsgVote, from, to, term: 4, log_term: 3, index: 18, ..Default::default() },
        Message { typ: MessageType::MsgAppResp, from, to, term: 3, index: 18, reject: true, reject_hint: 4, ..Default::default() },
        Message { typ: MessageType::MsgProp, from, to, entries: vec![entry(0, 0, 9)], ..Default::default() },
    ]
}

fn snap_message(from: u64, to: u64, size: usize) -> Message {
    Message {
        typ: MessageType::MsgSnap,
        from,
        to,
        term: 3,
        snapshot: Snapshot {
            data: Some((0..size).map(|i| (i * 31 % 251) as u8).collect()),
            metadata: SnapshotMetadata {
                conf_state: ConfState { nodes: vec![1, 2, 3], learners: vec![4], ..Default::default() },
                index: 250,
                term: 3,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------------
// raw HTTP helpers

struct RawResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl RawResp {
    fn h(&self, k: &str) -> &str {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).unwrap_or("")
    }
}

fn raw_request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> RawResp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut req = format!("{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n", method, path, port);
    for (k, v) in headers {
        req.push_str(&format!("{}: {}\r\n", k, v));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    s.write_all(req.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut br = BufReader::new(s);
    let mut line = String::new();
    br.read_line(&mut line).unwrap();
    let status: u16 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut headers = Vec::new();
    loop {
        let mut l = String::new();
        br.read_line(&mut l).unwrap();
        let l = l.trim_end().to_string();
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':').unwrap();
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let chunked = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
    let mut body = Vec::new();
    if chunked {
        quorum_raft::rafthttp::http::ChunkedReader::new(&mut br).read_to_end(&mut body).unwrap();
    } else {
        br.read_to_end(&mut body).unwrap();
    }
    RawResp { status, headers, body: String::from_utf8_lossy(&body).to_string() }
}

fn good_headers(from: u64, to: u64) -> Vec<(String, String)> {
    vec![
        ("X-Server-From".into(), format!("{:x}", from)),
        ("X-Server-Version".into(), "3.3.13".into()),
        ("X-Min-Cluster-Version".into(), "3.0.0".into()),
        ("X-Etcd-Cluster-ID".into(), format!("{:x}", CID)),
        ("X-Raft-To".into(), format!("{:x}", to)),
    ]
}

fn hdr_refs(h: &[(String, String)]) -> Vec<(&str, &str)> {
    h.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
}

// ---------------------------------------------------------------------------------------------

/// A Go transport streams to a raw client playing the Rust peer; the recorded bytes are decoded
/// by the Rust codecs and re-encoded to the identical bytes.
#[test]
fn recorded_go_streams_replay_byte_identically() {
    if no_go_oracle() {
        return;
    }
    let (go_id, rust_id) = (1u64, 2u64);
    let mut go = GoNode::start(go_id, CID);
    // the "Rust" peer's pipeline endpoint: a recording listener for the POSTs Go makes
    let rec = TcpListener::bind("127.0.0.1:0").unwrap();
    let rec_port = rec.local_addr().unwrap().port();
    let posts: Arc<Mutex<Vec<(String, String, Vec<(String, String)>, Vec<u8>)>>> = Arc::default();
    {
        let posts = posts.clone();
        std::thread::spawn(move || {
            for c in rec.incoming() {
                let c = match c {
                    Ok(c) => c,
                    Err(_) => break,
                };
                let posts = posts.clone();
                std::thread::spawn(move || {
                    let mut br = BufReader::new(c.try_clone().unwrap());
                    let mut w = c;
                    loop {
                        let head = match quorum_raft::rafthttp::http::read_request_head(&mut br) {
                            Ok(Some(h)) => h,
                            _ => return,
                        };
                        let body = quorum_raft::rafthttp::http::read_body(&mut br, &head.headers).unwrap();
                        let post = head.method == "POST";
                        posts.lock().unwrap().push((head.method.clone(), head.path.clone(), head.headers.0.clone(), body));
                        let resp: &[u8] = if post { b"HTTP/1.1 204 No Content\r\n\r\n" } else { b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n" };
                        w.write_all(resp).unwrap();
                    }
                });
            }
        });
    }
    go.cmd(&format!("addpeer {:x} http://127.0.0.1:{}", rust_id, rec_port));
    std::thread::sleep(Duration::from_millis(300));

    // the raw client: both streams
    let open = |ep: &str| -> (BufReader<TcpStream>, TcpStream) {
        let mut s = TcpStream::connect(("127.0.0.1", go.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut req = format!("GET {}/{:x} HTTP/1.1\r\nHost: x\r\n", ep, rust_id);
        for (k, v) in good_headers(rust_id, go_id) {
            req.push_str(&format!("{}: {}\r\n", k, v));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).unwrap();
        let mut br = BufReader::new(s.try_clone().unwrap());
        let head = quorum_raft::rafthttp::http::read_response_head(&mut br).unwrap();
        assert_eq!(head.status, 200, "stream GET {}", ep);
        assert_eq!(head.headers.get("X-Server-Version"), "3.3.13");
        assert_eq!(head.headers.get("X-Etcd-Cluster-ID"), "1000");
        assert!(head.headers.get("Transfer-Encoding").contains("chunked"));
        (br, s)
    };
    let (v2_br, _v2_s) = open("/raft/stream/msgapp");
    let (msg_br, _msg_s) = open("/raft/stream/message");
    std::thread::sleep(Duration::from_millis(300));

    let apps = app_sequence(go_id, rust_id);
    for m in &apps {
        go.send(m);
    }
    let others = other_messages(go_id, rust_id);
    for m in &others {
        go.send(m);
    }
    let snap = snap_message(go_id, rust_id, 200_000);
    go.send(&snap);

    // read the msgappv2 stream payload bytes: decode the framing while recording
    struct Tee<R: Read> {
        r: R,
        rec: Arc<Mutex<Vec<u8>>>,
    }
    impl<R: Read> Read for Tee<R> {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            let n = self.r.read(b)?;
            self.rec.lock().unwrap().extend_from_slice(&b[..n]);
            Ok(n)
        }
    }
    let rec_v2: Arc<Mutex<Vec<u8>>> = Arc::default();
    let mut v2 = Tee { r: quorum_raft::rafthttp::http::ChunkedReader::new(v2_br), rec: rec_v2.clone() };
    let mut dec = MsgAppV2Decoder::new(rust_id, go_id);
    let mut got = Vec::new();
    while got.len() < apps.len() {
        let m = dec.decode(&mut v2).unwrap();
        if is_link_heartbeat_message(&m) {
            got.push(m);
            continue;
        }
        got.push(m);
    }
    let got_real: Vec<&Message> = got.iter().filter(|m| !is_link_heartbeat_message(m)).collect();
    assert_eq!(got_real.len(), apps.len());
    for (g, e) in got_real.iter().zip(apps.iter()) {
        assert_eq!(g.marshal(), e.marshal(), "decoded msgappv2 message differs");
    }
    // re-encode and compare with the recorded bytes
    let mut enc = MsgAppV2Encoder::default();
    let mut out = Vec::new();
    for m in &got {
        enc.encode(&mut out, m).unwrap();
    }
    let recorded = rec_v2.lock().unwrap().clone();
    assert_eq!(hex_enc(&out), hex_enc(&recorded), "msgappv2 re-encoding differs from the Go stream");
    // the stream really used the compact form for the continuing messages
    assert!(recorded.iter().filter(|b| **b == MSG_TYPE_APP_ENTRIES).count() >= 1);

    // the message stream
    let rec_m: Arc<Mutex<Vec<u8>>> = Arc::default();
    let mut ms = Tee { r: quorum_raft::rafthttp::http::ChunkedReader::new(msg_br), rec: rec_m.clone() };
    let mut mdec = MessageDecoder;
    let mut mgot = Vec::new();
    // MsgApp may not be on this stream; MsgHeartbeat, MsgHeartbeatResp, MsgVote, MsgAppResp, MsgProp are
    while mgot.len() < others.len() {
        mgot.push(mdec.decode(&mut ms).unwrap());
    }
    for (g, e) in mgot.iter().zip(others.iter()) {
        assert_eq!(g.marshal(), e.marshal());
    }
    let mut menc = MessageEncoder;
    let mut mout = Vec::new();
    for m in &mgot {
        menc.encode(&mut mout, m).unwrap();
    }
    assert_eq!(hex_enc(&mout), hex_enc(&rec_m.lock().unwrap()), "message stream re-encoding differs");

    // the snapshot went through the pipeline POST
    assert!(wait_for(Duration::from_secs(10), || posts.lock().unwrap().iter().any(|p| p.0 == "POST")), "no pipeline POST from Go");
    let (_, path, h, body) = posts.lock().unwrap().iter().find(|p| p.0 == "POST").cloned().unwrap();
    assert_eq!(path, "/raft");
    // Go's own stream dials toward us carry the same header set the Rust reader sends
    let gets: Vec<_> = posts.lock().unwrap().iter().filter(|p| p.0 == "GET").cloned().collect();
    assert!(gets.iter().any(|g| g.1 == "/raft/stream/msgapp/1") && gets.iter().any(|g| g.1 == "/raft/stream/message/1"), "{:?}", gets.iter().map(|g| &g.1).collect::<Vec<_>>());
    let gh = quorum_raft::rafthttp::http::Headers(gets[0].2.clone());
    assert_eq!((gh.get("X-Server-From"), gh.get("X-Raft-To"), gh.get("X-Etcd-Cluster-ID"), gh.get("X-Server-Version"), gh.get("X-Min-Cluster-Version")), ("1", "2", "1000", "3.3.13", "3.0.0"));
    assert_eq!(body, snap.marshal(), "pipeline body is the marshalled MsgSnap");
    let hh = quorum_raft::rafthttp::http::Headers(h);
    assert_eq!(hh.get("X-Server-From"), "1");
    assert_eq!(hh.get("X-Server-Version"), "3.3.13");
    assert_eq!(hh.get("X-Min-Cluster-Version"), "3.0.0");
    assert_eq!(hh.get("X-Etcd-Cluster-ID"), "1000");
    assert_eq!(hh.get("Content-Type"), "application/protobuf");
    assert_eq!(hh.get("X-PeerURLs"), "", "the oracle node set no Transport.URLs");
    let st = go.collect_until(Duration::from_secs(3), |g| g.iter().any(|l| l.starts_with("SNAP")));
    assert!(st.iter().any(|l| l == "SNAP 2 1"), "Go reports snapshot finish: {:?}", st);
}

/// The same requests against the Go handlers and ours: status, body and the headers a peer reads.
#[test]
fn http_error_responses_match_go() {
    if no_go_oracle() {
        return;
    }
    let mut go = GoNode::start(1, CID);
    go.cmd("addpeer 2 http://127.0.0.1:1");
    go.cmd("removed 3");
    let raft = Arc::new(TestRaft::default());
    raft.removed.lock().unwrap().push(3);
    let tr = Transport::new(1, CID, raft.clone());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let rport = l.local_addr().unwrap().port();
    let srv = tr.serve(l).unwrap();
    tr.add_peer(2, &["http://127.0.0.1:1".to_string()]);
    std::thread::sleep(Duration::from_millis(500));

    let mut cases: Vec<(String, &str, String, Vec<(String, String)>)> = Vec::new();
    let base = |from: u64, to: u64| good_headers(from, to);
    let with = |mut h: Vec<(String, String)>, k: &str, v: &str| {
        h.retain(|(a, _)| a != k);
        if !v.is_empty() {
            h.push((k.to_string(), v.to_string()));
        }
        h
    };
    cases.push(("stream: wrong method".into(), "POST", "/raft/stream/msgapp/2".into(), base(2, 1)));
    cases.push(("stream: cluster id mismatch".into(), "GET", "/raft/stream/msgapp/2".into(), with(base(2, 1), "X-Etcd-Cluster-ID", "2000")));
    cases.push(("stream: no cluster id".into(), "GET", "/raft/stream/msgapp/2".into(), with(base(2, 1), "X-Etcd-Cluster-ID", "")));
    cases.push(("stream: remote too old".into(), "GET", "/raft/stream/msgapp/2".into(), with(base(2, 1), "X-Server-Version", "2.9.0")));
    cases.push(("stream: remote is 2.0 (no version header)".into(), "GET", "/raft/stream/msgapp/2".into(), with(with(base(2, 1), "X-Server-Version", ""), "X-Min-Cluster-Version", "")));
    cases.push(("stream: local too old".into(), "GET", "/raft/stream/msgapp/2".into(), with(base(2, 1), "X-Min-Cluster-Version", "3.4.0")));
    cases.push(("stream: bad path".into(), "GET", "/raft/stream/nope/2".into(), base(2, 1)));
    cases.push(("stream: bad from".into(), "GET", "/raft/stream/msgapp/zz".into(), base(2, 1)));
    cases.push(("stream: removed member".into(), "GET", "/raft/stream/msgapp/3".into(), base(3, 1)));
    cases.push(("stream: unknown sender".into(), "GET", "/raft/stream/message/9".into(), base(9, 1)));
    cases.push(("stream: wrong X-Raft-To".into(), "GET", "/raft/stream/message/2".into(), base(2, 7)));
    cases.push(("pipeline: wrong method".into(), "GET", "/raft".into(), base(2, 1)));
    cases.push(("pipeline: cluster id mismatch".into(), "POST", "/raft".into(), with(base(2, 1), "X-Etcd-Cluster-ID", "2000")));
    cases.push(("pipeline: garbage body".into(), "POST", "/raft".into(), base(2, 1)));
    cases.push(("snapshot: wrong method".into(), "GET", "/raft/snapshot".into(), base(2, 1)));
    cases.push(("unknown path".into(), "GET", "/nope".into(), base(2, 1)));
    cases.push(("probing".into(), "GET", "/raft/probing".into(), vec![]));
    for (name, method, path, h) in cases {
        let body: &[u8] = if name.contains("garbage") { &[0xff, 0xff, 0xff, 0xff, 0x0f] } else { b"" };
        let g = raw_request(go.port, method, &path, &hdr_refs(&h), body);
        let r = raw_request(rport, method, &path, &hdr_refs(&h), body);
        assert_eq!(r.status, g.status, "{}: status", name);
        if name == "probing" {
            assert!(r.body.contains("\"OK\":true") && g.body.contains("\"OK\":true"));
            continue;
        }
        assert_eq!(r.body, g.body, "{}: body", name);
        for k in ["X-Etcd-Cluster-ID", "X-Server-Version", "Allow", "Content-Type", "X-Content-Type-Options"] {
            assert_eq!(r.h(k), g.h(k), "{}: header {}", name, k);
        }
    }
    srv.stop();
    tr.stop();
}

/// A Rust and a Go transport in one cluster, messages both ways over streams and pipeline.
#[test]
fn rust_and_go_transports_exchange_messages_both_ways() {
    if no_go_oracle() {
        return;
    }
    let (go_id, rust_id) = (1u64, 2u64);
    let mut go = GoNode::start(go_id, CID);
    let raft = Arc::new(TestRaft::default());
    let tr = Transport::new(rust_id, CID, raft.clone());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let rport = l.local_addr().unwrap().port();
    let srv = tr.serve(l).unwrap();
    tr.add_peer(go_id, &[go.url()]);
    go.cmd(&format!("addpeer {:x} http://127.0.0.1:{}", rust_id, rport));
    // wait for the streams to be up on both sides
    assert!(wait_for(Duration::from_secs(15), || tr.active_since(go_id).is_some()), "rust side never became active");
    go.cmd("sleep 1000");
    std::thread::sleep(Duration::from_millis(1500));

    // Rust -> Go
    let to_go: Vec<Message> = app_sequence(rust_id, go_id).into_iter().chain(other_messages(rust_id, go_id)).collect();
    tr.send(&to_go);
    let big = snap_message(rust_id, go_id, 3_000_000);
    tr.send(&[big.clone()]);
    let want = to_go.len() + 1;
    let lines = go.collect_until(Duration::from_secs(20), |g| g.iter().filter(|l| l.starts_with("RECV")).count() >= want);
    let mut got_hex: Vec<String> = lines.iter().filter_map(|l| l.strip_prefix("RECV ").map(|s| s.to_string())).collect();
    assert_eq!(got_hex.len(), want, "Go received {:?}", lines.iter().map(|l| &l[..l.len().min(60)]).collect::<Vec<_>>());
    // per stream the order is preserved: MsgApp in order
    let apps: Vec<String> = got_hex.iter().filter(|h| Message::unmarshal(&hex_dec(h)).unwrap().typ == MessageType::MsgApp).cloned().collect();
    let exp_apps: Vec<String> = app_sequence(rust_id, go_id).iter().map(|m| hex_enc(&m.marshal())).collect();
    assert_eq!(apps, exp_apps, "MsgApp order or content through the Rust msgappv2 encoder");
    let mut exp_all: Vec<String> = to_go.iter().chain(std::iter::once(&big)).map(|m| hex_enc(&m.marshal())).collect();
    exp_all.sort();
    got_hex.sort();
    assert_eq!(got_hex, exp_all);
    assert!(raft.snaps.lock().unwrap().contains(&(go_id, SnapshotStatus::Finish)), "snapshot status reported");

    // Go -> Rust
    let to_rust: Vec<Message> = app_sequence(go_id, rust_id).into_iter().chain(other_messages(go_id, rust_id)).collect();
    for m in &to_rust {
        go.send(m);
    }
    let big2 = snap_message(go_id, rust_id, 3_000_000);
    go.send(&big2);
    assert!(wait_for(Duration::from_secs(20), || raft.got.lock().unwrap().len() >= to_rust.len() + 1), "rust received {}", raft.got.lock().unwrap().len());
    let got = raft.got.lock().unwrap().clone();
    let apps: Vec<Vec<u8>> = got.iter().filter(|m| m.typ == MessageType::MsgApp).map(|m| m.marshal()).collect();
    let exp: Vec<Vec<u8>> = app_sequence(go_id, rust_id).iter().map(|m| m.marshal()).collect();
    assert_eq!(apps, exp);
    let mut g: Vec<String> = got.iter().map(|m| hex_enc(&m.marshal())).collect();
    let mut e: Vec<String> = to_rust.iter().chain(std::iter::once(&big2)).map(|m| hex_enc(&m.marshal())).collect();
    g.sort();
    e.sort();
    assert_eq!(g, e);
    assert_eq!(tr.active_peers(), 1);

    // the Go side marks the Rust node as removed: its stream GET gets 410 and ErrorC fires
    let errc = tr.error_chan();
    go.cmd(&format!("removed {:x}", rust_id));
    // streams re-dial after the current one drops: force it by stopping the Go node's peer
    go.cmd(&format!("removepeer {:x}", rust_id));
    let r = errc.recv_timeout(Duration::from_secs(20));
    assert_eq!(r, Ok(TransportError::MemberRemoved), "Rust notices it was removed");
    srv.stop();
    tr.stop();
}

/// What the Go peer does when the Rust side answers with errors: a Go node dials a Rust server
/// that reports the Go node as removed (410) and Rust ErrorC / status behaviours against fakes.
#[test]
fn go_peer_acts_on_rust_error_responses() {
    if no_go_oracle() {
        return;
    }
    // Go node 1 whose peer 2 is a Rust transport that considers 1 removed
    let mut go = GoNode::start(1, CID);
    let raft = Arc::new(TestRaft::default());
    raft.removed.lock().unwrap().push(1);
    let tr = Transport::new(2, CID, raft.clone());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let rport = l.local_addr().unwrap().port();
    let srv = tr.serve(l).unwrap();
    tr.add_peer(1, &[go.url()]);
    go.cmd(&format!("addpeer 2 http://127.0.0.1:{}", rport));
    let lines = go.collect_until(Duration::from_secs(20), |g| g.iter().any(|l| l.starts_with("ERRC")));
    assert!(
        lines.iter().any(|l| l == "ERRC the member has been permanently removed from the cluster"),
        "Go ErrorC after the Rust 410: {:?}",
        lines
    );
    srv.stop();
    tr.stop();
}

/// Rust client against canned error responses.
#[test]
fn rust_client_reacts_to_post_errors() {
    for (status, body, want_removed) in [(403u16, "", true), (412, "cluster ID mismatch\n", false), (412, "incompatible version\n", false), (500, "x\n", false)] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let c = match c {
                    Ok(c) => c,
                    Err(_) => break,
                };
                std::thread::spawn(move || {
                    let mut br = BufReader::new(c.try_clone().unwrap());
                    let mut w = c;
                    while let Ok(Some(h)) = quorum_raft::rafthttp::http::read_request_head(&mut br) {
                        let _ = quorum_raft::rafthttp::http::read_body(&mut br, &h.headers);
                        let resp = format!("HTTP/1.1 {} X\r\nX-Etcd-Cluster-ID: 2000\r\nContent-Length: {}\r\n\r\n{}", status, body.len(), body);
                        if w.write_all(resp.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let raft = Arc::new(TestRaft::default());
        let tr = Transport::new(2, CID, raft.clone());
        let errc = tr.error_chan();
        // a remote has only the pipeline: no stream readers to interfere
        tr.add_remote(1, &[format!("http://127.0.0.1:{}", port)]);
        tr.send(&[Message { typ: MessageType::MsgHeartbeat, from: 2, to: 1, ..Default::default() }]);
        if want_removed {
            assert_eq!(errc.recv_timeout(Duration::from_secs(10)), Ok(TransportError::MemberRemoved));
        } else {
            assert!(wait_for(Duration::from_secs(10), || raft.unreach.lock().unwrap().contains(&1)), "unreachable after {} {:?}", status, body);
            assert!(errc.try_recv().is_err());
        }
        tr.stop();
    }
}

#[test]
fn urls_and_peer_bookkeeping() {
    let raft = Arc::new(TestRaft::default());
    let tr = Transport::new(1, CID, raft);
    tr.add_peer(2, &["http://127.0.0.1:1".to_string()]);
    assert!(tr.has_peer(2));
    assert_eq!(tr.active_peers(), 0);
    assert!(tr.active_since(2).is_none());
    tr.update_peer(2, &["http://127.0.0.1:2".to_string()]);
    tr.remove_peer(2);
    assert!(!tr.has_peer(2));
    // unreachable messages to an unknown id are dropped silently
    tr.send(&[Message { typ: MessageType::MsgVote, from: 1, to: 9, ..Default::default() }]);
    tr.stop();
    let _: HashMap<u8, u8> = HashMap::new();
}

/// Random MsgApp sequences (continuations, term changes, empty and large entries) through the Go
/// msgappv2 encoder; the Rust decoder reads them back and the Rust encoder reproduces the bytes.
#[test]
fn random_msgapp_streams_match_go_encoder() {
    if no_go_oracle() {
        return;
    }
    let (go_id, rust_id) = (1u64, 2u64);
    let mut go = GoNode::start(go_id, CID);
    go.cmd(&format!("addpeer {:x} http://127.0.0.1:1", rust_id));
    std::thread::sleep(Duration::from_millis(200));
    let mut s = TcpStream::connect(("127.0.0.1", go.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let mut req = format!("GET /raft/stream/msgapp/{:x} HTTP/1.1\r\nHost: x\r\n", rust_id);
    for (k, v) in good_headers(rust_id, go_id) {
        req.push_str(&format!("{}: {}\r\n", k, v));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut br = BufReader::new(s.try_clone().unwrap());
    let head = quorum_raft::rafthttp::http::read_response_head(&mut br).unwrap();
    assert_eq!(head.status, 200);
    std::thread::sleep(Duration::from_millis(300));

    let mut x = 0x1234_5678_9abc_def1u64;
    let mut rnd = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let (mut term, mut index) = (1u64, 0u64);
    let mut msgs = Vec::new();
    for _ in 0..400 {
        if rnd(6) == 0 {
            term += rnd(2) + 1;
        }
        let n = rnd(5) as usize;
        let size = if rnd(20) == 0 { 70_000 } else { rnd(40) as usize };
        let ents: Vec<Entry> = (0..n).map(|i| entry(index + 1 + i as u64, term, size)).collect();
        // mostly continuations (Index == last sent index, LogTerm == Term)
        let log_term = if rnd(8) == 0 { term - 1 } else { term };
        let idx = if rnd(10) == 0 { index.saturating_sub(1) } else { index };
        let commit = rnd(index + 1);
        msgs.push(msg_app(go_id, rust_id, term, log_term, idx, ents, commit));
        index += n as u64;
    }
    // writer thread: the Go node only reads stdin while we read its stream
    let stdin = go.stdin_handle();
    let to_send = msgs.clone();
    let t = std::thread::spawn(move || {
        let mut g = stdin.lock().unwrap();
        for m in &to_send {
            writeln!(g, "send {}", hex_enc(&m.marshal())).unwrap();
        }
        g.flush().unwrap();
    });
    let rec: Arc<Mutex<Vec<u8>>> = Arc::default();
    struct Tee<R: Read> {
        r: R,
        rec: Arc<Mutex<Vec<u8>>>,
    }
    impl<R: Read> Read for Tee<R> {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            let n = self.r.read(b)?;
            self.rec.lock().unwrap().extend_from_slice(&b[..n]);
            Ok(n)
        }
    }
    let mut rd = Tee { r: quorum_raft::rafthttp::http::ChunkedReader::new(br), rec: rec.clone() };
    let mut dec = MsgAppV2Decoder::new(rust_id, go_id);
    let mut got = Vec::new();
    let mut real = 0;
    while real < msgs.len() {
        let m = dec.decode(&mut rd).unwrap();
        if !is_link_heartbeat_message(&m) {
            real += 1;
        }
        got.push(m);
    }
    t.join().unwrap();
    let mut enc = MsgAppV2Encoder::default();
    let mut out = Vec::new();
    for m in &got {
        enc.encode(&mut out, m).unwrap();
    }
    assert_eq!(hex_enc(&out), hex_enc(&rec.lock().unwrap()), "re-encoded stream differs from Go's");
    let got_real: Vec<Vec<u8>> = got.iter().filter(|m| !is_link_heartbeat_message(m)).map(|m| m.marshal()).collect();
    let exp: Vec<Vec<u8>> = msgs.iter().map(|m| m.marshal()).collect();
    // the compact form does not carry messages that merely look like continuations unchanged:
    // it is only used when the receiver reconstructs the same message
    assert_eq!(got_real, exp);
    // and the Rust encoder on the original messages yields the same bytes as Go's stream
    let mut enc2 = MsgAppV2Encoder::default();
    let mut out2 = Vec::new();
    for m in &msgs {
        enc2.encode(&mut out2, m).unwrap();
    }
    let hb_free: Vec<u8> = out2;
    // (Go's stream carries link heartbeats whenever it idles for a heartbeat interval, which
    // depends on timing: compare against the stream without them; the encoder state is not
    // touched by a heartbeat)
    let mut enc3 = MsgAppV2Encoder::default();
    let mut out_no_hb = Vec::new();
    for m in got.iter().filter(|m| !is_link_heartbeat_message(m)) {
        enc3.encode(&mut out_no_hb, m).unwrap();
    }
    assert_eq!(hex_enc(&hb_free), hex_enc(&out_no_hb), "Rust encoder on the source messages");
}

/// A newcomer (no peers) learns the Go node only from `X-PeerURLs` (Quorum's `setLocalAddress`
/// sets `Transport.URLs`): the Rust transport adds a remote from the header and can answer.
#[test]
fn newcomer_answers_through_remote_from_peer_urls_header() {
    if no_go_oracle() {
        return;
    }
    let (go_id, rust_id) = (1u64, 2u64);
    let mut go = GoNode::start(go_id, CID);
    let raft = Arc::new(TestRaft::default());
    let tr = Transport::new(rust_id, CID, raft.clone());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let rport = l.local_addr().unwrap().port();
    let srv = tr.serve(l).unwrap();
    go.cmd(&format!("urls {}", go.url()));
    go.cmd(&format!("addpeer {:x} http://127.0.0.1:{}", rust_id, rport));
    // Go -> Rust: the stream dial (404, sender not found) and the pipeline carry X-PeerURLs
    let m1 = Message { typ: MessageType::MsgApp, from: go_id, to: rust_id, term: 2, log_term: 1, index: 5, commit: 4, entries: vec![entry(6, 2, 7)], ..Default::default() };
    go.send(&m1);
    assert!(wait_for(Duration::from_secs(15), || !raft.got.lock().unwrap().is_empty()), "Go message did not reach the newcomer");
    assert_eq!(raft.got.lock().unwrap()[0].marshal(), m1.marshal());
    assert!(!tr.has_peer(go_id), "a remote is not a peer");
    // Rust -> Go through the remote
    let m2 = Message { typ: MessageType::MsgAppResp, from: rust_id, to: go_id, term: 2, index: 6, ..Default::default() };
    tr.send(&[m2.clone()]);
    let lines = go.collect_until(Duration::from_secs(15), |g| g.iter().any(|l| l.starts_with("RECV")));
    assert!(lines.iter().any(|l| l == &format!("RECV {}", hex_enc(&m2.marshal()))), "{:?}", lines);
    // a snapshot to a remote also goes through (it is how a newcomer gets its state)
    let big = snap_message(rust_id, go_id, 100_000);
    tr.send(&[big.clone()]);
    let lines = go.collect_until(Duration::from_secs(15), |g| g.iter().any(|l| l.starts_with("RECV") && l.len() > 100_000));
    assert!(lines.iter().any(|l| l == &format!("RECV {}", hex_enc(&big.marshal()))));
    srv.stop();
    tr.stop();
}

/// The reverse: a Go newcomer (no peers) and a Rust node that advertises its URL.
#[test]
fn go_newcomer_answers_through_remote_from_rust_peer_urls_header() {
    if no_go_oracle() {
        return;
    }
    let (go_id, rust_id) = (3u64, 1u64);
    let mut go = GoNode::start(go_id, CID);
    let raft = Arc::new(TestRaft::default());
    let tr = Transport::new(rust_id, CID, raft.clone());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let rport = l.local_addr().unwrap().port();
    let srv = tr.serve(l).unwrap();
    tr.set_urls(vec![format!("http://127.0.0.1:{}", rport)]);
    tr.add_peer(go_id, &[go.url()]);
    // Rust -> Go: the Go server adds a remote for 1 from X-PeerURLs
    let m1 = Message { typ: MessageType::MsgHeartbeat, from: rust_id, to: go_id, term: 2, ..Default::default() };
    tr.send(&[m1.clone()]);
    let lines = go.collect_until(Duration::from_secs(15), |g| g.iter().any(|l| l.starts_with("RECV")));
    assert!(lines.iter().any(|l| l == &format!("RECV {}", hex_enc(&m1.marshal()))), "{:?}", lines);
    // Go -> Rust through its remote
    let m2 = Message { typ: MessageType::MsgHeartbeatResp, from: go_id, to: rust_id, term: 2, ..Default::default() };
    go.send(&m2);
    assert!(wait_for(Duration::from_secs(15), || raft.got.lock().unwrap().iter().any(|m| m.marshal() == m2.marshal())), "remote reply did not arrive");
    srv.stop();
    tr.stop();
}
