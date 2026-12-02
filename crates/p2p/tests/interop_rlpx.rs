//! Interop of the Rust RLPx transport / peer layer with a live Go `geth` node (the oracle).
//! Everything binds to 127.0.0.1 on random ports; started processes are killed by PID.

mod common;

use common::Geth;
use quorum_crypto::{generate_key, PublicKey};
use quorum_p2p::message::{send_items, MsgReader};
use quorum_p2p::transport::{new_rlpx, BoxStream, ProtoHandshake, Transport};
use quorum_p2p::{Cap, DiscReason, Error};
use tokio::net::TcpStream;

fn parse_pub(id_hex: &str) -> PublicKey {
    let mut b = vec![4u8];
    b.extend(hex::decode(id_hex).unwrap());
    quorum_crypto::unmarshal_pubkey(&b).unwrap()
}

async fn dial(geth: &Geth) -> (quorum_p2p::transport::RlpxTransport, quorum_crypto::PrivateKey) {
    let key = generate_key();
    let stream = TcpStream::connect(("127.0.0.1", geth.port)).await.unwrap();
    let t = new_rlpx(Box::new(stream) as BoxStream, Some(parse_pub(&geth.pubkey_hex())));
    let remote = t.do_enc_handshake(&key).await.expect("enc handshake with Go");
    assert_eq!(remote, parse_pub(&geth.pubkey_hex()));
    (t, key)
}

fn hello(key: &quorum_crypto::PrivateKey, caps: Vec<Cap>) -> ProtoHandshake {
    ProtoHandshake {
        version: 5,
        name: "quorum-rs-test".into(),
        caps,
        listen_port: 0,
        id: key.public_key().to_uncompressed()[1..].to_vec(),
        rest: vec![],
    }
}

#[test]
fn rust_dials_go_no_shared_caps_gets_useless_peer() {
    common::run_test(rust_dials_go_no_shared_caps_gets_useless_peer_body());
}

async fn rust_dials_go_no_shared_caps_gets_useless_peer_body() {
    if common::skip_without_go_oracle("rust_dials_go_no_shared_caps_gets_useless_peer") {
        return;
    }
    let geth = Geth::start(&[]);
    let (t, key) = dial(&geth).await;
    let their = t.do_proto_handshake(&hello(&key, vec![])).await.expect("proto handshake with Go");
    assert_eq!(their.version, 5);
    assert!(their.name.starts_with("Geth/"), "unexpected remote name {}", their.name);
    assert!(their.caps.iter().any(|c| c.name == "eth"), "remote caps: {:?}", their.caps);
    assert_eq!(their.id.len(), 64);
    // No shared capability: Go disconnects with DiscUselessPeer after the handshake. The
    // disconnect arrives snappy-compressed as message code 1 with payload [reason].
    let msg = t.read_msg().await.expect("disconnect message");
    assert_eq!(msg.code, 1, "expected disc message, got {msg}");
    assert_eq!(msg.payload, vec![0xc1, 0x03], "expected [DiscUselessPeer]");
}

#[test]
fn rust_dials_go_ping_pong_and_clean_disconnect() {
    common::run_test(rust_dials_go_ping_pong_and_clean_disconnect_body());
}

async fn rust_dials_go_ping_pong_and_clean_disconnect_body() {
    if common::skip_without_go_oracle("rust_dials_go_ping_pong_and_clean_disconnect") {
        return;
    }
    let geth = Geth::start(&[]);
    let (t, key) = dial(&geth).await;
    // Hello first to learn which eth versions Go supports.
    let their = {
        // Both sides send Hello concurrently; reuse the transport handshake with a placeholder
        // cap list covering every eth version Geth 1.10 may speak, then keep the highest shared.
        let caps = vec![Cap { name: "eth".into(), version: 64 }, Cap { name: "eth".into(), version: 65 }, Cap { name: "eth".into(), version: 66 }];
        t.do_proto_handshake(&hello(&key, caps)).await.expect("proto handshake with Go")
    };
    let go_eth: Vec<u64> = their.caps.iter().filter(|c| c.name == "eth").map(|c| c.version).collect();
    assert!(!go_eth.is_empty());
    // Ping; Go answers with pong (code 3), possibly after its eth Status message (code 0x10).
    send_items(&t, 2, &[]).await.unwrap();
    let mut saw_pong = false;
    for _ in 0..4 {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), t.read_msg()).await.expect("timeout waiting for pong").unwrap();
        if msg.code == 3 {
            saw_pong = true;
            break;
        }
        assert!(msg.code >= 16, "unexpected message {msg}");
    }
    assert!(saw_pong, "no pong from Go");
    // The peer shows up in Go's peer list.
    let peers = geth.peers();
    assert_eq!(peers.as_array().unwrap().len(), 1, "admin_peers: {peers}");
    let want_id = hex::encode(quorum_common::keccak256(&key.public_key().to_uncompressed()[1..]).0);
    assert_eq!(peers[0]["id"].as_str().unwrap(), want_id);
    // Clean disconnect: we send Disc(DiscRequested), Go drops the connection and the peer list
    // becomes empty.
    t.close(&Error::Disc(DiscReason::DiscRequested)).await;
    let mut n = 1;
    for _ in 0..50 {
        n = geth.peers().as_array().unwrap().len();
        if n == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(n, 0, "Go did not drop the peer after our disconnect; log:\n{}", geth.log());
}
