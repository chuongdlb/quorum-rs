//! Differential replay: raw requests (`tests/replay/requests.json`) are served by the Rust
//! server over a stream codec, HTTP and WebSocket and compared byte for byte with what the
//! Go server answered (`tests/replay/golden.json`, written by `tests/replay/oracle_main.go.txt`
//! built against the GoQuorum sources). With `QUORUM_RPC_REPLAY_ORACLE=<binary>` the oracle is
//! run live and its output must also equal the golden file.

mod common;

use common::*;
use futures_util::{SinkExt, StreamExt};
use quorum_rpc::codec::StreamCodec;
use quorum_rpc::Server;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

#[derive(Deserialize, Debug, PartialEq, Clone)]
struct Golden {
    req: String,
    stream: String,
    http_status: i32,
    http_ctype: String,
    http_body: String,
    ws: Vec<String>,
}

/// Requests whose answer differs from Go for a documented reason.
fn known_divergence(req: &str) -> Option<&'static str> {
    // serde cannot tell a nil slice from an empty one
    if req == r#"{"jsonrpc":"2.0","id":1,"method":"test_slice","params":[null]}"# {
        return Some("null decodes to an empty Vec, Go keeps a nil slice and answers null");
    }
    // serde errors do not carry the Go struct field path
    if req == r#"{"jsonrpc":"2.0","id":1,"method":"test_echo","params":["a",1,{"S":5}]}"# {
        return Some("field-level unmarshal error text");
    }
    None
}

const IDLE: Duration = Duration::from_millis(250);

fn new_server() -> Arc<Server> {
    let s = Server::new();
    s.register_name("test", &replay_service()).unwrap();
    s.register_name("nftest", &quorum_rpc::Service::named("*main.nfService").method("Echo", |i: isize| Ok::<_, quorum_rpc::Error>(i))).unwrap();
    Arc::new(s)
}

async fn stream(req: &str) -> String {
    let srv = new_server();
    let (c, sc) = tokio::io::duplex(1 << 20);
    let s = srv.clone();
    tokio::spawn(async move { s.serve_codec(Arc::new(StreamCodec::from_stream(sc, ""))).await });
    let (mut rd, mut wr) = tokio::io::split(c);
    let line = format!("{req}\n");
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(2), wr.write_all(line.as_bytes())).await;
        // keep the write half open: Go's net.Pipe client does not half-close either
        std::future::pending::<()>().await;
    });
    let mut out = Vec::new();
    let mut buf = vec![0u8; 4096];
    loop {
        match tokio::time::timeout(IDLE, rd.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => out.extend_from_slice(&buf[..n]),
        }
    }
    srv.stop();
    String::from_utf8_lossy(&out).into_owned()
}

async fn read_chunked(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let nl = body[i..].windows(2).position(|w| w == b"\r\n").expect("chunk size line") + i;
        let n = usize::from_str_radix(std::str::from_utf8(&body[i..nl]).unwrap().trim(), 16).unwrap();
        i = nl + 2;
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&body[i..i + n]);
        i += n + 2;
    }
}

async fn http(req: &str) -> (i32, String, String) {
    let srv = new_server();
    let hs = http_test_server(rpc_http_handler(&srv)).await;
    let mut s = tokio::net::TcpStream::connect(hs.addr()).await.unwrap();
    let head = format!(
        "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        hs.addr(),
        req.len()
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    within(10, "http response", s.read_to_end(&mut raw)).await.unwrap();
    srv.stop();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("response head") + 4;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status: i32 = head.split(' ').nth(1).unwrap().parse().unwrap();
    let header = |name: &str| {
        head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    };
    let mut body = raw[split..].to_vec();
    if header("transfer-encoding").as_deref() == Some("chunked") {
        body = read_chunked(&body).await;
    }
    (status, header("content-type").unwrap_or_default(), String::from_utf8_lossy(&body).into_owned())
}

async fn ws(req: &str) -> Vec<String> {
    let srv = new_server();
    let hs = http_test_server(srv.websocket_handler(&["*".to_string()])).await;
    let sock = tokio::net::TcpStream::connect(hs.addr()).await.unwrap();
    let (mut conn, _) = match tokio_tungstenite::client_async(format!("ws://{}", hs.addr()), sock).await {
        Ok(v) => v,
        Err(e) => return vec![format!("ERR {e}")],
    };
    conn.send(Message::Text(req.to_string().into())).await.unwrap();
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(IDLE, conn.next()).await {
            Err(_) => break,
            Ok(Some(Ok(Message::Text(t)))) => out.push(t.to_string()),
            Ok(Some(Ok(Message::Binary(b)))) => out.push(String::from_utf8_lossy(&b).into_owned()),
            Ok(Some(Ok(_))) => {}
            // The close error text is the WebSocket library's (both servers drop the TCP
            // connection without a close frame); only the fact is compared.
            Ok(Some(Err(_))) | Ok(None) => {
                out.push("CLOSE".into());
                break;
            }
        }
    }
    srv.stop();
    out
}

/// Requests written back-to-back to one stream (whether `}{` or separated by whitespace,
/// e.g. a batch followed by another value) are served concurrently by Go, which answers
/// them in scheduling order. Normalize that order for the response lines; the same set of
/// complete lines is still required.
fn sort_concurrent_stream(s: &str) -> String {
    let mut l: Vec<&str> = s.split_inclusive('\n').collect();
    l.sort();
    l.concat()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_matches_go() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/replay");
    let reqs: Vec<String> = serde_json::from_slice(&std::fs::read(format!("{dir}/requests.json")).unwrap()).unwrap();
    let golden: Vec<Golden> = serde_json::from_slice(&std::fs::read(format!("{dir}/golden.json")).unwrap()).unwrap();
    assert_eq!(reqs.len(), golden.len());

    // PORTING.md rule 11: the Go oracle is looked up at its default location and must exist;
    // QUORUM_NO_GO_ORACLE=1 is the only opt-out.
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED (QUORUM_NO_GO_ORACLE=1): golden.json not re-checked against the live Go oracle");
    } else {
        let bin = std::env::var("QUORUM_RPC_REPLAY_ORACLE").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/scratch/chain/rpcreplay/rpcreplay".into());
        assert!(std::path::Path::new(&bin).exists(), "Go replay oracle {bin} is missing");
        let out = std::process::Command::new(&bin).arg(format!("{dir}/requests.json")).output().expect("run oracle");
        assert!(out.status.success());
        let mut live: Vec<Golden> = serde_json::from_slice(&out.stdout).unwrap();
        let mut expected = golden.clone();
        for g in live.iter_mut().chain(expected.iter_mut()) {
            g.stream = sort_concurrent_stream(&g.stream);
        }
        assert_eq!(live, expected, "golden.json is stale, rerun the oracle");
    }

    let sem = Arc::new(tokio::sync::Semaphore::new(16));
    let mut tasks = Vec::new();
    for req in reqs.clone() {
        let sem = sem.clone();
        tasks.push(tokio::spawn(async move {
            let _p = sem.acquire().await.unwrap();
            let (a, b, c) = tokio::join!(stream(&req), http(&req), ws(&req));
            Golden { req, stream: a, http_status: b.0, http_ctype: b.1, http_body: b.2, ws: c }
        }));
    }
    let mut bad = 0;
    let mut diverged = 0;
    for (t, want) in tasks.into_iter().zip(golden.iter()) {
        let got = t.await.unwrap();
        let mut want = want.clone();
        for m in want.ws.iter_mut().filter(|m| m.starts_with("CLOSE ")) {
            *m = "CLOSE".into();
        }
        let mut got = got;
        // Requests in one stream are served concurrently; Go answers in scheduling order.
        got.stream = sort_concurrent_stream(&got.stream);
        want.stream = sort_concurrent_stream(&want.stream);
        let want = &want;
        if let Some(why) = known_divergence(&want.req) {
            assert_ne!(&got, want, "the divergence for {:?} is gone, remove it from the list", want.req);
            eprintln!("known divergence ({why}): {}", want.req);
            diverged += 1;
            continue;
        }
        if &got != want {
            bad += 1;
            eprintln!("MISMATCH for request {:?}", want.req);
            if got.stream != want.stream {
                eprintln!("  stream\n    go:   {:?}\n    rust: {:?}", want.stream, got.stream);
            }
            if (got.http_status, &got.http_ctype, &got.http_body) != (want.http_status, &want.http_ctype, &want.http_body) {
                eprintln!(
                    "  http\n    go:   {} {:?} {:?}\n    rust: {} {:?} {:?}",
                    want.http_status, want.http_ctype, want.http_body, got.http_status, got.http_ctype, got.http_body
                );
            }
            if got.ws != want.ws {
                eprintln!("  ws\n    go:   {:?}\n    rust: {:?}", want.ws, got.ws);
            }
        }
    }
    eprintln!("{} requests x 3 transports, {} mismatching, {} known divergences", reqs.len(), bad, diverged);
    assert_eq!(bad, 0, "replay differs from the Go server");
}
