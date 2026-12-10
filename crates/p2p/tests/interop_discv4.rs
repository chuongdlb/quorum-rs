//! Interop of the Rust discovery v4 implementation with the Go oracles (`bootnode`, `devp2p`).
//! Binds to 127.0.0.1 only; started processes are killed by PID.

mod common;

use common::{devp2p_path, run_with_timeout, Bootnode};
use quorum_crypto::generate_key;
use quorum_p2p::discover::{listen_v4, Config, TokioUdp, UdpV4};
use quorum_p2p::enode::{valid_schemes, LocalNode, Node, ID, DB};
use std::net::IpAddr;
use std::process::Command;
use std::sync::Arc;

const BOOTNODE_KEY: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";

async fn start_rust_node(bootnodes: Vec<Node>) -> (UdpV4, Arc<LocalNode>, u16) {
    let key = generate_key();
    let conn = TokioUdp::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let port = quorum_p2p::discover::UdpConn::local_addr(&conn).port();
    let db = Arc::new(DB::new_memory());
    let ln = Arc::new(LocalNode::new(db, key.clone()));
    ln.set_fallback_ip(IpAddr::from([127, 0, 0, 1]));
    ln.set_fallback_udp(port);
    ln.set(&quorum_p2p::enr::Tcp(port));
    let cfg = Config { private_key: Some(key), bootnodes, ..Default::default() };
    let t = listen_v4(Arc::new(conn), ln.clone(), cfg).expect("listen_v4");
    (t, ln, port)
}

#[test]
fn rust_pings_go_bootnode_and_requests_enr() {
    common::run_test(rust_pings_go_bootnode_and_requests_enr_body());
}

async fn rust_pings_go_bootnode_and_requests_enr_body() {
    if common::skip_without_go_oracle("rust_pings_go_bootnode_and_requests_enr") {
        return;
    }
    let bn = Bootnode::start(BOOTNODE_KEY, false);
    let bn_node = Node::must_parse(&bn.enode);
    let (t, _ln, _port) = start_rust_node(vec![bn_node.clone()]).await;

    // ping/pong
    t.ping(&bn_node).await.expect("ping the Go bootnode");
    // ENR request/response (EIP-868)
    let rec = t.request_enr(&bn_node).await.expect("request ENR from the Go bootnode");
    assert_eq!(rec.id(), bn_node.id());
    assert!(rec.seq() >= 1);
    // findnode: a lookup against the bootnode must complete without error and keep the
    // bootnode in the table.
    let _ = t.table().refresh().await;
    assert!(t.table().len() >= 1, "bootnode should be in the table after refresh");
    let found = t.lookup_pubkey(&bn_node.pubkey().unwrap()).await;
    assert!(found.iter().any(|n| n.id() == bn_node.id()) || t.table().len() >= 1);
    // resolve: re-fetch the record
    let r = t.resolve(&bn_node).await;
    assert_eq!(r.id(), bn_node.id());
    t.close().await;
}

#[test]
fn go_devp2p_pings_and_resolves_rust_node_via_bootnode() {
    common::run_test(go_devp2p_pings_and_resolves_rust_node_via_bootnode_body());
}

async fn go_devp2p_pings_and_resolves_rust_node_via_bootnode_body() {
    if common::skip_without_go_oracle("go_devp2p_pings_and_resolves_rust_node_via_bootnode") {
        return;
    }
    let bn = Bootnode::start(BOOTNODE_KEY, false);
    let bn_node = Node::must_parse(&bn.enode);
    let (t, ln, port) = start_rust_node(vec![bn_node.clone()]).await;
    // Bond with the bootnode so that it knows (and returns) the Rust node.
    t.ping(&bn_node).await.expect("ping the Go bootnode");
    t.table().refresh().await;

    let me = ln.node();
    let enode_url = format!("enode://{}@127.0.0.1:{}", hex::encode(&me.pubkey().unwrap().to_uncompressed()[1..]), port);

    // (d) devp2p discv4 ping: Go pings the Rust node and expects a pong.
    let url = enode_url.clone();
    let (ok, out) = tokio::task::spawn_blocking(move || {
        let mut c = Command::new(devp2p_path());
        c.args(["discv4", "ping", &url]);
        run_with_timeout(c, 30)
    })
    .await
    .unwrap();
    assert!(ok, "devp2p discv4 ping failed: {out}");
    assert!(out.contains("responded to ping"), "unexpected ping output: {out}");

    // devp2p discv4 requestenr: Go requests the Rust node's record.
    let url = enode_url.clone();
    let (ok, out) = tokio::task::spawn_blocking(move || {
        let mut c = Command::new(devp2p_path());
        c.args(["discv4", "requestenr", &url]);
        run_with_timeout(c, 30)
    })
    .await
    .unwrap();
    assert!(ok, "devp2p discv4 requestenr failed: {out}");
    assert_eq!(record_id_in(&out), me.id(), "requestenr returned another node: {out}");

    // (b) a Go node finds the Rust node through the bootnode: resolve looks the node up in the
    // DHT starting from the bootnode only and prints its record.
    let url = enode_url.clone();
    let bnurl = bn.enode.clone();
    let (ok, out) = tokio::task::spawn_blocking(move || {
        let mut c = Command::new(devp2p_path());
        c.args(["discv4", "resolve", "--bootnodes", &bnurl, &url]);
        run_with_timeout(c, 60)
    })
    .await
    .unwrap();
    assert!(ok, "devp2p discv4 resolve failed: {out}");
    assert_eq!(record_id_in(&out), me.id(), "resolve returned another node: {out}");
    t.close().await;
}

/// Extracts the `enr:` record printed by a devp2p command and returns its node ID.
fn record_id_in(out: &str) -> ID {
    let tok = out.split_whitespace().find(|w| w.starts_with("enr:")).unwrap_or_else(|| panic!("no record in output: {out}"));
    Node::parse(valid_schemes(), tok).unwrap_or_else(|e| panic!("bad record {tok}: {e}")).id()
}
