//! Interop of the qlight transports (`p2p/qlight_transport.go`: RLPx optionally inside TLS)
//! with the Go implementation: a Go `p2p.Server` configured through `qlight.NewTLSConfig` and
//! `SetNewTransportFunc(NewQlight{Server,Client}Transport)`. Binds to 127.0.0.1 only.

mod common;

use common::QlightPeer;
use quorum_crypto::generate_key;
use quorum_p2p::message::Msg;
use quorum_p2p::peer::PEER_EVENT_TYPE_ADD;
use quorum_p2p::protocol::{run_fn, Protocol};
use quorum_p2p::qlight_transport::*;
use quorum_p2p::server::{Config, Server};
use quorum_p2p::transport::BoxStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The TLS configuration is process global (as in Go), so these tests run one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn load_certs(file: &Path) -> Vec<rustls::pki_types::CertificateDer<'static>> {
    rustls_pemfile::certs(&mut std::io::BufReader::new(std::fs::File::open(file).unwrap())).collect::<Result<Vec<_>, _>>().unwrap()
}

fn load(dir: &Path) -> (Vec<rustls::pki_types::CertificateDer<'static>>, rustls::pki_types::PrivateKeyDer<'static>) {
    let certs = load_certs(&dir.join("cert.pem"));
    let key = rustls_pemfile::private_key(&mut std::io::BufReader::new(std::fs::File::open(dir.join("key.pem")).unwrap())).unwrap().unwrap();
    (certs, key)
}

fn tls_config(trust: &Path, own: &Path) -> QlightTlsConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    for c in load_certs(&trust.join("ca.pem")) {
        roots.add(c).unwrap();
    }
    let client = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let (certs, key) = load(own);
    let server = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(certs, key).unwrap();
    // As in cmd/geth, the client verifies the certificate against the server node's IP.
    QlightTlsConfig { client: Some(Arc::new(client)), server: Some(Arc::new(server)), server_name: "127.0.0.1".into() }
}

/// Stops the server when a test unwinds: a running server keeps a blocking dial-scheduler
/// thread alive, which would make the test runtime hang on shutdown after a failed assertion.
struct StopOnDrop(Arc<Server>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let s = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(s.stop());
        })
        .join();
    }
}

type Echo = Arc<Mutex<Option<tokio::sync::oneshot::Sender<Msg>>>>;

/// A server whose protocol sends one message and reports the reply.
async fn start_rust(client_role: bool, listen: bool) -> (Arc<Server>, tokio::sync::oneshot::Receiver<Msg>) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let slot: Echo = Arc::new(Mutex::new(Some(tx)));
    let proto = Protocol::new(
        "eth",
        66,
        17,
        run_fn(move |_p, rw| {
            let slot = slot.clone();
            async move {
                rw.write_msg(Msg::new(3, b"hello qlight".to_vec())).await?;
                let m = rw.read_msg().await?;
                if let Some(tx) = slot.lock().unwrap().take() {
                    let _ = tx.send(m);
                }
                // Like a real protocol: keep serving until the connection ends.
                loop {
                    rw.read_msg().await?.discard()?;
                }
            }
        }),
    );
    let f: quorum_p2p::server::NewTransportFn = if client_role {
        Arc::new(|fd: BoxStream, dest| Box::pin(new_qlight_client_transport(fd, dest)))
    } else {
        Arc::new(|fd: BoxStream, dest| Box::pin(new_qlight_server_transport(fd, dest)))
    };
    let srv = Server::new(Config {
        private_key: Some(generate_key()),
        max_peers: 5,
        no_discovery: true,
        listen_addr: if listen { "127.0.0.1:0".into() } else { String::new() },
        name: "quorum-rs-qlight".into(),
        protocols: vec![proto],
        new_transport: Some(f),
        ..Default::default()
    });
    srv.start().await.expect("start Rust server");
    (srv, rx)
}

async fn wait_add(sub: &mut quorum_p2p::event::Subscription<quorum_p2p::peer::PeerEvent>) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if sub.recv().await.expect("feed closed").type_ == PEER_EVENT_TYPE_ADD {
                return;
            }
        }
    })
    .await
    .expect("timed out waiting for the peer");
}

/// Rust (client transport) dials a Go qlight server, in the given mode.
async fn rust_dials_go(tls: bool) {
    let _g = SERIAL.lock().await;
    let dir = common::short_dir("qlight");
    QlightPeer::gencert(&dir);
    set_qlight_tls_config(if tls { Some(tls_config(&dir, &dir)) } else { None });
    let mode = if tls { "tls" } else { "plain" };
    let mut go = QlightPeer::start(&["serve", dir.to_str().unwrap(), mode]);
    let (srv, rx) = start_rust(true, false).await;
    let _stop = StopOnDrop(srv.clone());
    let mut sub = srv.subscribe_events();
    srv.add_peer(quorum_p2p::enode::Node::must_parse(&go.enode)).await;
    wait_add(&mut sub).await;
    let reply = tokio::time::timeout(Duration::from_secs(10), rx).await.expect("no echo").unwrap();
    assert_eq!(reply.code, 4, "Go echoes with code+1");
    assert_eq!(reply.payload, b"hello qlight");
    let peer = srv.peers().await;
    assert_eq!(peer.len(), 1);
    assert!(peer[0].name().starts_with("qlightpeer"), "remote name {}", peer[0].name());
    let (ev, _) = tokio::task::spawn_blocking(move || {
        let ev = go.wait_event("msg");
        (ev, go)
    })
    .await
    .unwrap();
    assert_eq!(ev.unwrap()["payload"].as_str().unwrap(), hex::encode(b"hello qlight"));
    srv.stop().await;
    set_qlight_tls_config(None);
}

/// A Go qlight client dials the Rust qlight server.
async fn go_dials_rust(tls: bool) {
    let _g = SERIAL.lock().await;
    let dir = common::short_dir("qlight");
    QlightPeer::gencert(&dir);
    set_qlight_tls_config(if tls { Some(tls_config(&dir, &dir)) } else { None });
    let (srv, rx) = start_rust(false, true).await;
    let _stop = StopOnDrop(srv.clone());
    let mut sub = srv.subscribe_events();
    let url = srv.self_node().url_v4();
    let mode = if tls { "tls" } else { "plain" };
    let go = QlightPeer::start(&["dial", dir.to_str().unwrap(), &url, mode]);
    wait_add(&mut sub).await;
    let reply = tokio::time::timeout(Duration::from_secs(10), rx).await.expect("no echo").unwrap();
    assert_eq!(reply.code, 4);
    assert_eq!(reply.payload, b"hello qlight");
    let peer = srv.peers().await;
    assert_eq!(peer.len(), 1);
    assert!(peer[0].inbound());
    drop(go);
    srv.stop().await;
    set_qlight_tls_config(None);
}

#[test]
fn rust_qlight_client_tls_dials_go_qlight_server() {
    common::run_test(rust_qlight_client_tls_dials_go_qlight_server_body());
}

async fn rust_qlight_client_tls_dials_go_qlight_server_body() {
    if common::skip_without_go_oracle("rust_qlight_client_tls_dials_go_qlight_server") {
        return;
    }
    rust_dials_go(true).await;
}

#[test]
fn go_qlight_client_tls_dials_rust_qlight_server() {
    common::run_test(go_qlight_client_tls_dials_rust_qlight_server_body());
}

async fn go_qlight_client_tls_dials_rust_qlight_server_body() {
    if common::skip_without_go_oracle("go_qlight_client_tls_dials_rust_qlight_server") {
        return;
    }
    go_dials_rust(true).await;
}

#[test]
fn rust_qlight_client_plain_dials_go_qlight_server() {
    common::run_test(rust_qlight_client_plain_dials_go_qlight_server_body());
}

async fn rust_qlight_client_plain_dials_go_qlight_server_body() {
    if common::skip_without_go_oracle("rust_qlight_client_plain_dials_go_qlight_server") {
        return;
    }
    rust_dials_go(false).await;
}

#[test]
fn go_qlight_client_plain_dials_rust_qlight_server() {
    common::run_test(go_qlight_client_plain_dials_rust_qlight_server_body());
}

async fn go_qlight_client_plain_dials_rust_qlight_server_body() {
    if common::skip_without_go_oracle("go_qlight_client_plain_dials_rust_qlight_server") {
        return;
    }
    go_dials_rust(false).await;
}

/// A server certificate the client does not trust fails the handshake: every transport
/// operation then returns the TLS error (Go `tlsErrorTransport`), and no peer is added.
#[test]
fn untrusted_certificate_yields_tls_error_transport() {
    common::run_test(untrusted_certificate_yields_tls_error_transport_body());
}

async fn untrusted_certificate_yields_tls_error_transport_body() {
    if common::skip_without_go_oracle("untrusted_certificate_yields_tls_error_transport") {
        return;
    }
    let _g = SERIAL.lock().await;
    let server_dir = common::short_dir("qlight-srv");
    let other_dir = common::short_dir("qlight-other");
    QlightPeer::gencert(&server_dir);
    QlightPeer::gencert(&other_dir);
    // Go serves with server_dir's certificate; the Rust client only trusts other_dir's.
    set_qlight_tls_config(Some(tls_config(&other_dir, &other_dir)));
    let go_cfg_dir = server_dir.clone();
    let go = QlightPeer::start(&["serve", go_cfg_dir.to_str().unwrap(), "tls"]);
    let node = quorum_p2p::enode::Node::must_parse(&go.enode);
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", node.tcp())).await.unwrap();
    let tr = new_qlight_client_transport(Box::new(tcp), node.pubkey()).await;
    let key = generate_key();
    let err = tr.do_enc_handshake(&key).await.err().expect("handshake must fail");
    let text = err.to_string();
    assert!(text.to_lowercase().contains("certificate") || text.contains("UnknownIssuer"), "unexpected TLS error: {text}");
    // The error transport fails every operation with the same error.
    assert_eq!(tr.read_msg().await.err().unwrap().to_string(), text);
    assert_eq!(tr.write_msg(Msg::new(0, vec![])).await.err().unwrap().to_string(), text);
    set_qlight_tls_config(None);
}

/// Go: `tls: either ServerName or InsecureSkipVerify must be specified in the tls.Config`.
#[test]
fn client_without_server_name_fails_like_go() {
    common::run_test(client_without_server_name_fails_like_go_body());
}

async fn client_without_server_name_fails_like_go_body() {
    if common::skip_without_go_oracle("client_without_server_name_fails_like_go") {
        return;
    }
    let _g = SERIAL.lock().await;
    let dir = common::short_dir("qlight");
    QlightPeer::gencert(&dir);
    let mut cfg = tls_config(&dir, &dir);
    cfg.server_name = String::new();
    set_qlight_tls_config(Some(cfg));
    let (a, _b) = tokio::io::duplex(1024);
    let tr = new_qlight_client_transport(Box::new(a), None).await;
    let err = tr.do_enc_handshake(&generate_key()).await.err().unwrap();
    assert_eq!(err.to_string(), "tls: either ServerName or InsecureSkipVerify must be specified in the tls.Config");
    set_qlight_tls_config(None);
}
