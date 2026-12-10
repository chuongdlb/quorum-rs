//! Port of Go `rpc/subscription_test.go` (`TestNewID` is a unit test in `src/subscription.rs`).

mod common;

use common::*;
use quorum_rpc::codec::StreamCodec;
use quorum_rpc::Server;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

enum Msg {
    Confirmation { reqid: i64, subid: String },
    Notification { id: String },
}

/// Go `readAndValidateMessage`.
fn validate(line: &str) -> Result<Msg, String> {
    let msg: Value = serde_json::from_str(line).map_err(|e| format!("decode error: {e}"))?;
    if msg.get("method").is_some() && msg.get("id").is_none() {
        let res = &msg["params"];
        let id = res["subscription"].as_str().ok_or_else(|| format!("invalid subscription result: {res}"))?;
        Ok(Msg::Notification { id: id.to_string() })
    } else if msg.get("id").is_some() && (msg.get("result").is_some() || msg.get("error").is_some()) {
        if let Some(e) = msg.get("error") {
            return Err(e.to_string());
        }
        let subid = msg["result"].as_str().ok_or_else(|| format!("invalid response: {}", msg["result"]))?.to_string();
        let reqid = msg["id"].as_i64().unwrap_or(0);
        Ok(Msg::Confirmation { reqid, subid })
    } else {
        Err(format!("unrecognized message: {msg}"))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscriptions() {
    let namespaces = ["eth", "shh", "bzz"];
    let notification_count = 3;
    let server = Server::new();
    let service = notification_service(Arc::new(NotifState::default()));
    for ns in namespaces {
        server.register_name(ns, &service).expect("unable to register test service");
    }
    let server = Arc::new(server);
    let (client_conn, server_conn) = tokio::io::duplex(1 << 16);
    let s = server.clone();
    tokio::spawn(async move { s.serve_codec(Arc::new(StreamCodec::from_stream(server_conn, ""))).await });
    let (rd, mut wr) = tokio::io::split(client_conn);
    let mut lines = BufReader::new(rd).lines();

    // create subscriptions one by one
    for (i, ns) in namespaces.iter().enumerate() {
        let request = serde_json::json!({
            "id": i, "method": format!("{ns}_subscribe"), "version": "2.0",
            "params": ["someSubscription", notification_count, i],
        });
        wr.write_all(format!("{}\n", request).as_bytes()).await.unwrap();
    }

    let mut subids: HashMap<String, String> = HashMap::new();
    let mut count: HashMap<String, usize> = HashMap::new();
    let all_received = |count: &HashMap<String, usize>| {
        count.len() == namespaces.len() && count.values().all(|c| *c >= notification_count as usize)
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !all_received(&count) {
        let line = tokio::time::timeout_at(deadline, lines.next_line()).await.expect("timed out").unwrap().expect("eof");
        match validate(&line).unwrap_or_else(|e| panic!("{e}")) {
            Msg::Confirmation { reqid, subid } => {
                subids.insert(namespaces[reqid as usize].to_string(), subid);
            }
            Msg::Notification { id } => *count.entry(id).or_default() += 1,
        }
    }
    server.stop();
}

/// This test checks that unsubscribing works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_unsubscribe() {
    let (p1, p2) = tokio::io::duplex(1 << 16);
    let server = new_test_server();
    let (utx, mut urx) = tokio::sync::mpsc::unbounded_channel();
    let st = Arc::new(NotifState { unsubscribed: Some(utx), ..Default::default() });
    server.register_name("nftest2", &notification_service(st)).unwrap();
    let s = server.clone();
    tokio::spawn(async move { s.serve_codec(Arc::new(StreamCodec::from_stream(p1, ""))).await });

    let (rd, mut wr) = tokio::io::split(p2);
    let mut lines = BufReader::new(rd).lines();
    wr.write_all(br#"{"jsonrpc":"2.0","id":1,"method":"nftest2_subscribe","params":["someSubscription",0,10]}"#).await.unwrap();

    // Receive the subscription ID.
    let line = within(10, "subscription response", lines.next_line()).await.unwrap().unwrap();
    let subid = match validate(&line).unwrap() {
        Msg::Confirmation { subid, .. } => subid,
        _ => panic!("expected a confirmation"),
    };

    // Unsubscribe and check that it is handled on the server side.
    wr.write_all(format!(r#"{{"jsonrpc":"2.0","method":"nftest2_unsubscribe","params":["{subid}"]}}"#).as_bytes()).await.unwrap();
    let id = within(10, "unsubscribed", urx.recv()).await.unwrap();
    assert_eq!(id, subid, "wrong subscription ID unsubscribed");
    server.stop();
}
