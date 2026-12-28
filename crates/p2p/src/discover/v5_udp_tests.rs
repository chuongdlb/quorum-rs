//! Port of `p2p/discover/v5_udp_test.go`.

use super::node::DNode;
use super::table_tests::{fill_table, nodes_at_distance};
use super::v4_lookup_tests::{check_lookup_results, check_nodes_equal, PreminedTestnet};
use super::v4_udp::RESP_TIMEOUT;
use super::v4_udp_tests::DgramPipe;
use super::v5_udp::{listen_v5, listen_v5_with_codec, pack_nodes, UdpV5};
use super::v5wire::{self, CodecV5, Nonce, Packet, Whoareyou};
use super::{canon_ip, Config, DiscError, TokioUdp, UdpConn, ValidSchemesForTesting};
use crate::enode::{self, dist_cmp, LocalNode, Node, DB, ID};
use crate::enr::{self, Record};
use quorum_crypto::{generate_key, PrivateKey};
use quorum_rlp::{RawValue, RlpDecodable, RlpEncodable};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// The last log lines of the process (shared by the tests that run in it), kept in memory so a
/// watchdog expiry can print them even when nobody asked for logging.
static LOG_RING: std::sync::Mutex<std::collections::VecDeque<String>> = std::sync::Mutex::new(std::collections::VecDeque::new());
const LOG_RING_LINES: usize = 200;

/// Installs the in-memory ring buffer (and, with P2P_TEST_LOG set, also stderr) as the log handler.
fn init_test_log() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let fmtr = quorum_log::terminal_format(false);
        let ring = quorum_log::func_handler(move |r| {
            let line = String::from_utf8_lossy(&fmtr.format(r)).trim_end().to_string();
            let mut q = LOG_RING.lock().unwrap();
            if q.len() >= LOG_RING_LINES {
                q.pop_front();
            }
            q.push_back(line);
            Ok(())
        });
        let h = if std::env::var("P2P_TEST_LOG").is_ok() { quorum_log::multi_handler(vec![ring, quorum_log::stderr_handler()]) } else { ring };
        quorum_log::root().set_handler(h);
    });
}

/// What a test registers for the watchdog to describe on expiry.
#[derive(Default)]
struct WatchTargets {
    udps: Vec<UdpV5>,
    pipes: Vec<Arc<DgramPipe>>,
}

/// Runs `f` for at most 60 s. On expiry (a hang seen once in ~55 runs of the discv5 lookup tests,
/// all tokio workers idle) it prints the state of every registered transport (packet pipeline
/// counters, routing table, active calls with their timers, call queues), of the datagram pipes
/// and the last 200 log lines, then fails the test.
async fn with_watchdog<T>(label: &str, targets: Arc<std::sync::Mutex<WatchTargets>>, f: impl std::future::Future<Output = T>) -> T {
    // (P2P_WATCHDOG_SECS lowers the limit, to see the dump)
    let limit: u64 = std::env::var("P2P_WATCHDOG_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    match tokio::time::timeout(Duration::from_secs(limit), f).await {
        Ok(v) => v,
        Err(_) => {
            let (udps, pipes) = {
                let t = targets.lock().unwrap();
                (t.udps.clone(), t.pipes.clone())
            };
            let mut out = format!("WATCHDOG: {label} did not finish within {limit} s\n");
            for u in &udps {
                out.push_str(&u.debug_dump().await);
            }
            for p in &pipes {
                out.push_str(&format!("{}\n", p.debug()));
            }
            out.push_str("last log lines:\n");
            for l in LOG_RING.lock().unwrap().iter() {
                out.push_str(l);
                out.push('\n');
            }
            eprintln!("{out}");
            panic!("{label}: watchdog expired after {limit} s (state dump above)");
        }
    }
}

fn start_localhost_v5(bootnodes: Vec<Node>) -> impl std::future::Future<Output = UdpV5> {
    async move {
        let key = generate_key();
        let db = Arc::new(DB::new_memory());
        let ln = Arc::new(LocalNode::new(db, key.clone()));
        let sock = TokioUdp::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let realaddr = UdpConn::local_addr(&sock);
        ln.set_static_ip(realaddr.ip());
        ln.set_fallback_udp(realaddr.port());
        listen_v5(Arc::new(sock), ln, Config { private_key: Some(key), bootnodes, ..Default::default() }).unwrap()
    }
}

/// Real sockets, real crypto: this test checks end-to-end connectivity for UDPv5.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_lookup_e2e() {
    init_test_log();
    let targets = Arc::new(std::sync::Mutex::new(WatchTargets::default()));
    with_watchdog("udpv5_lookup_e2e", targets.clone(), udpv5_lookup_e2e_body(targets.clone())).await
}

async fn udpv5_lookup_e2e_body(targets: Arc<std::sync::Mutex<WatchTargets>>) {
    const N: usize = 5;
    let mut nodes: Vec<UdpV5> = vec![];
    for _ in 0..N {
        let bootnodes = if !nodes.is_empty() { vec![nodes[0].self_node()] } else { vec![] };
        let n = start_localhost_v5(bootnodes).await;
        targets.lock().unwrap().udps.push(n.clone());
        nodes.push(n);
    }
    let last = nodes[N - 1].clone();
    let target = nodes[crate::discover::table_tests::TestRng::new().intn(N - 2)].self_node();

    // It is expected that all nodes can be found. (The Go test lists all N nodes including the
    // looking-up node itself, which the lookup never returns; Go's checkNodesEqual silently
    // accepts a length mismatch, so the test passes there. Here the expectation is exact: all
    // nodes except `last`.)
    let mut expected: Vec<Node> = nodes[..N - 1].iter().map(|n| n.self_node()).collect();
    expected.sort_by(|a, b| dist_cmp(&target.id(), &a.id(), &b.id()).cmp(&0));

    // Wait for the small network to converge (every table knows all other nodes), asking the
    // nodes whose table is still incomplete to refresh: a node's one-shot startup refresh may
    // run before the nodes started after it exist, and the periodic refresh is 30 min away.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while nodes.iter().any(|n| n.table().len() < N - 1) && tokio::time::Instant::now() < deadline {
        // nodes[0] is the bootnode: every other node pings it on startup, so its table
        // fills without a refresh (and its own first refresh waits out the 1 s empty-table
        // slowdown).
        for n in nodes.iter().skip(1) {
            if n.table().len() < N - 1 {
                n.table().refresh().await;
            }
        }
        if nodes.iter().all(|n| n.table().len() >= N - 1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Do the lookup.
    let results = tokio::time::timeout(Duration::from_secs(60), last.lookup(target.id())).await.expect("lookup timed out");
    if let Err(e) = check_nodes_equal(&results, &expected) {
        panic!("lookup returned wrong results: {e}");
    }
    for n in &nodes {
        n.close().await;
    }
}

// ---- the test framework ------------------------------------------------------------------

#[derive(RlpEncodable, RlpDecodable)]
struct TestCodecFrame {
    node_id: Vec<u8>,
    auth_tag: Vec<u8>,
    ptype: u8,
    packet: RawValue,
}

#[derive(RlpEncodable, RlpDecodable)]
struct UnknownBody {
    nonce: Vec<u8>,
}

#[derive(RlpEncodable, RlpDecodable)]
struct WhoareyouBody {
    challenge_data: Vec<u8>,
    nonce: Vec<u8>,
    id_nonce: Vec<u8>,
    record_seq: u64,
}

/// Go `testCodec`: the packet encoding used by protocol tests. This codec does not perform
/// encryption.
struct TestCodec {
    id: ID,
    ctr: u64,
}

impl TestCodec {
    fn encode_frame(&mut self, p: &Packet) -> (Vec<u8>, Nonce) {
        self.ctr += 1;
        let mut auth_tag = [0u8; 12];
        auth_tag[..8].copy_from_slice(&self.ctr.to_be_bytes());
        let penc = match p {
            Packet::Unknown(u) => quorum_rlp::encode(&UnknownBody { nonce: u.nonce.to_vec() }),
            Packet::Whoareyou(w) => quorum_rlp::encode(&WhoareyouBody {
                challenge_data: w.challenge_data.clone(),
                nonce: w.nonce.to_vec(),
                id_nonce: w.id_nonce.to_vec(),
                record_seq: w.record_seq,
            }),
            p => p.encode_body().unwrap(),
        };
        let frame = quorum_rlp::encode(&TestCodecFrame { node_id: self.id.0.to_vec(), auth_tag: auth_tag.to_vec(), ptype: p.kind(), packet: RawValue(penc) });
        (frame, auth_tag)
    }
}

fn decode_frame(input: &[u8]) -> Result<(TestCodecFrame, Packet), v5wire::Error> {
    let frame: TestCodecFrame = quorum_rlp::decode(input).map_err(|e| v5wire::Error::Other(format!("invalid frame: {e}")))?;
    let p = match frame.ptype {
        v5wire::UNKNOWN_PACKET => {
            let b: UnknownBody = quorum_rlp::decode(&frame.packet.0).map_err(|e| v5wire::Error::Other(e.to_string()))?;
            Packet::Unknown(v5wire::Unknown { nonce: b.nonce.try_into().map_err(|_| v5wire::Error::Other("bad nonce".into()))? })
        }
        v5wire::WHOAREYOU_PACKET => {
            let b: WhoareyouBody = quorum_rlp::decode(&frame.packet.0).map_err(|e| v5wire::Error::Other(e.to_string()))?;
            Packet::Whoareyou(Whoareyou {
                challenge_data: b.challenge_data,
                nonce: b.nonce.try_into().map_err(|_| v5wire::Error::Other("bad nonce".into()))?,
                id_nonce: b.id_nonce.try_into().map_err(|_| v5wire::Error::Other("bad id nonce".into()))?,
                record_seq: b.record_seq,
                ..Default::default()
            })
        }
        k => v5wire::decode_message(k, &frame.packet.0)?,
    };
    Ok((frame, p))
}

impl CodecV5 for TestCodec {
    fn encode(&mut self, _id: &ID, _addr: &str, p: &mut Packet, _c: Option<&Whoareyou>) -> Result<(Vec<u8>, Nonce), v5wire::Error> {
        Ok(self.encode_frame(p))
    }

    fn decode(&mut self, input: &mut [u8], _addr: &str) -> (ID, Result<(Option<Node>, Packet), v5wire::Error>) {
        match decode_frame(input) {
            Err(e) => (ID::default(), Err(e)),
            Ok((frame, p)) => {
                let mut id = ID::default();
                id.0.copy_from_slice(&frame.node_id);
                (id, Ok((None, p)))
            }
        }
    }
}

/// Go `udpV5Test`: runs the UDPv5 transport on a virtual socket and allows testing outgoing
/// packets.
struct UdpV5Test {
    pipe: Arc<DgramPipe>,
    table: super::Table,
    db: Arc<DB>,
    udp: UdpV5,
    remotekey: PrivateKey,
    remoteaddr: SocketAddr,
    nodes_by_id: HashMap<ID, Arc<LocalNode>>,
    nodes_by_ip: HashMap<IpAddr, Arc<LocalNode>>,
}

impl UdpV5Test {
    async fn new() -> UdpV5Test {
        UdpV5Test::new_watched(None).await
    }

    /// `new`, registering the transport and pipe with a watchdog before the wait for the initial
    /// refresh (a hang there would otherwise leave the watchdog with nothing to describe).
    async fn new_watched(targets: Option<&Arc<std::sync::Mutex<WatchTargets>>>) -> UdpV5Test {
        UdpV5Test::new_inner(targets, true).await
    }

    async fn new_inner(targets: Option<&Arc<std::sync::Mutex<WatchTargets>>>, wait_init: bool) -> UdpV5Test {
        let pipe = DgramPipe::new();
        let localkey = generate_key();
        let db = Arc::new(DB::new_memory());
        let ln = Arc::new(LocalNode::new(db.clone(), localkey.clone()));
        ln.set_static_ip(IpAddr::from([10, 0, 0, 1]));
        ln.set(&enr::Udp(30303));
        let codec = Box::new(TestCodec { id: ln.id(), ctr: 0 });
        let udp = listen_v5_with_codec(
            pipe.clone(),
            ln.clone(),
            Config { private_key: Some(localkey), valid_schemes: Some(Arc::new(ValidSchemesForTesting)), ..Default::default() },
            codec,
        )
        .unwrap();
        let table = udp.table().clone();
        if let Some(t) = targets {
            let mut t = t.lock().unwrap();
            t.udps.push(udp.clone());
            t.pipes.push(pipe.clone());
        }
        let mut nodes_by_id = HashMap::new();
        nodes_by_id.insert(ln.id(), ln);
        // Wait for initial refresh so the table doesn't send unexpected findnode.
        if wait_init {
            table.inner.init_done.wait().await;
        }
        UdpV5Test { pipe, table, db, udp, remotekey: generate_key(), remoteaddr: "10.0.1.99:30303".parse().unwrap(), nodes_by_id, nodes_by_ip: HashMap::new() }
    }

    /// Handles a packet as if it had been sent to the transport.
    async fn packet_in(&mut self, packet: Packet) {
        let (key, addr) = (self.remotekey.clone(), self.remoteaddr);
        self.packet_in_from(&key, addr, packet).await
    }

    /// Handles a packet as if it had been sent to the transport by the key/endpoint.
    async fn packet_in_from(&mut self, key: &PrivateKey, addr: SocketAddr, packet: Packet) {
        let ln = self.get_node(key, addr);
        let mut codec = TestCodec { id: ln.id(), ctr: 0 };
        let (enc, _) = codec.encode_frame(&packet);
        if self.udp.dispatch_read_packet(addr, enc).await {
            // unblock UDPv5.dispatch
            let _ = self.udp.inner_read_next().await;
        }
    }

    /// Ensures the test knows about a node at the given endpoint.
    fn get_node(&mut self, key: &PrivateKey, addr: SocketAddr) -> Arc<LocalNode> {
        let id = super::v4wire::encode_pubkey(&key.public_key()).id();
        let ln = self
            .nodes_by_id
            .entry(id)
            .or_insert_with(|| {
                let db = Arc::new(DB::new_memory());
                let ln = Arc::new(LocalNode::new(db, key.clone()));
                ln.set_static_ip(addr.ip());
                ln.set(&enr::Udp(addr.port()));
                ln
            })
            .clone();
        self.nodes_by_ip.insert(canon_ip(addr.ip()), ln.clone());
        ln
    }

    /// Go `waitPacketOut`: waits for the next output packet. Returns None if the pipe closed.
    async fn wait_packet_out(&self) -> Option<(Packet, SocketAddr, Nonce)> {
        let (to, data) = match self.pipe.receive().await {
            Err(DiscError::Closed) => return None,
            Err(DiscError::Timeout) => panic!("timed out waiting for packet"),
            Err(e) => panic!("{e}"),
            Ok(r) => r,
        };
        assert!(self.nodes_by_ip.contains_key(&canon_ip(to.ip())), "attempt to send to non-existing node {to}");
        let (frame, p) = decode_frame(&data).unwrap_or_else(|e| panic!("sent packet decode error: {e}"));
        let mut tag = [0u8; 12];
        tag.copy_from_slice(&frame.auth_tag);
        Some((p, to, tag))
    }

    async fn expect_nodes(&self, want_req_id: &[u8], want_total: u8, want_nodes: &[Node]) {
        let mut node_set: HashMap<ID, Record> = want_nodes.iter().map(|n| (n.id(), n.record())).collect();
        loop {
            let (p, _, _) = self.wait_packet_out().await.expect("pipe closed");
            let Packet::Nodes(p) = p else { panic!("expected NODES, got {}", p.name()) };
            assert_eq!(p.req_id, want_req_id, "wrong request ID in response");
            assert!(p.nodes.len() <= 3, "too many nodes in response");
            assert_eq!(p.total, want_total, "wrong total response count");
            for record in &p.nodes {
                let n = Node::new(enode::valid_schemes_for_testing(), record).unwrap();
                let want = node_set.get(&n.id()).unwrap_or_else(|| panic!("unexpected node in response: {n}"));
                assert_eq!(quorum_rlp::encode(record), quorum_rlp::encode(want), "wrong record in response: {n}");
                node_set.remove(&n.id());
            }
            if node_set.is_empty() {
                return;
            }
        }
    }

    async fn close(&self) {
        self.udp.close().await;
        self.db.close();
        for (id, n) in &self.nodes_by_id {
            if *id != self.udp.self_node().id() {
                n.database().close();
            }
        }
        let n = self.pipe.queue_len();
        assert_eq!(n, 0, "{n} unmatched UDP packets in queue");
    }
}

fn nodes_to_records(nodes: &[Node]) -> Vec<Record> {
    nodes.iter().map(|n| n.record()).collect()
}

fn ping_with_id(req_id: &[u8]) -> Packet {
    Packet::Ping(v5wire::Ping { req_id: req_id.to_vec(), enr_seq: 0 })
}

// This test checks that incoming PING calls are handled correctly.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_ping_handling() {
    let mut test = UdpV5Test::new().await;
    test.packet_in(ping_with_id(b"foo")).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Pong(p) = p else { panic!("expected PONG") };
    assert_eq!(p.req_id, b"foo", "wrong request ID in response");
    assert_eq!(p.enr_seq, test.table.self_node().seq(), "wrong ENR sequence number in response");
    test.close().await;
}

// This test checks that incoming 'unknown' packets trigger the handshake.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_unknown_packet() {
    let mut test = UdpV5Test::new().await;
    let mut nonce = [0u8; 12];
    nonce[..3].copy_from_slice(&[1, 2, 3]);
    let check = |p: Whoareyou, want_seq: u64| {
        assert_eq!(p.nonce, nonce, "wrong nonce in WHOAREYOU");
        assert_ne!(p.id_nonce, [0u8; 16], "all zero ID nonce");
        assert_eq!(p.record_seq, want_seq, "wrong record seq in WHOAREYOU");
    };

    // Unknown packet from unknown node.
    test.packet_in(Packet::Unknown(v5wire::Unknown { nonce })).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Whoareyou(w) = p else { panic!("expected WHOAREYOU") };
    check(w, 0);

    // Make node known.
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let n = test.get_node(&k, a).node();
    test.table.add_seen_node(DNode::wrap(&n));

    test.packet_in(Packet::Unknown(v5wire::Unknown { nonce })).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Whoareyou(w) = p else { panic!("expected WHOAREYOU") };
    check(w, n.seq());
    test.close().await;
}

// This test checks that incoming FINDNODE calls are handled correctly.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_findnode_handling() {
    let mut test = UdpV5Test::new().await;

    // Create test nodes and insert them into the table.
    let self_id = test.table.self_node().id();
    let nodes253 = nodes_at_distance(&self_id, 253, 10);
    let nodes249 = nodes_at_distance(&self_id, 249, 4);
    let nodes248 = nodes_at_distance(&self_id, 248, 10);
    for ns in [&nodes253, &nodes249, &nodes248] {
        let w: Vec<DNode> = ns.iter().map(DNode::wrap).collect();
        fill_table(&test.table, &w);
    }
    let fnode = |id: u8, d: Vec<usize>| Packet::Findnode(v5wire::Findnode { req_id: vec![id], distances: d });

    // Requesting with distance zero should return the node's own record.
    test.packet_in(fnode(0, vec![0])).await;
    test.expect_nodes(&[0], 1, &[test.udp.self_node()]).await;

    // Requesting with distance > 256 shouldn't crash.
    test.packet_in(fnode(1, vec![4234098])).await;
    test.expect_nodes(&[1], 1, &[]).await;

    // Requesting with empty distance list shouldn't crash either.
    test.packet_in(fnode(2, vec![])).await;
    test.expect_nodes(&[2], 1, &[]).await;

    // This request gets no nodes because the corresponding bucket is empty.
    test.packet_in(fnode(3, vec![254])).await;
    test.expect_nodes(&[3], 1, &[]).await;

    // This request gets all the distance-253 nodes.
    test.packet_in(fnode(4, vec![253])).await;
    test.expect_nodes(&[4], 4, &nodes253).await;

    // This request gets all the distance-249 nodes and some more at 248 because the bucket at
    // 249 is not full.
    test.packet_in(fnode(5, vec![249, 248])).await;
    let mut nodes = nodes249.clone();
    nodes.extend_from_slice(&nodes248[..10]);
    test.expect_nodes(&[5], 5, &nodes).await;
    test.close().await;
}

// This test checks that outgoing PING calls work.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_ping_call() {
    let mut test = UdpV5Test::new().await;
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let remote = test.get_node(&k, a).node();

    // This ping times out.
    let (udp, r2) = (test.udp.clone(), remote.clone());
    let done = tokio::spawn(async move { udp.ping(&r2).await });
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    assert!(matches!(p, Packet::Ping(_)));
    assert_eq!(done.await.unwrap(), Err(DiscError::Timeout), "want errTimeout");

    // This ping works.
    let (udp, r2) = (test.udp.clone(), remote.clone());
    let done = tokio::spawn(async move { udp.ping(&r2).await });
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Ping(p) = p else { panic!("expected PING") };
    test.packet_in_from(&k, a, Packet::Pong(v5wire::Pong { req_id: p.req_id, ..Default::default() })).await;
    done.await.unwrap().unwrap();

    // This ping gets a reply from the wrong endpoint.
    let (udp, r2) = (test.udp.clone(), remote.clone());
    let done = tokio::spawn(async move { udp.ping(&r2).await });
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Ping(p) = p else { panic!("expected PING") };
    let wrong_addr: SocketAddr = "33.44.55.22:10101".parse().unwrap();
    test.packet_in_from(&k, wrong_addr, Packet::Pong(v5wire::Pong { req_id: p.req_id, ..Default::default() })).await;
    assert_eq!(done.await.unwrap(), Err(DiscError::Timeout), "want errTimeout for reply from wrong IP");
    test.close().await;
}

// This test checks that outgoing FINDNODE calls work and multiple NODES replies are
// aggregated.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_findnode_call() {
    let mut test = UdpV5Test::new().await;

    // Launch the request:
    let distances = vec![230usize];
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let remote = test.get_node(&k, a).node();
    let nodes = nodes_at_distance(&remote.id(), distances[0] as i32, 8);
    let (udp, r2, d2) = (test.udp.clone(), remote.clone(), distances.clone());
    let done = tokio::spawn(async move { udp.findnode(&r2, &d2).await });

    // Serve the responses:
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Findnode(p) = p else { panic!("expected FINDNODE") };
    assert_eq!(p.distances, distances, "wrong distances in request");
    test.packet_in(Packet::Nodes(v5wire::Nodes { req_id: p.req_id.clone(), total: 2, nodes: nodes_to_records(&nodes[..4]) })).await;
    test.packet_in(Packet::Nodes(v5wire::Nodes { req_id: p.req_id.clone(), total: 2, nodes: nodes_to_records(&nodes[4..]) })).await;

    // Check results:
    let (response, err) = done.await.unwrap();
    assert_eq!(err, None, "unexpected error");
    assert_eq!(response.len(), nodes.len(), "wrong nodes in response");
    for (g, w) in response.iter().zip(&nodes) {
        assert_eq!(quorum_rlp::encode(&g.record()), quorum_rlp::encode(&w.record()), "wrong nodes in response");
    }
    test.close().await;
}

// This test checks that pending calls are re-sent when a handshake happens.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_call_resend() {
    let mut test = UdpV5Test::new().await;
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let remote = test.get_node(&k, a).node();
    let mut dones = vec![];
    for _ in 0..2 {
        let (udp, r2) = (test.udp.clone(), remote.clone());
        dones.push(tokio::spawn(async move { udp.ping(&r2).await }));
    }

    // Ping answered by WHOAREYOU.
    let (p, _, nonce) = test.wait_packet_out().await.unwrap();
    assert!(matches!(p, Packet::Ping(_)));
    test.packet_in(Packet::Whoareyou(Whoareyou { nonce, ..Default::default() })).await;
    // Ping should be re-sent.
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Ping(p) = p else { panic!("expected PING") };
    test.packet_in(Packet::Pong(v5wire::Pong { req_id: p.req_id, ..Default::default() })).await;
    // Answer the other ping.
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Ping(p) = p else { panic!("expected PING") };
    test.packet_in(Packet::Pong(v5wire::Pong { req_id: p.req_id, ..Default::default() })).await;
    for d in dones {
        d.await.unwrap().expect("unexpected ping error");
    }
    test.close().await;
}

// This test ensures we don't allow multiple rounds of WHOAREYOU for a single call.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_multiple_handshake_rounds() {
    let mut test = UdpV5Test::new().await;
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let remote = test.get_node(&k, a).node();
    let (udp, r2) = (test.udp.clone(), remote.clone());
    let done = tokio::spawn(async move { udp.ping(&r2).await });

    // Ping answered by WHOAREYOU.
    let (_, _, nonce) = test.wait_packet_out().await.unwrap();
    test.packet_in(Packet::Whoareyou(Whoareyou { nonce, ..Default::default() })).await;
    // Ping answered by WHOAREYOU again.
    let (_, _, nonce) = test.wait_packet_out().await.unwrap();
    test.packet_in(Packet::Whoareyou(Whoareyou { nonce, ..Default::default() })).await;
    assert_eq!(done.await.unwrap(), Err(DiscError::Timeout), "unexpected ping error");
    test.close().await;
}

// This test checks that calls with n replies may take up to n * respTimeout.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_call_timeout_reset() {
    let mut test = UdpV5Test::new().await;

    // Launch the request:
    let distance = 230usize;
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let remote = test.get_node(&k, a).node();
    let nodes = nodes_at_distance(&remote.id(), distance as i32, 8);
    let (udp, r2) = (test.udp.clone(), remote.clone());
    let done = tokio::spawn(async move { udp.findnode(&r2, &[distance]).await });

    // Serve two responses, slowly.
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Findnode(p) = p else { panic!("expected FINDNODE") };
    tokio::time::sleep(RESP_TIMEOUT - Duration::from_millis(50)).await;
    test.packet_in(Packet::Nodes(v5wire::Nodes { req_id: p.req_id.clone(), total: 2, nodes: nodes_to_records(&nodes[..4]) })).await;
    tokio::time::sleep(RESP_TIMEOUT - Duration::from_millis(50)).await;
    test.packet_in(Packet::Nodes(v5wire::Nodes { req_id: p.req_id.clone(), total: 2, nodes: nodes_to_records(&nodes[4..]) })).await;
    let (_, err) = done.await.unwrap();
    assert_eq!(err, None, "unexpected error");
    test.close().await;
}

// This test checks that TALKREQ calls the registered handler function.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_talk_handling() {
    let mut test = UdpV5Test::new().await;
    let recv_message: Arc<std::sync::Mutex<Option<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(None));
    let rm = recv_message.clone();
    test.udp.register_talk_handler(
        "test",
        Arc::new(move |_id, _addr, message| {
            *rm.lock().unwrap() = Some(message.to_vec());
            Some(b"test response".to_vec())
        }),
    );

    // Successful case:
    test.packet_in(Packet::TalkRequest(v5wire::TalkRequest { req_id: b"foo".to_vec(), protocol: "test".into(), message: b"test request".to_vec() })).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::TalkResponse(p) = p else { panic!("expected TALKRESP") };
    assert_eq!(p.req_id, b"foo", "wrong request ID in response");
    assert_eq!(p.message, b"test response", "wrong talk response message");
    assert_eq!(recv_message.lock().unwrap().as_deref(), Some(&b"test request"[..]), "wrong message received in handler");

    // Check that empty response is returned for unregistered protocols.
    *recv_message.lock().unwrap() = None;
    test.packet_in(Packet::TalkRequest(v5wire::TalkRequest { req_id: b"2".to_vec(), protocol: "wrong".into(), message: b"test request".to_vec() })).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::TalkResponse(p) = p else { panic!("expected TALKRESP") };
    assert_eq!(p.req_id, b"2", "wrong request ID in response");
    assert!(p.message.is_empty(), "wrong talk response message");
    assert!(recv_message.lock().unwrap().is_none(), "handler was called for wrong protocol");
    test.close().await;
}

// This test checks that outgoing TALKREQ calls work.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_talk_request() {
    let mut test = UdpV5Test::new().await;
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let remote = test.get_node(&k, a).node();

    // This request times out.
    let (udp, r2) = (test.udp.clone(), remote.clone());
    let done = tokio::spawn(async move { udp.talk_request(&r2, "test", b"test request").await });
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    assert!(matches!(p, Packet::TalkRequest(_)));
    assert_eq!(done.await.unwrap(), Err(DiscError::Timeout), "want errTimeout");

    // This request works.
    let (udp, r2) = (test.udp.clone(), remote.clone());
    let done = tokio::spawn(async move { udp.talk_request(&r2, "test", b"test request").await });
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::TalkRequest(p) = p else { panic!("expected TALKREQ") };
    assert_eq!(p.protocol, "test", "wrong protocol ID in talk request");
    assert_eq!(p.message, b"test request", "wrong message talk request");
    test.packet_in_from(&k, a, Packet::TalkResponse(v5wire::TalkResponse { req_id: p.req_id, message: b"test response".to_vec() })).await;
    assert_eq!(done.await.unwrap().unwrap(), b"test response");
    test.close().await;
}

// This test checks that lookup works.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_lookup() {
    init_test_log();
    let targets = Arc::new(std::sync::Mutex::new(WatchTargets::default()));
    with_watchdog("udpv5_lookup", targets.clone(), udpv5_lookup_body(targets.clone())).await
}

async fn udpv5_lookup_body(targets: Arc<std::sync::Mutex<WatchTargets>>) {
    let mut test = UdpV5Test::new_watched(Some(&targets)).await;
    let tn = PreminedTestnet::lookup_testnet();

    // Lookup on empty table returns no nodes.
    let results = test.udp.lookup(tn.target.id()).await;
    assert!(results.is_empty(), "lookup on empty table returned {} results", results.len());

    // Ensure the tester knows all nodes in lookupTestnet by IP.
    for (d, nn) in tn.dists.iter().enumerate() {
        for (i, key) in nn.iter().enumerate() {
            let n = tn.node(d, i);
            test.get_node(key, SocketAddr::new(n.ip().unwrap(), n.udp()));
        }
    }

    // Seed table with initial node.
    let initial = tn.node(256, 0);
    fill_table(&test.table, &[DNode::wrap(&initial)]);

    // Start the lookup.
    let udp = test.udp.clone();
    let target = tn.target.id();
    let result = tokio::spawn(async move {
        let r = udp.lookup(target).await;
        udp.close().await;
        r
    });

    // Answer lookup packets.
    let mut asked: HashSet<ID> = HashSet::new();
    while let Some((p, to, _)) = test.wait_packet_out().await {
        let (recipient, key) = tn.node_by_addr(&to);
        match p {
            Packet::Ping(p) => {
                test.packet_in_from(&key, to, Packet::Pong(v5wire::Pong { req_id: p.req_id, ..Default::default() })).await;
            }
            Packet::Findnode(p) => {
                assert!(asked.insert(recipient.id()), "Asked node {} twice", recipient.id());
                let nodes = tn.neighbors_at_distances(&recipient, &p.distances, 16);
                for resp in pack_nodes(&p.req_id, &nodes) {
                    test.packet_in_from(&key, to, Packet::Nodes(resp)).await;
                }
            }
            _ => {}
        }
    }

    // Verify result nodes.
    let results = result.await.unwrap();
    check_lookup_results(&tn, &results);
    test.close().await;
}

// This test checks the local node can be utilised to set key-values.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_local_node() {
    let node = start_localhost_v5(vec![]).await;
    let local_nd = node.local_node().clone();

    // set value in node's local record
    let test_val = b"ABCD".to_vec();
    local_nd.set(&enr::BytesEntry::new("testing", test_val.clone()));

    // retrieve the value from self to make sure it matches.
    let mut out = enr::BytesEntry::new("testing", vec![]);
    node.self_node().load(&mut out).expect("could not load value from record");
    assert_eq!(out.value, test_val);
    node.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv5_ping_with_ipv4_mapped_address() {
    let mut test = UdpV5Test::new().await;

    let raw_ip = std::net::Ipv4Addr::new(0xFF, 0x12, 0x33, 0xE5);
    test.remoteaddr = SocketAddr::new(IpAddr::V6(raw_ip.to_ipv6_mapped()), 0);
    let (k, a) = (test.remotekey.clone(), test.remoteaddr);
    let remote = test.get_node(&k, a).node();

    // This handler will truncate the ipv4-mapped in ipv6 address.
    test.udp.handle_ping(&v5wire::Ping { req_id: vec![], enr_seq: 1 }, remote.id(), test.remoteaddr).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Pong(p) = p else { panic!("expected PONG") };
    assert_ne!(p.to_ip.len(), 16, "Received untruncated ip address");
    assert_eq!(p.to_ip.len(), 4, "Received ip address with incorrect length");
    assert_eq!(p.to_ip, raw_ip.octets().to_vec(), "Received incorrect ip address");
    test.close().await;
}

// A packet that is injected while the transport closes must not leave the injector waiting for
// the read token for ever. Go closes `readNextCh` when `dispatch` returns, which releases the
// test's `<-readNextCh`; the Rust port had no such release, and its dispatch dropped the token
// when the close signal was ready too (the select picks a ready branch at random). This was the
// hang of `udpv5_lookup` seen once in ~55 runs under load: the lookup finished (and closed the
// transport) while the test was still injecting the last NODES reply.
//
// `after_handle_delay_us` holds dispatch between handling the packet and arming the next read,
// the window the close has to hit under load; the test closes inside it.
#[tokio::test(flavor = "multi_thread")]
async fn udpv5_packet_in_racing_close_does_not_hang() {
    init_test_log();
    let hung = {
        let mut hung = 0;
        for _ in 0..40 {
            let mut test = UdpV5Test::new_inner(None, false).await;
            test.udp.inner.after_handle_delay_us.store(20_000, std::sync::atomic::Ordering::Relaxed);
            let udp = test.udp.clone();
            let closer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                udp.close().await;
            });
            // the PONG for nothing: handled (and ignored) by dispatch, which is then held for 20 ms
            if tokio::time::timeout(Duration::from_secs(3), test.packet_in(Packet::Pong(v5wire::Pong { req_id: b"x".to_vec(), ..Default::default() }))).await.is_err() {
                hung += 1;
            }
            closer.await.unwrap();
            test.db.close();
        }
        hung
    };
    assert_eq!(hung, 0, "{hung} of 40 injections never returned: the read token was lost on close");
}
