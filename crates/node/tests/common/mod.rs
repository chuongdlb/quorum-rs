//! Helpers shared by the node tests: Go's `utils_test.go` plus the HTTP/WS helpers of
//! `rpcstack_test.go` and `api_test.go`.
#![allow(dead_code)]

use quorum_node::{Error, Lifecycle};
use std::any::Any;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// `ioutil.TempDir("", prefix)`.
pub struct TempDir(pub std::path::PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> TempDir {
        TempDir::new_in(&std::env::temp_dir(), prefix)
    }

    /// A directory below `root` (a short root keeps unix socket paths under the 104 byte limit).
    pub fn new_in(root: &std::path::Path, prefix: &str) -> TempDir {
        let mut r = [0u8; 4];
        std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").unwrap(), &mut r).unwrap();
        let p = root.join(format!("{}{}", prefix, u32::from_le_bytes(r)));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    pub fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Go `InstrumentedService`.
pub struct InstrumentedService {
    pub start: Option<String>,
    pub stop: Option<String>,
    pub start_hook: Option<Box<dyn Fn() + Send + Sync>>,
    pub stop_hook: Option<Box<dyn Fn() + Send + Sync>>,
}

impl InstrumentedService {
    pub fn new() -> InstrumentedService {
        InstrumentedService { start: None, stop: None, start_hook: None, stop_hook: None }
    }
}

impl Lifecycle for InstrumentedService {
    fn start(&self) -> Result<(), Error> {
        if let Some(h) = &self.start_hook {
            h();
        }
        match &self.start {
            Some(e) => Err(Error::Other(e.clone())),
            None => Ok(()),
        }
    }
    fn stop(&self) -> Result<(), Error> {
        if let Some(h) = &self.stop_hook {
            h();
        }
        match &self.stop {
            Some(e) => Err(Error::Other(e.clone())),
            None => Ok(()),
        }
    }
    fn type_name(&self) -> String {
        "*node.InstrumentedService".into()
    }
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// Go `Noop`.
pub struct Noop;

impl Lifecycle for Noop {
    fn start(&self) -> Result<(), Error> {
        Ok(())
    }
    fn stop(&self) -> Result<(), Error> {
        Ok(())
    }
    fn type_name(&self) -> String {
        "*node.Noop".into()
    }
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn header(&self, k: &str) -> String {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()).unwrap_or_default()
    }
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    loop {
        let Some(p) = b.windows(2).position(|w| w == b"\r\n") else { break };
        let n = usize::from_str_radix(std::str::from_utf8(&b[..p]).unwrap().split(';').next().unwrap().trim(), 16).unwrap_or(0);
        if n == 0 {
            break;
        }
        out.extend_from_slice(&b[p + 2..p + 2 + n]);
        b = &b[p + 2 + n + 2..];
    }
    out
}

/// A minimal HTTP/1.1 client (`Connection: close`). `host_override` replaces the Host header.
pub async fn http_request(method: &str, url: &str, headers: &[(&str, &str)], body: &[u8]) -> std::io::Result<Resp> {
    let rest = url.strip_prefix("http://").expect("http url");
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let mut s = tokio::net::TcpStream::connect(hostport).await?;
    let mut req = format!("{} {} HTTP/1.1\r\n", method, path);
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: {}\r\n", hostport));
    }
    for (k, v) in headers {
        req.push_str(&format!("{}: {}\r\n", k, v));
    }
    req.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
    // One write: a server that rejects the request early must not see the body arrive after
    // it closed the connection.
    let mut msg = req.into_bytes();
    msg.extend_from_slice(body);
    // A server may answer and close before the whole (oversized) body is written; the response
    // is still read in that case.
    let write_res = s.write_all(&msg).await;
    let mut raw = vec![];
    let read_res = s.read_to_end(&mut raw).await;
    if raw.is_empty() {
        write_res?;
        read_res?;
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.lines();
    let status: u16 = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))).collect();
    let mut body = raw[split + 4..].to_vec();
    if headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked")) {
        body = dechunk(&body);
    }
    Ok(Resp { status, headers, body })
}

/// Go `rpcRequest`: a JSON-RPC `rpc_modules` POST with extra headers.
pub async fn rpc_request(url: &str, extra: &[(&str, &str)]) -> Resp {
    let mut h = vec![("content-type", "application/json")];
    h.extend_from_slice(extra);
    http_request("POST", url, &h, br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules","params":[]}"#).await.expect("rpc request")
}

/// Go `wsRequest`: opens a WebSocket connection (with an optional Origin) and closes it.
pub async fn ws_request(url: &str, origin: &str) -> Result<(), String> {
    let ctx = quorum_rpc::Context::background();
    match quorum_rpc::dial_websocket(&ctx, url, origin).await {
        Ok(c) => {
            c.close().await;
            Ok(())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Go `checkRPC`: whether JSON-RPC works against the given URL.
pub async fn check_rpc(url: &str) -> bool {
    match quorum_rpc::dial(url).await {
        Ok(c) => {
            let r = c.supported_modules().await;
            c.close().await;
            r.is_ok()
        }
        Err(_) => false,
    }
}

/// Go `checkReachable`.
pub async fn check_reachable(rawurl: &str) -> bool {
    let u = rawurl.splitn(2, "://").nth(1).unwrap_or(rawurl);
    let host = u.split('/').next().unwrap();
    tokio::net::TcpStream::connect(host).await.is_ok()
}

/// Go `checkBodyOK`.
pub async fn check_body_ok(url: &str) -> bool {
    match http_request("GET", url, &[], b"").await {
        Ok(r) => r.status == 200 && r.body.len() >= 2 && &r.body[..2] == b"OK",
        Err(_) => false,
    }
}

/// Runs a future on a private runtime so the (synchronous) node API is not called from inside
/// a runtime.
pub fn block<F: std::future::Future>(f: F) -> F::Output {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()).block_on(f)
}
