//! Interop of the Rust p2p `Server` (listener, dial scheduler, setup, peer run loop) with a
//! live Go `geth` node. Binds to 127.0.0.1 only; started processes are killed by PID.

mod common;

use common::Geth;
use quorum_crypto::generate_key;
use quorum_p2p::enode::Node;
use quorum_p2p::message::MsgReader;
use quorum_p2p::peer::PEER_EVENT_TYPE_ADD;
use quorum_p2p::protocol::{run_fn, Protocol};
use quorum_p2p::server::{Config, Server};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn eth_protocols() -> Vec<Protocol> {
    [64u64, 65, 66]
        .iter()
        .map(|v| {
            Protocol::new(
                "eth",
                *v,
                17,
                run_fn(|_p, rw| async move {
                    loop {
                        let m = rw.read_msg().await?;
                        m.discard()?;
                    }
                }),
            )
        })
        .collect()
}

async fn start_rust(static_nodes: Vec<Node>) -> Arc<Server> {
    let srv = Server::new(Config {
        private_key: Some(generate_key()),
        max_peers: 10,
        no_discovery: true,
        listen_addr: "127.0.0.1:0".into(),
        name: "quorum-rs-interop".into(),
        protocols: eth_protocols(),
        static_nodes,
        ..Default::default()
    });
    srv.start().await.expect("start Rust server");
    srv
}

fn go_node(geth: &Geth) -> Node {
    Node::must_parse(&format!("enode://{}@127.0.0.1:{}", geth.pubkey_hex(), geth.port))
}

async fn wait_event(sub: &mut quorum_p2p::event::Subscription<quorum_p2p::peer::PeerEvent>, ty: &str, secs: u64) -> quorum_p2p::peer::PeerEvent {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let ev = sub.recv().await.expect("feed closed");
            if ev.type_ == ty {
                return ev;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {ty} event"))
}

fn node_id_hex(n: &Node) -> String {
    n.id().to_string()
}

async fn go_peer_count_is(geth: &Geth, want: usize) -> bool {
    for _ in 0..50 {
        if geth.peers().as_array().unwrap().len() == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[test]
fn rust_server_dials_go_via_add_peer() {
    common::run_test(rust_server_dials_go_via_add_peer_body());
}

async fn rust_server_dials_go_via_add_peer_body() {
    if common::skip_without_go_oracle("rust_server_dials_go_via_add_peer") {
        return;
    }
    let geth = Geth::start(&[]);
    let srv = start_rust(vec![]).await;
    let mut sub = srv.subscribe_events();
    let gn = go_node(&geth);
    srv.add_peer(gn.clone()).await;
    let ev = wait_event(&mut sub, PEER_EVENT_TYPE_ADD, 15).await;
    assert_eq!(ev.peer, gn.id());

    let peers = srv.peers().await;
    assert_eq!(peers.len(), 1);
    let p = &peers[0];
    assert!(p.name().starts_with("Geth/"), "remote name {}", p.name());
    assert!(p.caps().iter().any(|c| c.name == "eth"));
    assert!(!p.inbound());
    let info = p.info();
    assert!(info.network.static_, "AddPeer makes the node static");

    // Go sees an inbound connection from our node ID.
    let me = srv.self_node();
    assert!(go_peer_count_is(&geth, 1).await, "Go does not list the peer; log:\n{}", geth.log());
    let gp = geth.peers();
    assert_eq!(gp[0]["id"].as_str().unwrap(), node_id_hex(&me));
    assert_eq!(gp[0]["network"]["inbound"], json!(true));

    // RemovePeer sends Disc(requested); Go drops the peer.
    srv.remove_peer(&gn).await;
    assert_eq!(srv.peer_count().await, 0);
    assert!(go_peer_count_is(&geth, 0).await, "Go did not drop the peer; log:\n{}", geth.log());
    srv.stop().await;
}

#[test]
fn go_dials_rust_via_admin_add_peer() {
    common::run_test(go_dials_rust_via_admin_add_peer_body());
}

async fn go_dials_rust_via_admin_add_peer_body() {
    if common::skip_without_go_oracle("go_dials_rust_via_admin_add_peer") {
        return;
    }
    let geth = Geth::start(&[]);
    let srv = start_rust(vec![]).await;
    let mut sub = srv.subscribe_events();
    let me = srv.self_node();
    let url = me.url_v4();
    assert!(url.starts_with("enode://") && url.contains("@127.0.0.1:"), "{url}");

    let ok = geth.rpc("admin_addPeer", json!([url]));
    assert_eq!(ok, json!(true));
    let ev = wait_event(&mut sub, PEER_EVENT_TYPE_ADD, 15).await;
    let go_id = Node::must_parse(&format!("enode://{}@127.0.0.1:{}", geth.pubkey_hex(), geth.port)).id();
    assert_eq!(ev.peer, go_id);

    let peers = srv.peers().await;
    assert_eq!(peers.len(), 1);
    assert!(peers[0].inbound(), "Go dialed us, so the connection is inbound for Rust");
    assert!(peers[0].name().starts_with("Geth/"));

    let gp = geth.peers();
    assert_eq!(gp.as_array().unwrap().len(), 1, "{gp}");
    assert_eq!(gp[0]["id"].as_str().unwrap(), node_id_hex(&me));
    assert_eq!(gp[0]["network"]["inbound"], json!(false));
    assert_eq!(gp[0]["network"]["static"], json!(true));

    // Not tested: `admin_removePeer` while the eth handshake is still pending. Quorum's
    // `Peer.Disconnect` fills `EthPeerDisconnected` and the eth handler's blocking send of the
    // same channel after the failed handshake then never returns, so Go hangs by itself. Our
    // eth stand-in never answers Go's Status message.
    //
    // Rust stops: it sends Disc(quitting) and Go drops the peer.
    srv.stop().await;
    assert!(go_peer_count_is(&geth, 0).await, "Go did not drop the peer after our shutdown; log:\n{}", geth.log());
}

#[test]
fn go_reads_static_nodes_json_and_dials_rust() {
    common::run_test(go_reads_static_nodes_json_and_dials_rust_body());
}

async fn go_reads_static_nodes_json_and_dials_rust_body() {
    if common::skip_without_go_oracle("go_reads_static_nodes_json_and_dials_rust") {
        return;
    }
    // The Rust node is listed in a Go-format static-nodes.json; Go dials it on startup.
    let srv = start_rust(vec![]).await;
    let mut sub = srv.subscribe_events();
    let url = srv.self_node().url_v4();
    let file = serde_json::to_string_pretty(&vec![url.clone()]).unwrap();
    let geth = Geth::start_ex(&[], true, None, &[("static-nodes.json", file)]);
    let ev = wait_event(&mut sub, PEER_EVENT_TYPE_ADD, 30).await;
    let go_id = Node::must_parse(&format!("enode://{}@127.0.0.1:{}", geth.pubkey_hex(), geth.port)).id();
    assert_eq!(ev.peer, go_id);
    let gp = geth.peers();
    assert_eq!(gp[0]["network"]["static"], json!(true), "{gp}");
    srv.stop().await;
}

#[test]
fn rust_static_nodes_config_dials_go_on_start() {
    common::run_test(rust_static_nodes_config_dials_go_on_start_body());
}

async fn rust_static_nodes_config_dials_go_on_start_body() {
    if common::skip_without_go_oracle("rust_static_nodes_config_dials_go_on_start") {
        return;
    }
    let geth = Geth::start(&[]);
    let gn = go_node(&geth);
    let srv = start_rust(vec![gn.clone()]).await;
    let mut sub = srv.subscribe_events();
    // The static dial may already have completed before the subscription was made.
    let connected = if srv.peer_count().await == 1 {
        true
    } else {
        wait_event(&mut sub, PEER_EVENT_TYPE_ADD, 15).await.peer == gn.id()
    };
    assert!(connected);
    srv.stop().await;
}

/// (d) `devp2p rlpx ping`: Go performs the RLPx handshake against the Rust server and must
/// receive a well-formed devp2p Hello (code 0) that Go's own decoder accepts.
#[test]
fn devp2p_rlpx_ping_against_rust_server() {
    common::run_test(devp2p_rlpx_ping_against_rust_server_body());
}

async fn devp2p_rlpx_ping_against_rust_server_body() {
    if common::skip_without_go_oracle("devp2p_rlpx_ping_against_rust_server") {
        return;
    }
    let srv = start_rust(vec![]).await;
    let url = srv.self_node().url_v4();
    let (ok, out) = tokio::task::spawn_blocking(move || {
        let mut c = std::process::Command::new(common::devp2p_path());
        c.args(["rlpx", "ping", &url]);
        common::run_with_timeout(c, 30)
    })
    .await
    .unwrap();
    assert!(ok, "devp2p rlpx ping failed: {out}");
    assert!(out.contains("quorum-rs-interop"), "Hello did not carry the Rust node name: {out}");
    assert!(out.contains("eth") || out.contains("Caps"), "Hello did not list the capabilities: {out}");
    srv.stop().await;
}

/// The Rust server with discovery v5 enabled shares the UDP socket between v4 and v5 and
/// answers a Go v5 node's PING/TALKREQ/FINDNODE on the same port as v4.
#[test]
fn rust_server_with_discv5_serves_go_v5_peer_and_v4_bootnode() {
    common::run_test(rust_server_with_discv5_serves_go_v5_peer_and_v4_bootnode_body());
}

async fn rust_server_with_discv5_serves_go_v5_peer_and_v4_bootnode_body() {
    if common::skip_without_go_oracle("rust_server_with_discv5_serves_go_v5_peer_and_v4_bootnode") {
        return;
    }
    let srv = Server::new(Config {
        private_key: Some(generate_key()),
        max_peers: 10,
        discovery_v5: true,
        listen_addr: "127.0.0.1:0".into(),
        name: "quorum-rs-interop".into(),
        protocols: eth_protocols(),
        ..Default::default()
    });
    srv.start().await.expect("start Rust server with discv5");
    let v4 = srv.discovery_v4().expect("discv4 running");
    let v5 = srv.disc_v5().expect("discv5 running");
    v5.register_talk_handler("echo", Arc::new(|_id, _from, msg: &[u8]| Some(msg.to_vec())));
    let me = srv.self_node();
    let enr = me.to_string();
    let mut steps = tokio::task::spawn_blocking(move || {
        let mut go = common::Discv5Peer::start(None, &[], Some(&enr), false);
        let mut steps = vec![];
        while let Some(v) = go.next_json() {
            let done = v["step"] == "done";
            steps.push(v);
            if done {
                break;
            }
        }
        steps
    })
    .await
    .unwrap();
    let find = |name: &str| steps.iter().find(|v| v["step"] == name).cloned().unwrap_or_else(|| panic!("no step {name}: {steps:?}"));
    assert_eq!(find("ping")["ok"], true, "{steps:?}");
    assert_eq!(find("talk")["ok"], true, "{steps:?}");
    assert_eq!(find("talk")["resp"].as_str().unwrap(), hex::encode(b"hello from go"));
    // v4 on the same UDP port still works while v5 shares the socket.
    let url = me.url_v4();
    let (ok, out) = tokio::task::spawn_blocking(move || {
        let mut c = std::process::Command::new(common::devp2p_path());
        c.args(["discv4", "ping", &url]);
        common::run_with_timeout(c, 30)
    })
    .await
    .unwrap();
    assert!(ok && out.contains("responded to ping"), "discv4 ping on the shared socket failed: {out}");
    steps.clear();
    let _ = (v4, v5);
    srv.stop().await;
}

/// Rule 10: Go reads `<datadir>/geth/trusted-nodes.json`. The Rust node's ID is listed in a
/// Go-format file; when it connects, Go flags the peer as trusted (`admin_peers`
/// `network.trusted`). A control run without the file shows the flag is false otherwise.
#[test]
fn go_reads_trusted_nodes_json() {
    common::run_test(go_reads_trusted_nodes_json_body());
}

async fn go_reads_trusted_nodes_json_body() {
    if common::skip_without_go_oracle("go_reads_trusted_nodes_json") {
        return;
    }
    // Control: no trusted-nodes.json.
    {
        let geth = Geth::start(&[]);
        let srv = start_rust(vec![]).await;
        let mut sub = srv.subscribe_events();
        srv.add_peer(go_node(&geth)).await;
        wait_event(&mut sub, PEER_EVENT_TYPE_ADD, 15).await;
        assert!(go_peer_count_is(&geth, 1).await);
        assert_eq!(geth.peers()[0]["network"]["trusted"], json!(false));
        srv.stop().await;
    }
    // The Rust node is listed in trusted-nodes.json before Go starts.
    let srv = start_rust(vec![]).await;
    let mut sub = srv.subscribe_events();
    let file = serde_json::to_string_pretty(&vec![srv.self_node().url_v4()]).unwrap();
    let geth = Geth::start_ex(&[], true, None, &[("trusted-nodes.json", file)]);
    srv.add_peer(go_node(&geth)).await;
    wait_event(&mut sub, PEER_EVENT_TYPE_ADD, 15).await;
    assert!(go_peer_count_is(&geth, 1).await, "{}", geth.log());
    let gp = geth.peers();
    assert_eq!(gp[0]["network"]["trusted"], json!(true), "{gp}");
    srv.stop().await;
}
