//! Differential test against a real single-node Go `geth` (GoQuorum 24.4.1 `--dev`) on
//! 127.0.0.1 with random high ports (HTTP, WebSocket, IPC): the Rust client talks to it, and
//! raw malformed/batch/unknown-method requests are sent to both geth and the Rust server and
//! must be answered byte for byte alike.
//!
//! The geth binary is `$QUORUM_GETH` or the toolchain build; the node is killed by its
//! recorded PID when the test ends.

mod common;

use common::*;
use futures_util::{SinkExt, StreamExt};
use quorum_rpc::{BatchElem, Context, Error, Server};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const DEFAULT_GETH: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/geth";

/// A running `geth --dev` that is killed (by PID) on drop.
struct Geth {
    child: std::process::Child,
    pid_file: std::path::PathBuf,
    dir: std::path::PathBuf,
    http: SocketAddr,
    ws: SocketAddr,
    ipc: Option<String>,
}

impl Drop for Geth {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.pid_file);
        if let Some(ipc) = &self.ipc {
            let _ = std::fs::remove_file(ipc);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// PORTING.md rule 11: the only allowed opt-out of the Go oracle tests.
fn no_go_oracle() -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED (QUORUM_NO_GO_ORACLE=1): needs the Go oracle");
        return true;
    }
    false
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

async fn start_geth() -> Geth {
    let bin = std::env::var("QUORUM_GETH").unwrap_or_else(|_| DEFAULT_GETH.to_string());
    assert!(std::path::Path::new(&bin).exists(), "geth oracle binary {bin} not found (set QUORUM_GETH)");
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = std::path::PathBuf::from(format!("/tmp/qrpc-geth-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    let (hp, wp) = (free_port(), free_port());
    // The goal sandbox denies socket(AF_UNIX): geth is then started with IPC disabled and the
    // HTTP/WS transports are compared; on hosts that allow unix sockets IPC is included too.
    let ipc = if unix_sockets_available() { Some(format!("{}/geth.ipc", dir.display())) } else { None };
    let log = std::fs::File::create(dir.join("geth.log")).unwrap();
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(["--dev", "--dev.period", "1", "--nousb", "--maxpeers", "0", "--nodiscover", "--port", "0"])
        .args(["--http", "--http.addr", "127.0.0.1", "--http.port", &hp.to_string(), "--http.api", "eth,net,web3,rpc,admin", "--http.vhosts", "*"])
        .args(["--ws", "--ws.addr", "127.0.0.1", "--ws.port", &wp.to_string(), "--ws.api", "eth,net,web3,rpc,admin", "--ws.origins", "*"]);
    match &ipc {
        Some(p) => {
            cmd.args(["--ipcpath", p, "--verbosity", "2"]);
        }
        None => {
            cmd.args(["--ipcdisable", "--verbosity", "2"]);
        }
    }
    let child = cmd.stdout(log.try_clone().unwrap()).stderr(log).spawn().expect("spawn geth");
    let pid_file = dir.join("geth.pid");
    std::fs::write(&pid_file, child.id().to_string()).unwrap();
    let g = Geth { child, pid_file, dir, http: format!("127.0.0.1:{hp}").parse().unwrap(), ws: format!("127.0.0.1:{wp}").parse().unwrap(), ipc };
    // wait until the configured endpoints answer
    within(60, "geth startup", async {
        loop {
            let ipc_up = match &g.ipc {
                Some(p) => tokio::net::UnixStream::connect(p).await.is_ok(),
                None => true,
            };
            if tokio::net::TcpStream::connect(g.http).await.is_ok() && tokio::net::TcpStream::connect(g.ws).await.is_ok() && ipc_up {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    g
}

// ----- the Rust client against geth -----

async fn client_checks(c: &quorum_rpc::Client, name: &str) {
    // plain calls
    let v: String = c.call("web3_clientVersion", ()).await.unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(v.starts_with("Geth/"), "{name}: client version {v}");
    let id: String = c.call("eth_chainId", ()).await.unwrap();
    assert!(id.starts_with("0x"), "{name}: chain id {id}");
    let net: String = c.call("net_version", ()).await.unwrap();
    assert!(net.parse::<u64>().is_ok(), "{name}: net_version {net}");
    let sha: String = c.call("web3_sha3", ("0x68656c6c6f",)).await.unwrap();
    assert_eq!(sha, "0x1c8aff950685c2ed4bc3174f3472287b56d9517b9c948127319a09a7a36deac8", "{name}");

    // modules
    let mods = c.supported_modules().await.unwrap();
    for m in ["eth", "net", "web3", "rpc", "admin"] {
        assert_eq!(mods.get(m).map(String::as_str), Some("1.0"), "{name}: module {m} in {mods:?}");
    }

    // errors: unknown method, invalid params, missing params
    let e = c.call::<Value, _>("foo_bar", ()).await.unwrap_err();
    assert_eq!(e.error_code(), Some(-32601), "{name}");
    assert_eq!(e.to_string(), "the method foo_bar does not exist/is not available", "{name}");
    let e = c.call::<Value, _>("web3_sha3", ()).await.unwrap_err();
    assert_eq!(e.error_code(), Some(-32602), "{name}");
    assert_eq!(e.to_string(), "missing value for required argument 0", "{name}");
    let e = c.call::<Value, _>("web3_sha3", (5,)).await.unwrap_err();
    assert_eq!(e.error_code(), Some(-32602), "{name}");
    assert!(e.to_string().starts_with("invalid argument 0: json: cannot unmarshal non-string into Go value of type hexutil.Bytes"), "{name}: {e}");

    // batch
    let mut batch = vec![
        BatchElem::new("web3_sha3", ("0x68656c6c6f",)).unwrap(),
        BatchElem::new("no_such_method", ()).unwrap(),
        BatchElem::new("eth_chainId", ()).unwrap(),
    ];
    c.batch_call(&mut batch).await.unwrap();
    assert_eq!(batch[0].result_as::<String>().unwrap(), sha, "{name}");
    assert_eq!(batch[1].error.as_ref().unwrap().error_code(), Some(-32601), "{name}");
    assert_eq!(batch[2].result_as::<String>().unwrap(), id, "{name}");

    // block numbers advance (period 1)
    let a: String = c.call("eth_blockNumber", ()).await.unwrap();
    within(15, "a new block", async {
        loop {
            let b: String = c.call("eth_blockNumber", ()).await.unwrap();
            if b != a {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;

    // a call with a context that is already canceled
    let (ctx, cancel) = Context::background().with_cancel();
    cancel.cancel();
    assert!(c.call_context::<String, _>(&ctx, "eth_chainId", ()).await.is_err(), "{name}");
}

async fn subscription_checks(c: &quorum_rpc::Client, name: &str) {
    let (tx, mut rx) = mpsc::channel::<Value>(8);
    let sub = c.eth_subscribe(&Context::background(), tx, ("newHeads",)).await.unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(sub.id().starts_with("0x"), "{name}: subscription id {}", sub.id());
    let mut last: Option<u64> = None;
    for _ in 0..2 {
        let head = within(15, &format!("{name}: newHeads notification"), rx.recv()).await.expect("channel open");
        let num = u64::from_str_radix(head["number"].as_str().expect("number").trim_start_matches("0x"), 16).unwrap();
        assert!(head["hash"].as_str().unwrap().len() == 66, "{name}: {head}");
        if let Some(l) = last {
            assert_eq!(num, l + 1, "{name}: consecutive heads");
        }
        last = Some(num);
    }
    sub.unsubscribe().await;
    assert_eq!(within(5, "err closed", sub.err()).await, None, "{name}");
    // the server forgot the subscription: unsubscribing again says so
    let again: Result<bool, Error> = c.call("eth_unsubscribe", (sub.id(),)).await;
    assert_eq!(again.unwrap_err().to_string(), "subscription not found", "{name}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn geth_roundtrip() {
    if no_go_oracle() {
        return;
    }
    let geth = start_geth().await;

    let http = quorum_rpc::dial(&format!("http://{}", geth.http)).await.unwrap();
    client_checks(&http, "http").await;
    // HTTP has no subscriptions
    let (tx, _rx) = mpsc::channel::<Value>(1);
    let e = http.eth_subscribe(&Context::background(), tx, ("newHeads",)).await.err().expect("http cannot subscribe");
    assert_eq!(e, Error::NotificationsUnsupported, "http: {e:?}");

    let ws = quorum_rpc::dial(&format!("ws://{}", geth.ws)).await.unwrap();
    client_checks(&ws, "ws").await;
    subscription_checks(&ws, "ws").await;
    ws.close().await;

    if let Some(ipc_path) = &geth.ipc {
        let ipc = quorum_rpc::dial(ipc_path).await.unwrap();
        client_checks(&ipc, "ipc").await;
        subscription_checks(&ipc, "ipc").await;
        ipc.close().await;
    }
}

// ----- raw requests against geth and the Rust server -----

const IDLE: Duration = Duration::from_millis(400);

async fn raw_stream(mut conn: impl AsyncReadExt + AsyncWriteExt + Unpin, req: &str) -> String {
    let _ = conn.write_all(format!("{req}\n").as_bytes()).await;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 4096];
    loop {
        match tokio::time::timeout(IDLE, conn.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => out.extend_from_slice(&buf[..n]),
            _ => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn raw_http(addr: SocketAddr, req: &str) -> (i32, String, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        req.len()
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    within(10, "http response", s.read_to_end(&mut raw)).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("response head") + 4;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status: i32 = head.split(' ').nth(1).unwrap().parse().unwrap();
    let ctype = head
        .lines()
        .skip(1)
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-type").then(|| v.trim().to_string())
        })
        .unwrap_or_default();
    let mut body = raw[split..].to_vec();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let nl = body[i..].windows(2).position(|w| w == b"\r\n").unwrap() + i;
            let n = usize::from_str_radix(std::str::from_utf8(&body[i..nl]).unwrap().trim(), 16).unwrap();
            i = nl + 2;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&body[i..i + n]);
            i += n + 2;
        }
        body = out;
    }
    (status, ctype, String::from_utf8_lossy(&body).into_owned())
}

async fn raw_ws(addr: SocketAddr, req: &str) -> Vec<String> {
    let sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut conn, _) = tokio_tungstenite::client_async(format!("ws://{addr}"), sock).await.expect("ws handshake");
    conn.send(Message::Text(req.to_string().into())).await.unwrap();
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(IDLE, conn.next()).await {
            Err(_) => break,
            Ok(Some(Ok(Message::Text(t)))) => out.push(t.to_string()),
            Ok(Some(Ok(_))) => {}
            Ok(_) => {
                out.push("CLOSE".into());
                break;
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn geth_raw_requests_match_rust_server() {
    if no_go_oracle() {
        return;
    }
    let geth = start_geth().await;

    // The Rust server only has the `rpc` module; compare what does not depend on modules.
    let rust = Arc::new(Server::new());
    let rust_http = http_test_server(rpc_http_handler(&rust)).await;
    let rust_ws = http_test_server(rust.websocket_handler(&["*".to_string()])).await;
    let rust_ipc = if unix_sockets_available() {
        let path = ipc_endpoint();
        let l = Arc::new(quorum_rpc::ipc::ipc_listen(&path).unwrap());
        let (s, l2) = (rust.clone(), l.clone());
        tokio::spawn(async move {
            let _ = s.serve_listener(&*l2).await;
        });
        Some((path, l))
    } else {
        None
    };

    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/replay");
    let all: Vec<String> = serde_json::from_slice(&std::fs::read(format!("{dir}/requests.json")).unwrap()).unwrap();
    // `rpc_modules` lists different modules, `*_subscribe` works on geth's stream transports,
    // and a response to the two documents of one stream arrives in scheduling order.
    let reqs: Vec<&String> =
        all.iter().filter(|r| !r.contains("rpc_modules") && !r.contains("_subscribe") && !r.contains("}{") && !r.contains("test_nums")).collect();
    assert!(reqs.len() > 100, "{} requests", reqs.len());

    let (geth_http, geth_ws, geth_ipc) = (geth.http, geth.ws, geth.ipc.clone());
    let rust_ipc_path = rust_ipc.as_ref().map(|(p, _)| p.clone());
    let (rust_http_addr, rust_ws_addr) = (rust_http.addr(), rust_ws.addr());
    let results: Vec<Option<String>> = futures_util::stream::iter(reqs.iter().map(|req| {
        let (req, geth_ipc, rust_ipc_path) = (req.to_string(), geth_ipc.clone(), rust_ipc_path.clone());
        async move {
            let (g_http, r_http) = tokio::join!(raw_http(geth_http, &req), raw_http(rust_http_addr, &req));
            let (g_ws, r_ws) = tokio::join!(raw_ws(geth_ws, &req), raw_ws(rust_ws_addr, &req));
            let (g_ipc, r_ipc) = match (geth_ipc, rust_ipc_path) {
                (Some(gp), Some(rp)) => tokio::join!(
                    async { Some(raw_stream(tokio::net::UnixStream::connect(&gp).await.unwrap(), &req).await) },
                    async { Some(raw_stream(tokio::net::UnixStream::connect(&rp).await.unwrap(), &req).await) }
                ),
                _ => (None, None),
            };
            (g_http != r_http || g_ws != r_ws || g_ipc != r_ipc).then(|| {
                format!("MISMATCH {req:?}\n http geth {g_http:?}\n http rust {r_http:?}\n ws geth {g_ws:?}\n ws rust {r_ws:?}\n ipc geth {g_ipc:?}\n ipc rust {r_ipc:?}")
            })
        }
    }))
    .buffered(8)
    .collect()
    .await;
    let mut bad = 0;
    for m in results.into_iter().flatten() {
        bad += 1;
        eprintln!("{m}");
    }
    eprintln!("{} raw requests x HTTP/WS/IPC compared with geth, {} mismatching", reqs.len(), bad);
    assert_eq!(bad, 0);
    if let Some((_, l)) = &rust_ipc {
        l.close();
    }
    rust.stop();
}
