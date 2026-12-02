//! `eth_subscribe("syncing")` (Go `downloader.PublicDownloaderAPI`) on a Rust node that syncs from
//! a Go signer: one notification `{"syncing": true, "status": {StartingBlock, ...}}` (the Go
//! field names, `ethereum.SyncProgress` has no JSON tags) when the sync cycle starts and `false`
//! when it is done, then none; unsubscribing removes the subscription from the downloader's feed.

mod common;

use common::geth::*;
use common::node::*;
use common::workload::*;
use quorum_eth::downloader::api::PublicDownloaderApi;
use quorum_p2p::enode::Node;
use quorum_rpc::codec::StreamCodec;
use quorum_rpc::Server;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const DEADLINE: u64 = 120;

#[test]
fn syncing_subscription_reports_start_and_done() {
    let name = "syncing_subscription_reports_start_and_done";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let mut b = [0u8; 32];
            getrandom::fill(&mut b).unwrap();
            b[0] |= 1;
            let go_key_hex = hex::encode(b);
            let go_key = quorum_crypto::hex_to_ecdsa(&go_key_hex).unwrap();
            let go_addr = quorum_crypto::pubkey_to_address(&go_key.public_key());
            let (genesis_file, root) = genesis(&go_addr);
            let datadir = root.join("go");
            let geth = geth_path();
            let ok = |o: std::process::Output, what: &str| assert!(o.status.success(), "{what}: {}", String::from_utf8_lossy(&o.stderr));
            ok(std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", &genesis_file]).output().unwrap(), "geth init");
            let (keyfile, pwfile) = (root.join("key"), root.join("pw"));
            std::fs::write(&keyfile, &go_key_hex).unwrap();
            std::fs::write(&pwfile, "pw").unwrap();
            ok(std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "account", "import", "--password", pwfile.to_str().unwrap(), keyfile.to_str().unwrap()]).output().unwrap(), "geth account import");
            let a = format!("0x{}", addr_hex(&go_addr));
            let go = Geth::start_on(
                &datadir,
                root.clone(),
                &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--allow-insecure-unlock", "--unlock", &a, "--password", pwfile.to_str().unwrap(), "--mine", "--miner.threads", "1", "--miner.etherbase", &a],
            );
            go.set_deadline(Duration::from_secs(DEADLINE));
            go_workload(&go, 40).await;
            let target = go.block_number();

            let rs = start_rust_node(&genesis_file, NETWORK, "quorum-rs-syncing", None, true).await;
            let base = rs.handler.downloader.events.subscriber_count();
            let server = Arc::new(Server::new());
            server.register_name("eth", &PublicDownloaderApi::new(rs.handler.downloader.clone()).service()).unwrap();
            let (client_conn, server_conn) = tokio::io::duplex(1 << 16);
            let s = server.clone();
            tokio::spawn(async move { s.serve_codec(Arc::new(StreamCodec::from_stream(server_conn, ""))).await });
            let (rd, mut wr) = tokio::io::split(client_conn);
            let mut lines = BufReader::new(rd).lines();
            wr.write_all(br#"{"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["syncing"]}"#).await.unwrap();
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.expect("subscription response").unwrap().unwrap();
            let resp: Value = serde_json::from_str(&line).unwrap();
            let subid = resp["result"].as_str().unwrap_or_else(|| panic!("no subscription id: {line}")).to_string();
            assert_eq!(rs.handler.downloader.events.subscriber_count(), base + 1, "the subscription listens to the downloader");

            // the sync starts (the force timer of the first peer)
            rs.server.add_peer(Node::must_parse(&go.enode_url())).await;
            let mut got = vec![];
            let mut raw: Vec<String> = vec![];
            while got.len() < 2 {
                let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line()).await.unwrap_or_else(|_| panic!("only {} notifications: {got:?}", got.len())).unwrap().unwrap();
                let n: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(n["method"], "eth_subscription", "{line}");
                assert_eq!(n["params"]["subscription"], subid.as_str());
                got.push(n["params"]["result"].clone());
                raw.push(line);
            }
            let start = got[0].as_object().expect("a start notification is an object");
            assert_eq!(start["syncing"], true);
            let mut keys: Vec<_> = start["status"].as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["CurrentBlock", "HighestBlock", "KnownStates", "PulledStates", "StartingBlock"]);
            assert_eq!(got[1], Value::Bool(false), "a finished sync is false");
            wait_rust_block(&rs, target, Duration::from_secs(40), || String::new()).await;
            // the wire form is Go's: field order of the structs
            assert!(raw[0].contains(r#""result":{"syncing":true,"status":{"StartingBlock":"#) && raw[0].contains(r#","CurrentBlock":"#) && raw[0].find("CurrentBlock") < raw[0].find("HighestBlock") && raw[0].find("HighestBlock") < raw[0].find("PulledStates") && raw[0].find("PulledStates") < raw[0].find("KnownStates"), "field order: {}", raw[0]);
            println!("syncing notifications: {} then {}", got[0], got[1]);

            // unsubscribe: the subscription leaves the feed
            wr.write_all(format!(r#"{{"jsonrpc":"2.0","id":2,"method":"eth_unsubscribe","params":["{subid}"]}}"#).as_bytes()).await.unwrap();
            let start = std::time::Instant::now();
            while rs.handler.downloader.events.subscriber_count() > base {
                assert!(start.elapsed() < Duration::from_secs(10), "the subscription stays on the feed after eth_unsubscribe");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            server.stop();
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}
