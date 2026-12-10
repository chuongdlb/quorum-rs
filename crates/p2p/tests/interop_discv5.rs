//! Interop of the Rust discovery v5 implementation with the Go oracle `oracle/discv5peer`
//! (a thin wrapper around Go `discover.ListenV5`). Binds to 127.0.0.1 only; started processes
//! are killed by PID.

mod common;

use common::{devp2p_path, run_with_timeout, Bootnode, Discv5Peer};
use quorum_crypto::generate_key;
use quorum_p2p::discover::{listen_v5, Config, TokioUdp, UdpConn, UdpV5};
use quorum_p2p::enode::{valid_schemes, LocalNode, Node, DB};
use quorum_p2p::enr;
use std::net::IpAddr;
use std::sync::Arc;

async fn start_rust_node(bootnodes: Vec<Node>) -> (UdpV5, Arc<LocalNode>, u16) {
    let key = generate_key();
    let conn = TokioUdp::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let port = UdpConn::local_addr(&conn).port();
    let db = Arc::new(DB::new_memory());
    let ln = Arc::new(LocalNode::new(db, key.clone()));
    ln.set_static_ip(IpAddr::from([127, 0, 0, 1]));
    ln.set(&enr::Udp(port));
    let cfg = Config { private_key: Some(key), bootnodes, ..Default::default() };
    let t = listen_v5(Arc::new(conn), ln.clone(), cfg).expect("listen_v5");
    (t, ln, port)
}

/// Rust calls Go: ping, talk request (known and unknown protocol), ENR request, lookup, resolve.
#[test]
fn rust_calls_go_discv5_node() {
    common::run_test(rust_calls_go_discv5_node_body());
}

async fn rust_calls_go_discv5_node_body() {
    if common::skip_without_go_oracle("rust_calls_go_discv5_node") {
        return;
    }
    let go = Discv5Peer::start(None, &[], None, true);
    let go_node = Node::parse(valid_schemes(), &go.enr).expect("parse the Go ENR");
    assert_eq!(go_node.id().to_string(), go.id);
    let (t, _ln, _port) = start_rust_node(vec![go_node.clone()]).await;

    t.ping_node(&go_node).await.expect("ping the Go node");

    let resp = t.talk_request(&go_node, "echo", b"hello from rust").await.expect("talk echo");
    assert_eq!(resp, b"echo:hello from rust");
    // Unknown protocol: Go answers with an empty response.
    let resp = t.talk_request(&go_node, "no-such-protocol", b"x").await.expect("talk unknown");
    assert!(resp.is_empty());

    let rec = t.request_enr(&go_node).await.expect("request ENR");
    assert_eq!(rec.id(), go_node.id());
    assert_eq!(rec.seq(), go_node.seq());

    // A lookup bonds with the Go node and must keep it in the table.
    let _ = t.lookup(go_node.id()).await;
    let resolved = t.resolve(&go_node).await;
    assert_eq!(resolved.id(), go_node.id());
    t.close().await;
}

/// Go calls Rust: the Go peer runs its call sequence against the Rust node.
#[test]
fn go_calls_rust_discv5_node() {
    common::run_test(go_calls_rust_discv5_node_body());
}

async fn go_calls_rust_discv5_node_body() {
    if common::skip_without_go_oracle("go_calls_rust_discv5_node") {
        return;
    }
    let (t, ln, _port) = start_rust_node(vec![]).await;
    t.register_talk_handler("echo", Arc::new(|_id, _from, msg: &[u8]| {
        let mut r = b"echo:".to_vec();
        r.extend_from_slice(msg);
        Some(r)
    }));
    let me = ln.node();
    let target = me.to_string();
    let go = tokio::task::spawn_blocking(move || {
        let mut go = Discv5Peer::start(None, &[], Some(&target), false);
        let mut steps = vec![];
        while let Some(v) = go.next_json() {
            let done = v["step"] == "done";
            steps.push(v);
            if done {
                break;
            }
        }
        (go, steps)
    })
    .await
    .unwrap();
    let steps = &go.1;
    let find = |name: &str| steps.iter().find(|v| v["step"] == name).unwrap_or_else(|| panic!("no step {name} in {steps:?}"));
    assert_eq!(find("ping")["ok"], true, "{:?}", find("ping"));
    assert_eq!(find("talk")["ok"], true, "{:?}", find("talk"));
    assert_eq!(find("talk")["resp"].as_str().unwrap(), hex::encode(b"echo:hello from go"));
    // unknown protocol: handler returns None, so the reply is an empty TALKRESP
    assert_eq!(find("talk-unknown")["ok"], true, "{:?}", find("talk-unknown"));
    assert_eq!(find("talk-unknown")["resp"].as_str().unwrap(), "");
    assert_eq!(find("requestenr")["ok"], true, "{:?}", find("requestenr"));
    assert_eq!(find("requestenr")["id"].as_str().unwrap(), me.id().to_string());
    assert!(steps.iter().any(|v| v["step"] == "lookup"), "{steps:?}");
    drop(go);
    t.close().await;
}

/// Both sides bootstrapped from the same Go node find each other through a lookup.
#[test]
fn rust_and_go_find_each_other_through_go_bootnode() {
    common::run_test(rust_and_go_find_each_other_through_go_bootnode_body());
}

async fn rust_and_go_find_each_other_through_go_bootnode_body() {
    if common::skip_without_go_oracle("rust_and_go_find_each_other_through_go_bootnode") {
        return;
    }
    let boot = Discv5Peer::start(None, &[], None, true);
    let boot_node = Node::parse(valid_schemes(), &boot.enr).unwrap();
    let go = Discv5Peer::start(None, &[boot.enr.clone()], None, true);
    let (t, _ln, _port) = start_rust_node(vec![boot_node.clone()]).await;
    // Let the Go node register with the bootnode via its own startup revalidation: poke it.
    let go_node = Node::parse(valid_schemes(), &go.enr).unwrap();
    t.ping_node(&go_node).await.expect("ping the second Go node");
    let _ = t.lookup(go_node.id()).await;
    let _ = t.lookup(boot_node.id()).await;
    let ids: Vec<_> = t.all_nodes().iter().map(|n| n.id()).collect();
    assert!(ids.contains(&boot_node.id()), "bootnode missing from the Rust table");
    assert!(ids.contains(&go_node.id()), "second Go node missing from the Rust table");
    t.close().await;
}

/// Rust against the stock Go `bootnode -v5` (discovery v5 only): ping, talk to an unregistered
/// protocol (empty response), the ENR request (see below) and a lookup.
#[test]
fn rust_calls_go_bootnode_v5() {
    common::run_test(rust_calls_go_bootnode_v5_body());
}

async fn rust_calls_go_bootnode_v5_body() {
    if common::skip_without_go_oracle("rust_calls_go_bootnode_v5") {
        return;
    }
    let bn = Bootnode::start("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291", true);
    let bn_node = Node::must_parse(&bn.enode);
    let (t, _ln, _port) = start_rust_node(vec![bn_node.clone()]).await;
    t.ping_node(&bn_node).await.expect("ping bootnode -v5");
    let resp = t.talk_request(&bn_node, "anything", b"x").await.expect("talk to bootnode -v5");
    assert!(resp.is_empty());
    // `bootnode` never sets an IP on its local node, so Go's collectTableNodes drops its own
    // record (netutil.CheckRelayIP fails for an invalid address) and answers FINDNODE(0) with no
    // nodes: Go's RequestENR then fails with exactly this text, and so must the Rust port.
    let err = t.request_enr(&bn_node).await.err().expect("bootnode -v5 has no IP, so no record is relayed");
    assert_eq!(err.to_string(), "0 nodes in response for distance zero");
    let _ = t.lookup(bn_node.id()).await;
    t.close().await;
}

/// `devp2p discv5 ping`: Go's own discv5 CLI pings the Rust node (by its signed ENR).
#[test]
fn devp2p_discv5_ping_against_rust_node() {
    common::run_test(devp2p_discv5_ping_against_rust_node_body());
}

async fn devp2p_discv5_ping_against_rust_node_body() {
    if common::skip_without_go_oracle("devp2p_discv5_ping_against_rust_node") {
        return;
    }
    let (t, ln, _port) = start_rust_node(vec![]).await;
    let enr = ln.node().to_string();
    assert!(enr.starts_with("enr:"));
    let (ok, out) = tokio::task::spawn_blocking(move || {
        let mut c = std::process::Command::new(devp2p_path());
        c.args(["discv5", "ping", &enr]);
        run_with_timeout(c, 30)
    })
    .await
    .unwrap();
    assert!(ok, "devp2p discv5 ping failed: {out}");
    assert!(out.contains("<nil>"), "ping error: {out}");
    t.close().await;
}
