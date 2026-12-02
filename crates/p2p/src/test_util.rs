//! Test helpers shared by the unit tests (the Go `server_test.go` / `peer_test.go` fixtures).

use crate::conn::{Addr, Conn, INBOUND_CONN};
use crate::enode::{self, Node, ID};
use crate::enr::Record;
use crate::message::{Msg, MsgReader, MsgWriter};
use crate::peer_error::{Error, Result};
use crate::protocol::{Cap, Protocol};
use crate::rlpx::{MacHash, Secrets};
use crate::transport::{new_rlpx, BoxStream, ProtoHandshake, RlpxTransport, Transport};
use crate::util::BoxFuture;
use quorum_crypto::{generate_key, PrivateKey, PublicKey};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

/// `sha256.New()` as a [`MacHash`].
#[derive(Clone)]
pub(crate) struct Sha256Mac(Sha256);

impl MacHash for Sha256Mac {
    fn write(&mut self, b: &[u8]) {
        self.0.update(b);
    }
    fn sum(&self) -> Vec<u8> {
        self.0.clone().finalize().to_vec()
    }
}

/// Go `testTransport`: an RLPx transport with fixed keys that skips both handshakes.
pub(crate) struct TestTransport {
    rpub: PublicKey,
    inner: RlpxTransport,
    pub(crate) close_err: Mutex<Option<Error>>,
}

pub(crate) async fn new_test_transport(rpub: PublicKey, fd: BoxStream, dial_dest: Option<PublicKey>) -> Arc<TestTransport> {
    let wrapped = new_rlpx(fd, dial_dest);
    wrapped
        .init_with_secrets(Secrets {
            aes: vec![0; 16],
            mac: vec![0; 16],
            egress_mac: Box::new(Sha256Mac(Sha256::new())),
            ingress_mac: Box::new(Sha256Mac(Sha256::new())),
            remote: None,
        })
        .await;
    Arc::new(TestTransport { rpub, inner: wrapped, close_err: Mutex::new(None) })
}

impl MsgReader for TestTransport {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        self.inner.read_msg()
    }
}

impl MsgWriter for TestTransport {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<()>> {
        self.inner.write_msg(msg)
    }
}

impl Transport for TestTransport {
    fn do_enc_handshake<'a>(&'a self, _prv: &'a PrivateKey) -> BoxFuture<'a, Result<PublicKey>> {
        Box::pin(async move { Ok(self.rpub) })
    }

    fn do_proto_handshake<'a>(&'a self, _our: &'a ProtoHandshake) -> BoxFuture<'a, Result<ProtoHandshake>> {
        Box::pin(async move {
            let pubkey = self.rpub.to_uncompressed()[1..].to_vec();
            Ok(ProtoHandshake { id: pubkey, name: "test".into(), ..Default::default() })
        })
    }

    fn close<'a>(&'a self, err: &'a Error) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self.inner.close(&Error::Disc(crate::DiscReason::DiscNetworkError)).await;
            *self.close_err.lock().unwrap() = Some(err.clone());
        })
    }
}

pub(crate) fn newkey() -> PrivateKey {
    generate_key()
}

pub(crate) fn uint_id(i: u16) -> ID {
    let mut id = ID::default();
    id.0[..2].copy_from_slice(&i.to_be_bytes());
    id
}

pub(crate) fn new_node(id: ID, addr: &str) -> Node {
    let mut r = Record::default();
    if !addr.is_empty() {
        let mut host = addr;
        if addr.contains(':') {
            let (h, p) = addr.rsplit_once(':').expect("invalid address");
            let port: u16 = p.parse().expect("invalid port");
            r.set(&crate::enr::Tcp(port));
            r.set(&crate::enr::Udp(port));
            host = h;
        }
        let ip: std::net::IpAddr = host.parse().expect("invalid IP");
        r.set(&crate::enr::Ip(ip));
    }
    enode::sign_null(&mut r, id)
}

pub(crate) fn test_protocol(name: &str, version: u64, length: u64) -> Protocol {
    Protocol::new(name, version, length, Arc::new(|_p, _rw| Box::pin(async { Ok(()) })))
}

pub(crate) fn caps_of(protos: &[Protocol]) -> Vec<Cap> {
    protos.iter().map(|p| p.cap()).collect()
}

/// Go `testPeer`: returns (closer, remote conn, peer, result channel).
pub(crate) async fn test_peer(
    protos: Vec<Protocol>,
) -> (impl FnOnce() -> BoxFuture<'static, ()>, Arc<Conn>, Arc<crate::Peer>, tokio::sync::oneshot::Receiver<Error>) {
    let (fd1, fd2) = tokio::io::duplex(1 << 16);
    let (key1, key2) = (newkey(), newkey());
    let t1 = new_test_transport(key2.public_key(), Box::new(fd1), None).await;
    let t2 = new_test_transport(key1.public_key(), Box::new(fd2), Some(key1.public_key())).await;
    let mut c1 = Conn::new(Addr::Pipe, Addr::Pipe, Some(t1 as Arc<dyn Transport>), new_node(uint_id(1), ""), 0);
    let mut c2 = Conn::new(Addr::Pipe, Addr::Pipe, Some(t2 as Arc<dyn Transport>), new_node(uint_id(2), ""), 0);
    for p in &protos {
        c1.caps.push(p.cap());
        c2.caps.push(p.cap());
    }
    let c2 = Arc::new(c2);
    let peer = Arc::new(crate::peer::Peer::from_conn(Arc::new(c1), &protos));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let p = peer.clone();
    tokio::spawn(async move {
        let (_, err) = p.run().await;
        let _ = tx.send(err);
    });
    let c2c = c2.clone();
    let closer = move || -> BoxFuture<'static, ()> {
        Box::pin(async move {
            c2c.close(&Error::msg("close func called")).await;
        })
    };
    (closer, c2, peer, rx)
}

pub(crate) fn inbound_flag() -> i32 {
    INBOUND_CONN
}

/// PORTING.md rule 11: tests that need a Go oracle run against the real binaries and fail when
/// they are missing. The only opt-out is `QUORUM_NO_GO_ORACLE=1`, which is reported loudly.
pub(crate) fn skip_without_go_oracle(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1 (Go oracle not run)");
        true
    } else {
        false
    }
}
