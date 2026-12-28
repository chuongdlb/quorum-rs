//! Port of `p2p/discover/v4_udp_test.go`.

use super::node::{DNode, UdpAddr};
use super::table::{NodesByDistance, BUCKET_SIZE};
use super::table_tests::{fill_table, TestRng};
use super::v4_udp::{listen_v4, node_to_rpc, UdpV4};
use super::v4wire::{self, Packet, Pubkey};
use super::{Config, DiscError, ReadPacket, UdpConn};
use crate::enode::{self, new_v4, LocalNode, Node, DB};
use crate::enr;
use crate::util::{BoxFuture, Signal};
use quorum_crypto::{generate_key, PrivateKey};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, Notify};

pub(crate) fn future_exp() -> u64 {
    (SystemTime::now() + Duration::from_secs(10 * 3600)).duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn test_target() -> Pubkey {
    let mut p = Pubkey([0; 64]);
    for i in 0..16 {
        p.0[i] = (i % 2) as u8;
    }
    p
}

fn ep(ip: [u8; 4], udp: u16, tcp: u16) -> v4wire::Endpoint {
    v4wire::Endpoint { ip: ip.to_vec(), udp, tcp }
}

fn test_remote() -> v4wire::Endpoint {
    ep([1, 1, 1, 1], 1, 2)
}
fn test_local_announced() -> v4wire::Endpoint {
    ep([2, 2, 2, 2], 3, 4)
}
fn test_local() -> SocketAddr {
    "3.3.3.3:5".parse().unwrap()
}

/// Go `dgramPipe`: a fake UDP socket that queues all sent datagrams.
pub(crate) struct DgramPipe {
    st: Mutex<(VecDeque<(SocketAddr, Vec<u8>)>, bool)>,
    notify: Notify,
    closing: Signal,
}

impl DgramPipe {
    pub(crate) fn new() -> Arc<DgramPipe> {
        Arc::new(DgramPipe { st: Mutex::new((VecDeque::new(), false)), notify: Notify::new(), closing: Signal::new() })
    }

    /// Not in Go: queue length and flags, for the watchdog dump of the discv5 tests.
    pub(crate) fn debug(&self) -> String {
        let st = self.st.lock().unwrap();
        format!("pipe: {} datagrams queued, flag={} closing={}", st.0.len(), st.1, self.closing.is_fired())
    }

    pub(crate) async fn receive(&self) -> Result<(SocketAddr, Vec<u8>), DiscError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let notified = self.notify.notified();
            {
                let mut st = self.st.lock().unwrap();
                if st.1 {
                    return Err(DiscError::Closed);
                }
                if let Some(p) = st.0.pop_front() {
                    return Ok(p);
                }
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep_until(deadline) => return Err(DiscError::Timeout),
            }
        }
    }
}

impl DgramPipe {
    pub(crate) fn queue_len(&self) -> usize {
        self.st.lock().unwrap().0.len()
    }

    /// Like `UdpTest::wait_packet_out`, for use without a `UdpTest`: `None` once closed.
    pub(crate) async fn receive_packet(&self) -> Result<Option<(Packet, SocketAddr, Vec<u8>)>, DiscError> {
        match self.receive().await {
            Err(DiscError::Closed) => Ok(None),
            Err(e) => Err(e),
            Ok((to, data)) => {
                let (p, _, hash) = v4wire::decode(&data).unwrap_or_else(|e| panic!("sent packet decode error: {}", e.err));
                Ok(Some((p, to, hash)))
            }
        }
    }
}

impl UdpConn for DgramPipe {
    fn read_from_udp<'a>(&'a self, _buf: &'a mut [u8]) -> BoxFuture<'a, io::Result<(usize, SocketAddr)>> {
        // ReadFromUDP just hangs until the pipe is closed.
        Box::pin(async move {
            self.closing.wait().await;
            Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"))
        })
    }

    fn write_to_udp<'a>(&'a self, b: &'a [u8], addr: SocketAddr) -> BoxFuture<'a, io::Result<usize>> {
        Box::pin(async move {
            let mut st = self.st.lock().unwrap();
            if st.1 {
                return Err(io::Error::other("closed"));
            }
            st.0.push_back((addr, b.to_vec()));
            self.notify.notify_waiters();
            self.notify.notify_one();
            Ok(b.len())
        })
    }

    fn close(&self) -> io::Result<()> {
        let mut st = self.st.lock().unwrap();
        if !st.1 {
            self.closing.fire();
            st.1 = true;
        }
        self.notify.notify_waiters();
        Ok(())
    }

    fn local_addr(&self) -> SocketAddr {
        test_local()
    }
}

pub(crate) struct UdpTest {
    pub pipe: Arc<DgramPipe>,
    pub table: super::Table,
    pub db: Arc<DB>,
    pub ln: Arc<LocalNode>,
    pub udp: UdpV4,
    pub sent: Vec<Vec<u8>>,
    pub remotekey: PrivateKey,
    pub remoteaddr: SocketAddr,
}

impl UdpTest {
    pub(crate) async fn new() -> UdpTest {
        let pipe = DgramPipe::new();
        let localkey = generate_key();
        let db = Arc::new(DB::new_memory());
        let ln = Arc::new(LocalNode::new(db.clone(), localkey.clone()));
        let udp = listen_v4(pipe.clone(), ln.clone(), Config { private_key: Some(localkey), ..Default::default() }).unwrap();
        let table = udp.table().clone();
        // Wait for initial refresh so the table doesn't send unexpected findnode.
        table.inner.init_done.wait().await;
        UdpTest { pipe, table, db, ln, udp, sent: vec![], remotekey: generate_key(), remoteaddr: "10.0.1.99:30303".parse().unwrap() }
    }

    pub(crate) async fn close(&self) {
        self.udp.close().await;
        self.db.close();
    }

    /// Handles a packet as if it had been sent to the transport.
    async fn packet_in(&mut self, want_error: Option<DiscError>, data: Packet) {
        let (key, addr) = (self.remotekey.clone(), self.remoteaddr);
        self.packet_in_from(want_error, &key, addr, data).await
    }

    /// Handles a packet as if it had been sent to the transport by the key/endpoint.
    async fn packet_in_from(&mut self, want_error: Option<DiscError>, key: &PrivateKey, addr: SocketAddr, data: Packet) {
        let (enc, _) = v4wire::encode(key, &data).unwrap_or_else(|e| panic!("{} encode error: {e}", data.name()));
        self.sent.push(enc.clone());
        let got = self.udp.handle_packet(addr, &enc).await.err();
        assert_eq!(got, want_error, "error mismatch");
    }

    /// Encodes `data` signed by `key` and hands it to the transport (Go `packetInFrom` with a nil
    /// expected error); usable from a task that does not own the `UdpTest`.
    pub(crate) async fn inject(udp: &UdpV4, key: &PrivateKey, addr: SocketAddr, data: Packet) {
        let (enc, _) = v4wire::encode(key, &data).unwrap();
        if let Err(e) = udp.handle_packet(addr, &enc).await {
            panic!("error mismatch: got {e:?}, want nil");
        }
    }

    /// Waits for a packet to be sent by the transport.
    async fn wait_packet_out(&self) -> Option<(Packet, SocketAddr, Vec<u8>)> {
        match self.pipe.receive().await {
            Err(DiscError::Closed) => None,
            Err(e) => panic!("packet receive error: {e}"),
            Ok((to, data)) => {
                let (p, _, hash) = v4wire::decode(&data).unwrap_or_else(|e| panic!("sent packet decode error: {}", e.err));
                Some((p, to, hash))
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_packet_errors() {
    let mut test = UdpTest::new().await;
    test.packet_in(Some(DiscError::Expired), Packet::Ping(v4wire::Ping { from: test_remote(), to: test_local_announced(), version: 4, ..Default::default() })).await;
    test.packet_in(Some(DiscError::UnsolicitedReply), Packet::Pong(v4wire::Pong { reply_tok: vec![], expiration: future_exp(), ..Default::default() })).await;
    test.packet_in(Some(DiscError::UnknownNode), Packet::Findnode(v4wire::Findnode { expiration: future_exp(), ..Default::default() })).await;
    test.packet_in(Some(DiscError::UnsolicitedReply), Packet::Neighbors(v4wire::Neighbors { expiration: future_exp(), ..Default::default() })).await;
    test.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_ping_timeout() {
    let test = UdpTest::new().await;
    let key = generate_key();
    let toaddr: SocketAddr = "1.2.3.4:2222".parse().unwrap();
    let node = new_v4(&key.public_key(), Some(toaddr.ip()), 0, toaddr.port());
    let r = test.udp.ping_seq(&node).await;
    assert_eq!(r, Err(DiscError::Timeout), "expected timeout error");
    test.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_response_timeouts() {
    let test = UdpTest::new().await;
    let mut rng = TestRng::new();
    let n_reqs = 200;
    let mut n_timeouts = 0;
    // The Go test uses arbitrary packet types above and below 128; the Rust Packet enum has
    // the six real kinds, so requests for kinds 1, 3, 5 (never answered) must time out and
    // requests for 2, 4, 6 get a reply within the window.
    let mut waiting = Vec::new();
    for i in 0..n_reqs {
        let ptype = (rng.intn(6) + 1) as u8;
        let mut from = enode::ID::default();
        from.0[24..].copy_from_slice(&(i as u64).to_be_bytes());
        let p = test.udp.pending(from, None, ptype, Box::new(|_| (true, true))).await;
        if ptype % 2 == 1 {
            n_timeouts += 1;
            waiting.push((false, p));
        } else {
            let udp = test.udp.clone();
            let delay = Duration::from_millis(rng.intn(60) as u64);
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let pkt = match ptype {
                    2 => Packet::Pong(Default::default()),
                    4 => Packet::Neighbors(Default::default()),
                    _ => Packet::EnrResponse(Default::default()),
                };
                assert!(udp.handle_reply(from, None, pkt).await, "not matched: type {ptype}");
            });
            waiting.push((true, p));
        }
        tokio::time::sleep(Duration::from_millis(rng.intn(30) as u64)).await;
    }

    // Check that all timeouts were delivered and that the rest got nil errors.
    let (mut timeouts_recv, mut nil) = (0, 0);
    for (reply_expected, p) in waiting {
        let (r, _) = tokio::time::timeout(Duration::from_secs(20), p.wait()).await.expect("exceeded recv deadline");
        if reply_expected {
            assert_eq!(r, Ok(()), "got non-nil error on nilErr");
            nil += 1;
        } else {
            assert_eq!(r, Err(DiscError::Timeout), "got non-timeout error on timeoutErr");
            timeouts_recv += 1;
        }
    }
    assert_eq!(timeouts_recv, n_timeouts, "wrong number of timeout errors received");
    assert_eq!(nil, n_reqs - n_timeouts, "wrong number of successful replies");
    test.close().await;
}

// Go's addReplyMatcher channel is unbuffered: pending() must not return until loop_ has
// queued the matcher, so a reply to a request sent right after it is matched. With an
// unbounded add queue and a random select! the reply could be handled first and rejected
// as unsolicited.
#[tokio::test]
async fn udpv4_pending_registered_before_reply() {
    let test = UdpTest::new().await;
    let mut from = enode::ID::default();
    from.0[0] = 7;
    for i in 0..100 {
        let p = test.udp.pending(from, None, v4wire::PONG_PACKET, Box::new(|_| (true, true))).await;
        assert!(test.udp.handle_reply(from, None, Packet::Pong(Default::default())).await, "reply {i} not matched");
        let (r, reply) = p.wait().await;
        assert_eq!(r, Ok(()), "reply {i} error");
        assert!(reply.is_some(), "reply {i} missing");
    }
    test.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_findnode_timeout() {
    let test = UdpTest::new().await;
    let toaddr = UdpAddr::from("1.2.3.4:2222".parse::<SocketAddr>().unwrap());
    let mut toid = enode::ID::default();
    toid.0[..4].copy_from_slice(&[1, 2, 3, 4]);
    let mut target = Pubkey([0; 64]);
    target.0[..4].copy_from_slice(&[4, 5, 6, 7]);
    let r = test.udp.findnode(toid, toaddr, target).await;
    assert_eq!(r.map(|v| v.len()), Err(DiscError::Timeout), "expected timeout error and empty result");
    test.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_findnode() {
    let mut test = UdpTest::new().await;

    // put a few nodes into the table. their exact distribution shouldn't matter much,
    // although we need to take care not to overflow any bucket.
    let mut nodes = NodesByDistance::new(test_target().id());
    let mut live: HashSet<enode::ID> = HashSet::new();
    let num_candidates = 2 * BUCKET_SIZE;
    for i in 0..num_candidates {
        let key = generate_key();
        let ip = IpAddr::from([10, 13, 0, i as u8]);
        let mut n = DNode::wrap(&new_v4(&key.public_key(), Some(ip), 0, 2000));
        // Ensure half of table content isn't verified live yet.
        if i > num_candidates / 2 {
            n.liveness_checks = 1;
            live.insert(n.id());
        }
        nodes.push(n, num_candidates);
    }
    fill_table(&test.table, &nodes.entries);

    // ensure there's a bond with the test node, findnode won't be accepted otherwise.
    let remote_id = v4wire::encode_pubkey(&test.remotekey.public_key()).id();
    test.db.update_last_pong_received(&remote_id, Some(test.remoteaddr.ip()), SystemTime::now()).unwrap();

    // check that closest neighbors are returned.
    let expected = test.table.findnode_by_id(test_target().id(), BUCKET_SIZE, true);
    test.packet_in(None, Packet::Findnode(v4wire::Findnode { target: test_target(), expiration: future_exp(), ..Default::default() })).await;
    let wait_neighbors = |want: Vec<DNode>| {
        let (test, live) = (&test, &live);
        async move {
            let (p, _, _) = test.wait_packet_out().await.expect("pipe closed");
            let Packet::Neighbors(p) = p else { panic!("sent packet type mismatch, got {:?}", p.name()) };
            assert_eq!(p.nodes.len(), want.len(), "wrong number of results");
            for (i, n) in p.nodes.iter().enumerate() {
                assert_eq!(n.id.id(), want[i].id(), "result mismatch at {i}");
                assert!(live.contains(&n.id.id()), "result includes dead node {}", n.id.id());
            }
        }
    };
    // Receive replies.
    let mut want = expected.entries.clone();
    if want.len() > v4wire::MAX_NEIGHBORS {
        wait_neighbors(want[..v4wire::MAX_NEIGHBORS].to_vec()).await;
        want = want[v4wire::MAX_NEIGHBORS..].to_vec();
    }
    wait_neighbors(want).await;
    test.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_findnode_multi_reply() {
    let mut test = UdpTest::new().await;
    let rid = enode::pubkey_to_id_v4(&test.remotekey.public_key());
    test.db.update_last_ping_received(&rid, Some(test.remoteaddr.ip()), SystemTime::now()).unwrap();

    // queue a pending findnode request
    let udp = test.udp.clone();
    let rid = v4wire::encode_pubkey(&test.remotekey.public_key()).id();
    let addr = UdpAddr::from(test.remoteaddr);
    let result = tokio::spawn(async move { udp.findnode(rid, addr, test_target()).await });

    // wait for the findnode to be sent. after it is sent, the transport is waiting for a reply
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Findnode(p) = p else { panic!("expected findnode") };
    assert_eq!(p.target, test_target(), "wrong target");

    // send the reply as two packets.
    let list: Vec<DNode> = [
        "enode://ba85011c70bcc5c04d8607d3a0ed29aa6179c092cbdda10d5d32684fb33ed01bd94f588ca8f91ac48318087dcb02eaf36773a7a453f0eedd6742af668097b29c@10.0.1.16:30303?discport=30304",
        "enode://81fa361d25f157cd421c60dcc28d8dac5ef6a89476633339c5df30287474520caca09627da18543d9079b5b288698b542d56167aa5c09111e55acdbbdf2ef799@10.0.1.16:30303",
        "enode://9bffefd833d53fac8e652415f4973bee289e8b1a5c6c4cbe70abf817ce8a64cee11b823b66a987f51aaa9fba0d6a91b3e6bf0d5a5d1042de8e9eeea057b217f8@10.0.1.36:30301?discport=17",
        "enode://1b5b4aa662d7cb44a7221bfba67302590b643028197a7d5214790f3bac7aaa4a3241be9e83c09cf1f6c69d007c634faae3dc1b1221793e8446c0b3a09de65960@10.0.1.16:30303",
    ]
    .iter()
    .map(|u| DNode::wrap(&Node::must_parse(u)))
    .collect();
    let rpclist: Vec<v4wire::Node> = list.iter().map(node_to_rpc).collect();
    test.packet_in(None, Packet::Neighbors(v4wire::Neighbors { expiration: future_exp(), nodes: rpclist[..2].to_vec(), ..Default::default() })).await;
    test.packet_in(None, Packet::Neighbors(v4wire::Neighbors { expiration: future_exp(), nodes: rpclist[2..].to_vec(), ..Default::default() })).await;

    // check that the sent neighbors are all returned by findnode
    let got = tokio::time::timeout(Duration::from_secs(5), result).await.expect("findnode did not return within 5 seconds").unwrap().expect("findnode error");
    let want: Vec<&DNode> = list[..2].iter().chain(list[3..].iter()).collect();
    assert_eq!(got.len(), want.len(), "neighbors mismatch: {got:?}");
    for (g, w) in got.iter().zip(want) {
        assert_eq!((g.id(), g.ip(), g.node.udp(), g.node.tcp()), (w.id(), w.ip(), w.node.udp(), w.node.tcp()));
    }
    test.close().await;
}

// This test checks that reply matching of pong verifies the ping hash.
#[tokio::test(flavor = "multi_thread")]
async fn udpv4_ping_match() {
    let mut test = UdpTest::new().await;
    let mut rand_token = vec![0u8; 32];
    getrandom::fill(&mut rand_token).unwrap();

    test.packet_in(None, Packet::Ping(v4wire::Ping { from: test_remote(), to: test_local_announced(), version: 4, expiration: future_exp(), ..Default::default() })).await;
    assert!(matches!(test.wait_packet_out().await.unwrap().0, Packet::Pong(_)));
    assert!(matches!(test.wait_packet_out().await.unwrap().0, Packet::Ping(_)));
    test.packet_in(Some(DiscError::UnsolicitedReply), Packet::Pong(v4wire::Pong { reply_tok: rand_token, to: test_local_announced(), expiration: future_exp(), ..Default::default() })).await;
    test.close().await;
}

// This test checks that reply matching of pong verifies the sender IP address.
#[tokio::test(flavor = "multi_thread")]
async fn udpv4_ping_match_ip() {
    let mut test = UdpTest::new().await;
    test.packet_in(None, Packet::Ping(v4wire::Ping { from: test_remote(), to: test_local_announced(), version: 4, expiration: future_exp(), ..Default::default() })).await;
    assert!(matches!(test.wait_packet_out().await.unwrap().0, Packet::Pong(_)));

    let (p, _, hash) = test.wait_packet_out().await.unwrap();
    assert!(matches!(p, Packet::Ping(_)));
    let wrong_addr: SocketAddr = "33.44.1.2:30000".parse().unwrap();
    let key = test.remotekey.clone();
    test.packet_in_from(Some(DiscError::UnsolicitedReply), &key, wrong_addr, Packet::Pong(v4wire::Pong { reply_tok: hash, to: test_local_announced(), expiration: future_exp(), ..Default::default() })).await;
    test.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_successful_ping() {
    let mut test = UdpTest::new().await;
    let (added_tx, mut added) = mpsc::unbounded_channel::<DNode>();
    *test.table.inner.node_added_hook.lock().unwrap() = Some(Arc::new(move |n: &DNode| {
        let _ = added_tx.send(n.clone());
    }));

    // The remote side sends a ping packet to initiate the exchange.
    test.packet_in(None, Packet::Ping(v4wire::Ping { from: test_remote(), to: test_local_announced(), version: 4, expiration: future_exp(), ..Default::default() })).await;

    // The ping is replied to.
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Pong(p) = p else { panic!("expected pong") };
    let pinghash = test.sent[0][..32].to_vec();
    assert_eq!(p.reply_tok, pinghash, "pong.ReplyTok");
    let want_to = v4wire::Endpoint {
        // The mirrored UDP address is the UDP packet sender
        ip: vec![10, 0, 1, 99],
        udp: test.remoteaddr.port(),
        // The mirrored TCP port is the one from the ping packet
        tcp: test_remote().tcp,
    };
    assert_eq!(p.to, want_to, "pong.To");

    // Remote is unknown, the table pings back.
    let (p, _, hash) = test.wait_packet_out().await.unwrap();
    let Packet::Ping(p) = p else { panic!("expected ping") };
    assert_eq!(p.from, test.udp.our_endpoint(), "ping.From");
    // The mirrored UDP address is the UDP packet sender.
    assert_eq!(p.to, v4wire::Endpoint { ip: vec![10, 0, 1, 99], udp: test.remoteaddr.port(), tcp: 0 }, "ping.To");
    test.packet_in(None, Packet::Pong(v4wire::Pong { reply_tok: hash, expiration: future_exp(), ..Default::default() })).await;

    // The node should be added to the table shortly after getting the pong packet.
    let n = tokio::time::timeout(Duration::from_secs(2), added.recv()).await.expect("node was not added within 2 seconds").unwrap();
    let rid = v4wire::encode_pubkey(&test.remotekey.public_key()).id();
    assert_eq!(n.id(), rid, "node has wrong ID");
    assert_eq!(n.ip(), Some(test.remoteaddr.ip()), "node has wrong IP");
    assert_eq!(n.node.udp(), test.remoteaddr.port(), "node has wrong UDP port");
    assert_eq!(n.node.tcp(), test_remote().tcp, "node has wrong TCP port");
    test.close().await;
}

// This test checks that EIP-868 requests work.
#[tokio::test(flavor = "multi_thread")]
async fn udpv4_eip868() {
    let mut test = UdpTest::new().await;
    test.ln.set(&enr::WithEntry::new("foo", "bar".to_string()));
    let want_node = test.ln.node();

    // ENR requests aren't allowed before endpoint proof.
    test.packet_in(Some(DiscError::UnknownNode), Packet::EnrRequest(v4wire::EnrRequest { expiration: future_exp(), ..Default::default() })).await;

    // Perform endpoint proof and check for sequence number in packet tail.
    test.packet_in(None, Packet::Ping(v4wire::Ping { expiration: future_exp(), ..Default::default() })).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::Pong(p) = p else { panic!("expected pong") };
    assert_eq!(p.enr_seq(), want_node.seq(), "wrong sequence number in pong");
    let (p, _, hash) = test.wait_packet_out().await.unwrap();
    let Packet::Ping(p) = p else { panic!("expected ping") };
    assert_eq!(p.enr_seq(), want_node.seq(), "wrong sequence number in ping");
    test.packet_in(None, Packet::Pong(v4wire::Pong { expiration: future_exp(), reply_tok: hash, ..Default::default() })).await;

    // Request should work now.
    test.packet_in(None, Packet::EnrRequest(v4wire::EnrRequest { expiration: future_exp(), ..Default::default() })).await;
    let (p, _, _) = test.wait_packet_out().await.unwrap();
    let Packet::EnrResponse(p) = p else { panic!("expected enrResponse") };
    let n = Node::new(enode::valid_schemes(), &p.record).expect("invalid record");
    assert_eq!(n.to_string(), want_node.to_string(), "wrong node in enrResponse");
    test.close().await;
}

async fn start_localhost_v4(bootnodes: Vec<Node>) -> UdpV4 {
    let key = generate_key();
    let db = Arc::new(DB::new_memory());
    let ln = Arc::new(LocalNode::new(db, key.clone()));
    let sock = super::TokioUdp::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let realaddr = UdpConn::local_addr(&sock);
    ln.set_static_ip(realaddr.ip());
    ln.set_fallback_udp(realaddr.port());
    listen_v4(Arc::new(sock), ln, Config { private_key: Some(key), bootnodes, ..Default::default() }).unwrap()
}

// This test verifies that a small network of nodes can boot up into a healthy state.
#[tokio::test(flavor = "multi_thread")]
async fn udpv4_small_net_convergence() {
    // Start the network.
    let mut nodes: Vec<UdpV4> = vec![];
    for i in 0..4 {
        let bootnodes = if i > 0 { vec![nodes[0].self_node()] } else { vec![] };
        nodes.push(start_localhost_v4(bootnodes).await);
    }

    // Run through the iterator on all nodes until they have all found each other.
    let (tx, mut status) = mpsc::unbounded_channel::<Result<(), String>>();
    let total = nodes.len();
    for node in &nodes {
        let (node, tx) = (node.clone(), tx.clone());
        tokio::task::spawn_blocking(move || {
            let mut found: HashMap<enode::ID, bool> = HashMap::new();
            let it = node.random_nodes();
            while it.next() {
                found.insert(it.node().unwrap().id(), true);
                if found.len() == total {
                    let _ = tx.send(Ok(()));
                    return;
                }
            }
            let _ = tx.send(Err(format!("node {} didn't find all nodes", node.self_node().id())));
        });
    }

    // Wait for all status reports.
    let deadline = tokio::time::sleep(Duration::from_secs(30));
    tokio::pin!(deadline);
    let mut received = 0;
    while received < total {
        tokio::select! {
            _ = &mut deadline => {
                for n in &nodes {
                    n.close().await;
                }
                deadline.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(30));
            }
            Some(r) = status.recv() => {
                received += 1;
                r.expect("ERROR");
            }
        }
    }
    for n in &nodes {
        n.close().await;
    }
}

#[allow(dead_code)]
fn _unused(_: ReadPacket) {}
