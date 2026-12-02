//! Port of `p2p/server_test.go`.

use crate::conn::{Addr, Conn, ConnFlag, NetConn, DYN_DIALED_CONN, INBOUND_CONN, TRUSTED_CONN};
use crate::enode::{new_v4, pubkey_to_id_v4, Node, ID};
use crate::message::{Msg, MsgReader, MsgWriter};
use crate::peer::{Peer, PEER_EVENT_TYPE_ADD};
use crate::peer_error::{DiscReason, Error, PeerError, Result, ERR_NOT_IN_RAFT_CLUSTER, ERR_PERMISSION_DENIED};
use crate::protocol::{run_fn, Protocol};
use crate::server::{listen_tcp, Config, Listener, NewTransportFn, Server};
use crate::test_util::{new_node, new_test_transport, newkey};
use crate::transport::{new_rlpx, BoxStream, ProtoHandshake, Transport};
use crate::util::BoxFuture;
use quorum_crypto::{PrivateKey, PublicKey};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// Go `discard` (peer_test.go): reads and discards messages.
fn discard() -> Protocol {
    Protocol::new(
        "discard",
        0,
        1,
        run_fn(|_p, rw| async move {
            loop {
                let msg = rw.read_msg().await?;
                msg.discard()?;
            }
        }),
    )
}

fn test_transport_fn(remote: PublicKey) -> NewTransportFn {
    Arc::new(move |fd, dial_dest| {
        Box::pin(async move { new_test_transport(remote, fd, dial_dest).await as Arc<dyn Transport> })
    })
}

async fn start_test_server(remote_key: PublicKey, pf: impl Fn(&Arc<Peer>) + Send + Sync + 'static) -> Arc<Server> {
    let config = Config {
        name: "test".into(),
        max_peers: 10,
        listen_addr: "127.0.0.1:0".into(),
        no_discovery: true,
        private_key: Some(newkey()),
        new_peer_hook: Some(Arc::new(pf)),
        new_transport: Some(test_transport_fn(remote_key)),
        ..Default::default()
    };
    let server = Server::new(config);
    server.start().await.expect("Could not start server");
    server
}

async fn recv_timeout<T>(rx: &mut mpsc::UnboundedReceiver<T>, ms: u64) -> Option<T> {
    tokio::time::timeout(Duration::from_millis(ms), rx.recv()).await.ok().flatten()
}

#[tokio::test(flavor = "multi_thread")]
async fn server_listen() {
    // start the test server
    let (tx, mut connected) = mpsc::unbounded_channel::<Arc<Peer>>();
    let remid = newkey().public_key();
    let srv = start_test_server(remid, move |p| {
        assert_eq!(p.id(), pubkey_to_id_v4(&remid), "peer func called with wrong node id");
        let _ = tx.send(p.clone());
    })
    .await;

    // dial the test server
    let conn = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(srv.listen_addr())).await.expect("dial timeout").expect("could not dial");

    let peer = recv_timeout(&mut connected, 1000).await.expect("server did not accept within one second");
    assert_eq!(peer.local_addr().to_string(), conn.peer_addr().unwrap().to_string(), "peer started with wrong conn");
    let peers = srv.peers().await;
    assert!(peers.len() == 1 && Arc::ptr_eq(&peers[0], &peer), "Peers mismatch");
    drop(conn);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn server_dial() {
    // run a one-shot TCP server to handle the connection.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("could not setup listener");
    let laddr = listener.local_addr().unwrap();
    let (acc_tx, mut accepted) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        if let Ok((c, _)) = listener.accept().await {
            let _ = acc_tx.send(c);
        }
    });

    // start the server
    let (tx, mut connected) = mpsc::unbounded_channel::<Arc<Peer>>();
    let remid = newkey().public_key();
    let srv = start_test_server(remid, move |p| {
        let _ = tx.send(p.clone());
    })
    .await;

    // tell the server to connect
    let node = new_v4(&remid, Some(laddr.ip()), laddr.port(), 0);
    srv.add_peer(node.clone()).await;

    let conn = recv_timeout(&mut accepted, 1000).await.expect("server did not connect within one second");
    let peer = recv_timeout(&mut connected, 1000).await.expect("server did not launch peer within one second");
    assert_eq!(peer.id(), pubkey_to_id_v4(&remid), "peer has wrong id");
    assert_eq!(peer.name(), "test", "peer has wrong name");
    assert_eq!(peer.remote_addr().to_string(), conn.local_addr().unwrap().to_string(), "peer started with wrong conn");
    let peers = srv.peers().await;
    assert!(peers.len() == 1 && Arc::ptr_eq(&peers[0], &peer), "Peers mismatch");

    // Test AddTrustedPeer/RemoveTrustedPeer and changing Trusted flags
    assert!(!srv.peers().await[0].info().network.trusted, "peer is trusted prematurely");
    srv.add_trusted_peer(node.clone());
    assert!(srv.peers().await[0].info().network.trusted, "peer is not trusted after AddTrustedPeer");
    srv.remove_trusted_peer(node.clone());
    assert!(!srv.peers().await[0].info().network.trusted, "peer is trusted after RemoveTrustedPeer");
    let p = srv.peers().await[0].clone();
    let _ = p.inbound();
    let _ = p.info();
    drop(conn);
    srv.stop().await;
}

async fn sync_add_peer(srv: &Arc<Server>, node: &Node) -> bool {
    let mut sub = srv.subscribe_events();
    srv.add_peer(node.clone()).await;
    let deadline = tokio::time::sleep(Duration::from_secs(2));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            Some(ev) = sub.recv() => {
                if ev.type_ == PEER_EVENT_TYPE_ADD && ev.peer == node.id() {
                    return true;
                }
            }
            _ = &mut deadline => return false,
        }
    }
}

// This test checks that RemovePeer disconnects the peer if it is connected.
#[tokio::test(flavor = "multi_thread")]
async fn server_remove_peer_disconnect() {
    let srv1 = Server::new(Config { private_key: Some(newkey()), max_peers: 1, no_discovery: true, protocols: vec![discard()], ..Default::default() });
    let srv2 = Server::new(Config {
        private_key: Some(newkey()),
        max_peers: 1,
        no_discovery: true,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        protocols: vec![discard()],
        ..Default::default()
    });
    srv1.start().await.unwrap();
    srv2.start().await.unwrap();

    assert!(sync_add_peer(&srv1, &srv2.self_node()).await, "peer not connected");
    srv1.remove_peer(&srv2.self_node()).await;
    assert_eq!(srv1.peer_count().await, 0, "removed peer still connected");
    srv1.stop().await;
    srv2.stop().await;
}

// This test checks that connections are disconnected just after the encryption handshake
// when the server is at capacity. Trusted connections should still be accepted.
#[tokio::test(flavor = "multi_thread")]
async fn server_at_cap() {
    let trusted_node = newkey();
    let trusted_id = pubkey_to_id_v4(&trusted_node.public_key());
    let srv = Server::new(Config {
        private_key: Some(newkey()),
        max_peers: 10,
        no_dial: true,
        no_discovery: true,
        trusted_nodes: vec![new_node(trusted_id, "")],
        ..Default::default()
    });
    srv.start().await.expect("could not start");
    let st = srv.started().unwrap();

    let tpub = trusted_node.public_key();
    let newconn = |id: ID| {
        let tpub = tpub;
        async move {
            let (fd, _other) = tokio::io::duplex(1 << 16);
            let tx = new_test_transport(tpub, Box::new(fd), None).await;
            let node = crate::enode::sign_null(&mut crate::enr::Record::default(), id);
            // keep the other end of the pipe open so that the peer does not die at once
            std::mem::forget(_other);
            Conn::new(Addr::Pipe, Addr::Pipe, Some(tx as Arc<dyn Transport>), node, INBOUND_CONN)
        }
    };

    // Inject a few connections to fill up the peer set.
    for i in 0..10 {
        let c = Arc::new(newconn(random_id()).await);
        srv.checkpoint_add_peer(&st, c).await.unwrap_or_else(|e| panic!("could not add conn {i}: {e}"));
    }
    // Try inserting a non-trusted connection.
    let another_id = random_id();
    let c = newconn(another_id).await;
    let r = srv.checkpoint_post_handshake(&st, c.node.id(), c.flags()).await;
    assert!(matches!(r, Err(Error::Disc(DiscReason::DiscTooManyPeers))), "wrong error for insert: {r:?}");
    // Try inserting a trusted connection.
    let c = newconn(trusted_id).await;
    let flags = srv.checkpoint_post_handshake(&st, c.node.id(), c.flags()).await.expect("unexpected error for trusted conn @posthandshake");
    assert!(flags & TRUSTED_CONN != 0, "Server did not set trusted flag");

    // Remove from trusted set and try again
    srv.remove_trusted_peer(new_node(trusted_id, ""));
    let c = newconn(trusted_id).await;
    let r = srv.checkpoint_post_handshake(&st, c.node.id(), c.flags()).await;
    assert!(matches!(r, Err(Error::Disc(DiscReason::DiscTooManyPeers))), "wrong error for insert: {r:?}");

    // Add anotherID to trusted set and try again
    srv.add_trusted_peer(new_node(another_id, ""));
    let c = newconn(another_id).await;
    let flags = srv.checkpoint_post_handshake(&st, c.node.id(), c.flags()).await.expect("unexpected error for trusted conn @posthandshake");
    assert!(flags & TRUSTED_CONN != 0, "Server did not set trusted flag");
    srv.stop().await;
}

/// Go `setupTransport`.
#[derive(Default)]
struct SetupTransport {
    pubkey: Option<PublicKey>,
    enc_handshake_err: Option<Error>,
    phs: ProtoHandshake,
    proto_handshake_err: Option<Error>,
    st: Mutex<(String, Option<Error>)>, // calls, closeErr
}

impl SetupTransport {
    fn calls(&self) -> String {
        self.st.lock().unwrap().0.clone()
    }
    fn close_err(&self) -> Option<Error> {
        self.st.lock().unwrap().1.clone()
    }
}

impl MsgReader for SetupTransport {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        panic!("ReadMsg called on setupTransport")
    }
}

impl MsgWriter for SetupTransport {
    fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<()>> {
        panic!("WriteMsg called on setupTransport")
    }
}

impl Transport for SetupTransport {
    fn do_enc_handshake<'a>(&'a self, _prv: &'a PrivateKey) -> BoxFuture<'a, Result<PublicKey>> {
        Box::pin(async move {
            self.st.lock().unwrap().0 += "doEncHandshake,";
            match &self.enc_handshake_err {
                Some(e) => Err(e.clone()),
                None => Ok(self.pubkey.unwrap()),
            }
        })
    }

    fn do_proto_handshake<'a>(&'a self, _our: &'a ProtoHandshake) -> BoxFuture<'a, Result<ProtoHandshake>> {
        Box::pin(async move {
            self.st.lock().unwrap().0 += "doProtoHandshake,";
            match &self.proto_handshake_err {
                Some(e) => Err(e.clone()),
                None => Ok(self.phs.clone()),
            }
        })
    }

    fn close<'a>(&'a self, err: &'a Error) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut st = self.st.lock().unwrap();
            st.0 += "close,";
            st.1 = Some(err.clone());
        })
    }
}

fn setup_transport_fn(tp: Arc<SetupTransport>) -> NewTransportFn {
    Arc::new(move |_fd, _dd| {
        let tp = tp.clone();
        Box::pin(async move { tp as Arc<dyn Transport> })
    })
}

fn pipe_conn() -> NetConn {
    NetConn { stream: Box::new(tokio::io::duplex(64).0), local: Addr::Pipe, remote: Addr::Pipe }
}

fn pubid(k: &PublicKey) -> Vec<u8> {
    k.to_uncompressed()[1..].to_vec()
}

fn random_id() -> ID {
    let mut id = ID::default();
    getrandom::fill(&mut id.0).unwrap();
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn server_peer_limits() {
    let (srvkey, clientkey) = (newkey(), newkey());
    let clientnode = new_v4(&clientkey.public_key(), None, 0, 0);

    let tp = Arc::new(SetupTransport {
        pubkey: Some(clientkey.public_key()),
        phs: ProtoHandshake { id: pubid(&clientkey.public_key()), ..Default::default() },
        ..Default::default()
    });
    let srv = Server::new(Config {
        private_key: Some(srvkey),
        max_peers: 0,
        no_dial: true,
        no_discovery: true,
        protocols: vec![discard()],
        new_transport: Some(setup_transport_fn(tp.clone())),
        ..Default::default()
    });
    srv.start().await.expect("couldn't start server");

    // Check that server is full (MaxPeers=0)
    let flags = DYN_DIALED_CONN;
    let _ = srv.setup_conn(pipe_conn(), flags, Some(clientnode.clone())).await;
    assert!(matches!(tp.close_err(), Some(Error::Disc(DiscReason::DiscTooManyPeers))), "unexpected close error: {:?}", tp.close_err());

    srv.add_trusted_peer(clientnode.clone());

    // Check that server allows a trusted peer despite being full.
    let _ = srv.setup_conn(pipe_conn(), flags, Some(clientnode.clone())).await;
    assert!(!matches!(tp.close_err(), Some(Error::Disc(DiscReason::DiscTooManyPeers))), "failed to bypass MaxPeers with trusted node");
    assert!(matches!(tp.close_err(), Some(Error::Disc(DiscReason::DiscUselessPeer))), "unexpected close error: {:?}", tp.close_err());

    srv.remove_trusted_peer(clientnode.clone());

    // Check that server is full again.
    let _ = srv.setup_conn(pipe_conn(), flags, Some(clientnode)).await;
    assert!(matches!(tp.close_err(), Some(Error::Disc(DiscReason::DiscTooManyPeers))), "unexpected close error: {:?}", tp.close_err());
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn server_setup_conn() {
    let (clientkey, srvkey) = (newkey(), newkey());
    let (clientpub, srvpub) = (clientkey.public_key(), srvkey.public_key());

    struct Case {
        dontstart: bool,
        tt: SetupTransport,
        flags: ConnFlag,
        dial_dest: Option<Node>,
        want_close_err: String,
        want_calls: &'static str,
    }
    let cases = vec![
        Case {
            dontstart: true,
            tt: SetupTransport { pubkey: Some(clientpub), ..Default::default() },
            flags: 0,
            dial_dest: None,
            want_calls: "close,",
            want_close_err: Error::ServerStopped.to_string(),
        },
        Case {
            dontstart: false,
            tt: SetupTransport { pubkey: Some(clientpub), enc_handshake_err: Some(Error::msg("read error")), ..Default::default() },
            flags: INBOUND_CONN,
            dial_dest: None,
            want_calls: "doEncHandshake,close,",
            want_close_err: "read error".into(),
        },
        Case {
            dontstart: false,
            tt: SetupTransport { pubkey: Some(clientpub), phs: ProtoHandshake { id: random_id().0.to_vec(), ..Default::default() }, ..Default::default() },
            flags: DYN_DIALED_CONN,
            dial_dest: Some(new_v4(&clientpub, None, 0, 0)),
            want_calls: "doEncHandshake,doProtoHandshake,close,",
            want_close_err: Error::Disc(DiscReason::DiscUnexpectedIdentity).to_string(),
        },
        Case {
            dontstart: false,
            tt: SetupTransport { pubkey: Some(clientpub), proto_handshake_err: Some(Error::msg("foo")), ..Default::default() },
            flags: DYN_DIALED_CONN,
            dial_dest: Some(new_v4(&clientpub, None, 0, 0)),
            want_calls: "doEncHandshake,doProtoHandshake,close,",
            want_close_err: "foo".into(),
        },
        Case {
            dontstart: false,
            tt: SetupTransport { pubkey: Some(srvpub), phs: ProtoHandshake { id: pubid(&srvpub), ..Default::default() }, ..Default::default() },
            flags: INBOUND_CONN,
            dial_dest: None,
            want_calls: "doEncHandshake,close,",
            want_close_err: Error::Disc(DiscReason::DiscSelf).to_string(),
        },
        Case {
            dontstart: false,
            tt: SetupTransport { pubkey: Some(clientpub), phs: ProtoHandshake { id: pubid(&clientpub), ..Default::default() }, ..Default::default() },
            flags: INBOUND_CONN,
            dial_dest: None,
            want_calls: "doEncHandshake,doProtoHandshake,close,",
            want_close_err: Error::Disc(DiscReason::DiscUselessPeer).to_string(),
        },
    ];

    for (i, test) in cases.into_iter().enumerate() {
        let tt = Arc::new(test.tt);
        let srv = Server::new(Config {
            private_key: Some(srvkey.clone()),
            max_peers: 10,
            no_dial: true,
            no_discovery: true,
            protocols: vec![discard()],
            new_transport: Some(setup_transport_fn(tt.clone())),
            ..Default::default()
        });
        if !test.dontstart {
            srv.start().await.expect("couldn't start server");
        }
        let _ = srv.setup_conn(pipe_conn(), test.flags, test.dial_dest).await;
        let got = tt.close_err().map(|e| e.to_string());
        assert_eq!(got.as_deref(), Some(test.want_close_err.as_str()), "test {i}: close error mismatch");
        assert_eq!(tt.calls(), test.want_calls, "test {i}: calls mismatch");
        if !test.dontstart {
            srv.stop().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn server_setup_conn_when_not_in_raft_cluster() {
    let (clientkey, srvkey) = (newkey(), newkey());
    let clientpub = clientkey.public_key();
    let client_node = new_v4(&clientpub, None, 0, 0);
    let srv = Server::new(Config {
        private_key: Some(srvkey),
        no_discovery: true,
        new_transport: Some(test_transport_fn(clientpub)),
        ..Default::default()
    });
    srv.set_check_peer_in_raft(Arc::new(|_node| false));
    srv.start().await.expect("couldn't start server");
    let err = srv.setup_conn(pipe_conn(), INBOUND_CONN, Some(client_node)).await.unwrap_err();
    let Error::Peer(PeerError { code, message }) = &err else { panic!("expected a peerError, got {err:?}") };
    assert_eq!(*code, ERR_NOT_IN_RAFT_CLUSTER);
    assert!(message.starts_with("not in raft cluster: id="), "{message}");
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn server_setup_conn_when_not_permissioned() {
    let tmp = std::env::temp_dir().join(format!("qrs-perm-{}-{}", std::process::id(), random_id().0[0]));
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join(crate::permission::PERMISSIONED_CONFIG), b"[]").unwrap();
    let (clientkey, srvkey) = (newkey(), newkey());
    let clientpub = clientkey.public_key();
    let client_node = new_v4(&clientpub, None, 0, 0);
    let srv = Server::new(Config {
        private_key: Some(srvkey),
        no_discovery: true,
        data_dir: tmp.to_string_lossy().into_owned(),
        enable_node_permission: true,
        new_transport: Some(test_transport_fn(clientpub)),
        ..Default::default()
    });
    srv.start().await.expect("couldn't start server");
    let err = srv.setup_conn(pipe_conn(), INBOUND_CONN, Some(client_node)).await.unwrap_err();
    let Error::Peer(PeerError { code, message }) = &err else { panic!("expected a peerError, got {err:?}") };
    assert_eq!(*code, ERR_PERMISSION_DENIED);
    assert!(message.starts_with("permission denied: id="), "{message}");
    srv.stop().await;
    let _ = std::fs::remove_dir_all(&tmp);
}

/// A listener that creates connections with a mocked remote address (Go `fakeAddrListener`).
struct FakeAddrListener {
    inner: Arc<dyn Listener>,
    remote: Addr,
}

impl Listener for FakeAddrListener {
    fn accept(&self) -> BoxFuture<'_, std::io::Result<NetConn>> {
        Box::pin(async move {
            let mut c = self.inner.accept().await?;
            c.remote = self.remote;
            Ok(c)
        })
    }
    fn addr(&self) -> Addr {
        self.inner.addr()
    }
    fn close(&self) {
        self.inner.close()
    }
}

// This test checks that inbound connections are throttled by IP.
#[tokio::test(flavor = "multi_thread")]
async fn server_inbound_throttle() {
    let timeout = Duration::from_secs(5);
    let (nt_tx, mut new_transport_called) = mpsc::unbounded_channel::<()>();
    let new_transport: NewTransportFn = Arc::new(move |fd: BoxStream, dd| {
        let _ = nt_tx.send(());
        Box::pin(async move { Arc::new(new_rlpx(fd, dd)) as Arc<dyn Transport> })
    });
    let srv = Server::new(Config {
        private_key: Some(newkey()),
        listen_addr: "127.0.0.1:0".into(),
        max_peers: 10,
        no_dial: true,
        no_discovery: true,
        protocols: vec![discard()],
        new_transport: Some(new_transport),
        listen_func: Some(Arc::new(|laddr: &str| {
            let laddr = laddr.to_string();
            Box::pin(async move {
                let l = listen_tcp(&laddr).await?;
                Ok(Arc::new(FakeAddrListener { inner: l, remote: Addr::Tcp("95.33.21.2:4444".parse().unwrap()) }) as Arc<dyn Listener>)
            })
        })),
        ..Default::default()
    });
    srv.start().await.expect("can't start");

    // Dial the test server.
    let conn = tokio::time::timeout(timeout, tokio::net::TcpStream::connect(srv.listen_addr())).await.unwrap().expect("could not dial");
    assert!(tokio::time::timeout(timeout, new_transport_called.recv()).await.is_ok(), "newTransport not called");
    drop(conn);

    // Dial again. This time the server should close the connection immediately.
    let mut conn = tokio::time::timeout(timeout, tokio::net::TcpStream::connect(srv.listen_addr())).await.unwrap().expect("could not dial");
    let mut buf = [0u8; 10];
    tokio::select! {
        r = tokio::time::timeout(timeout, conn.read(&mut buf)) => {
            match r {
                Ok(Ok(0)) => {}
                other => panic!("expected EOF and n == 0, got {other:?}"),
            }
        }
        _ = new_transport_called.recv() => panic!("newTransport called for second attempt"),
    }
    let _ = conn.write(b"").await;
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn server_node_info_and_peers_info_shapes() {
    // Not in Go's tests: checks the JSON shape of NodeInfo against the Go struct tags.
    let srv = Server::new(Config {
        name: "test".into(),
        private_key: Some(newkey()),
        max_peers: 10,
        no_discovery: true,
        listen_addr: "127.0.0.1:0".into(),
        protocols: vec![discard()],
        ..Default::default()
    });
    srv.start().await.unwrap();
    let info = srv.node_info();
    let v = serde_json::to_value(&info).unwrap();
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(|s| s.as_str()).collect();
    assert_eq!(keys, ["enode", "enr", "id", "ip", "listenAddr", "name", "ports", "protocols"], "serde_json sorts keys; Go's encoding/json keeps struct order");
    assert_eq!(v["protocols"]["discard"], "unknown");
    assert_eq!(v["ports"]["listener"].as_i64().unwrap(), srv.listen_addr().rsplit_once(':').unwrap().1.parse::<i64>().unwrap());
    assert!(info.enode.starts_with("enode://"));
    assert!(info.enr.starts_with("enr:"), "{}", info.enr);
    srv.stop().await;
}
