//! Differential tests of the Rust node against a live Go geth (GoQuorum 24.4.1) on copies of
//! the auditor's Go datadirs (rule 10 and rule 11 of PORTING.md).
//!
//! Defaults point at the real locations; set `QUORUM_NO_GO_ORACLE=1` to opt out (each test
//! then prints that it was skipped). Overrides: `QUORUM_GO_GETH`, `QUORUM_ARCHIVES`.
mod common;

use common::*;
use quorum_node::{Config, Error, Node};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

fn no_go_oracle() -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").map(|v| v == "1").unwrap_or(false) {
        eprintln!("SKIPPED: QUORUM_NO_GO_ORACLE=1 (no Go geth / datadir oracle)");
        return true;
    }
    false
}

fn go_geth() -> PathBuf {
    let p = PathBuf::from(std::env::var("QUORUM_GO_GETH").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/gobin/geth".into()));
    assert!(p.exists(), "Go geth oracle missing at {} (set QUORUM_NO_GO_ORACLE=1 to opt out)", p.display());
    p
}

fn archive(name: &str) -> PathBuf {
    let dir = std::env::var("QUORUM_ARCHIVES").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs".into());
    let p = PathBuf::from(dir).join(format!("{}.tar.gz", name));
    assert!(p.exists(), "datadir archive missing at {} (set QUORUM_NO_GO_ORACLE=1 to opt out)", p.display());
    p
}

/// Unpacks a fresh copy of a Go datadir archive; returns (temp root, datadir path).
fn unpack(name: &str) -> (TempDir, String) {
    let tmp = TempDir::new_in(std::path::Path::new("/tmp"), "qn");
    let st = Command::new("tar").arg("-xzf").arg(archive(name)).arg("-C").arg(&tmp.0).status().expect("tar");
    assert!(st.success());
    let data = tmp.0.join(name).join("data");
    assert!(data.is_dir(), "{} has no data dir", name);
    let d = data.to_string_lossy().into_owned();
    (tmp, d)
}

/// Whether a filesystem unix socket can be bound. The goal sandbox denies `socket(AF_UNIX)`,
/// so Go's IPC endpoint cannot open and the IPC-only checks fall back to the HTTP RPC endpoint.
fn unix_sockets_available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let p = format!("/tmp/qn-probe-{}-{}", std::process::id(), free_port());
        match std::os::unix::net::UnixListener::bind(&p) {
            Ok(l) => {
                drop(l);
                let _ = std::fs::remove_file(&p);
                true
            }
            Err(_) => false,
        }
    })
}

struct GoNode {
    child: Child,
    http: u16,
    p2p: u16,
    log: PathBuf,
}

impl GoNode {
    fn start(datadir: &str, extra: &[&str]) -> GoNode {
        let (http, p2p) = (free_port(), free_port());
        let log = PathBuf::from(datadir).with_extension("go.log");
        let mut args: Vec<String> = ["--datadir", datadir, "--nodiscover", "--nat", "none", "--networkid", "2026", "--syncmode", "full", "--verbosity", "3"].iter().map(|s| s.to_string()).collect();
        args.extend(["--port".into(), p2p.to_string(), "--http".into(), "--http.addr".into(), "127.0.0.1".into(), "--http.port".into(), http.to_string(), "--http.api".into(), "admin,web3,debug".into()]);
        args.extend(["--ws".into(), "--ws.addr".into(), "127.0.0.1".into(), "--ws.port".into(), http.to_string(), "--ws.api".into(), "admin,web3,debug".into()]);
        args.extend(extra.iter().map(|s| s.to_string()));
        if !unix_sockets_available() {
            args.push("--ipcdisable".into());
        }
        let child = Command::new(go_geth()).args(&args).env("PRIVATE_CONFIG", "ignore").stdout(Stdio::null()).stderr(std::fs::File::create(&log).unwrap()).spawn().expect("spawn geth");
        let mut n = GoNode { child, http, p2p, log };
        n.wait_ready();
        n
    }

    fn wait_ready(&mut self) {
        for _ in 0..2400 {
            if let Some(st) = self.child.try_wait().unwrap() {
                panic!("go geth exited early ({}): {}", st, std::fs::read_to_string(&self.log).unwrap_or_default());
            }
            if std::net::TcpStream::connect(("127.0.0.1", self.http)).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("go geth did not open its RPC port: {}", std::fs::read_to_string(&self.log).unwrap_or_default());
    }

    fn stop(&mut self) -> std::process::ExitStatus {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGINT) };
        self.child.wait().unwrap()
    }
}

impl Drop for GoNode {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Runs geth to completion and returns (exit code, stderr).
fn run_go(args: &[&str]) -> (i32, String) {
    let o = Command::new(go_geth()).args(args).env("PRIVATE_CONFIG", "ignore").output().expect("run geth");
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stderr).into_owned())
}

fn rust_config(datadir: &str, http: u16, p2p: u16) -> Config {
    let mut c = Config::default();
    c.name = "geth".into();
    c.data_dir = datadir.into();
    c.http_host = "127.0.0.1".into();
    c.http_port = http as i64;
    c.http_modules = vec!["admin".into(), "web3".into(), "debug".into()];
    c.http_virtual_hosts = vec!["localhost".into()];
    c.http_timeouts = quorum_rpc::http::DEFAULT_HTTP_TIMEOUTS;
    c.ws_host = "127.0.0.1".into();
    c.ws_port = http as i64;
    c.ws_modules = vec!["admin".into(), "web3".into(), "debug".into()];
    c.p2p.listen_addr = format!(":{}", p2p);
    c.p2p.no_discovery = true;
    c.p2p.max_peers = 50;
    c
}

fn post(port: u16, body: &str) -> String {
    post_to(port, "/", body)
}

fn post_to(port: u16, path: &str, body: &str) -> String {
    let r = block(http_request("POST", &format!("http://127.0.0.1:{}{}", port, path), &[("content-type", "application/json")], body.as_bytes())).unwrap();
    String::from_utf8(r.body).unwrap()
}

fn call(port: u16, method: &str, params: &str) -> String {
    post(port, &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{}","params":{}}}"#, method, params))
}

/// Replaces the run specific parts (ports, directories) so the answers of the two nodes can be
/// compared byte for byte. Ports are only replaced in their address/port-field contexts (the
/// `:port` suffix of host/URL/enode/listenAddr and the NodeInfo `"listener":port` field), not
/// as bare digit substrings: a bare replacement can hit five decimal digits inside a hex hash
/// (e.g. of web3_sha3) and turn a matching answer into a false mismatch.
fn norm(s: &str, ports: &[(u16, &str)], dirs: &[(&str, &str)]) -> String {
    let mut s = s.to_string();
    for (d, with) in dirs {
        s = s.replace(d, with);
    }
    for (p, with) in ports {
        s = s.replace(&format!(":{}", p), &format!(":{}", with));
        s = s.replace(&format!("\"listener\":{}", p), &format!("\"listener\":{}", with));
        s = s.replace(&format!("\"discovery\":{}", p), &format!("\"discovery\":{}", with));
    }
    s
}

struct Pair {
    go: GoNode,
    rs: Arc<Node>,
    rs_http: u16,
    rs_p2p: u16,
    go_dir: String,
    rs_dir: String,
    _t1: TempDir,
    _t2: TempDir,
}

impl Pair {
    fn start() -> Pair {
        Pair::start_with(&[], |_| {})
    }

    /// `go_flags` are extra geth flags, `tweak` applies the same settings to the Rust config.
    fn start_with(go_flags: &[&str], tweak: impl FnOnce(&mut Config)) -> Pair {
        let (t1, go_dir) = unpack("D10-keystore-txjournal");
        let (t2, rs_dir) = unpack("D10-keystore-txjournal");
        let go = GoNode::start(&go_dir, go_flags);
        let (rs_http, rs_p2p) = (free_port(), free_port());
        // Same version and identifier strings as the Go node reports, so the node names compare.
        let prefix = go_flags.iter().position(|f| *f == "--http.rpcprefix").map(|i| go_flags[i + 1]).unwrap_or("/");
        let cv = post_to(go.http, prefix, r#"{"jsonrpc":"2.0","id":1,"method":"web3_clientVersion","params":[]}"#);
        let v: serde_json::Value = serde_json::from_str(&cv).unwrap();
        let name = v["result"].as_str().unwrap().to_string();
        let parts: Vec<&str> = name.split('/').collect();
        let mut cfg = rust_config(&rs_dir, rs_http, rs_p2p);
        cfg.version = parts[1].trim_start_matches('v').to_string();
        tweak(&mut cfg);
        let rs = Node::new(&cfg).expect("rust node");
        rs.start().expect("start rust node");
        Pair { go, rs, rs_http, rs_p2p, go_dir, rs_dir, _t1: t1, _t2: t2 }
    }

    /// Calls `method` on both nodes and returns the normalized (go, rust) response bodies.
    fn both(&self, method: &str, params: &str) -> (String, String) {
        let g = call(self.go.http, method, params);
        let r = call(self.rs_http, method, params);
        let ports = |a: u16, b: u16| vec![(a, "11111"), (b, "22222")];
        (norm(&g, &ports(self.go.http, self.go.p2p), &[(&self.go_dir, "DATADIR")]), norm(&r, &ports(self.rs_http, self.rs_p2p), &[(&self.rs_dir, "DATADIR")]))
    }

    fn same(&self, method: &str, params: &str) {
        let (g, r) = self.both(method, params);
        assert_eq!(g, r, "{} {}: go and rust answers differ", method, params);
    }
}

/// Differential of the admin/web3/debug/rpc answers of a running Go geth and a running Rust
/// node on two copies of the same Go datadir.
#[test]
fn admin_web3_debug_answers_match_go() {
    if no_go_oracle() {
        return;
    }
    let p = Pair::start();
    let h = "0x68656c6c6f20776f726c64";
    for (m, params) in [
        ("web3_sha3", format!(r#"["{}"]"#, h)),
        ("web3_sha3", r#"["0x"]"#.into()),
        ("web3_sha3", r#"["hello"]"#.into()),
        ("web3_sha3", r#"["0xzz"]"#.into()),
        ("web3_sha3", r#"["0x123"]"#.into()),
        ("web3_sha3", "[]".into()),
        ("web3_sha3", r#"["0x00","0x01"]"#.into()),
        ("web3_sha3", "[1]".into()),
        ("web3_sha3", "null".into()),
        ("web3_sha3", r#"{"a":1}"#.into()),
        ("rpc_modules", "[]".into()),
        ("admin_peers", "[]".into()),
        ("admin_qpeers", "[]".into()),
        ("admin_qnodeInfo", "[]".into()),
        ("admin_datadir", "[]".into()),
        ("admin_addPeer", r#"["foo"]"#.into()),
        ("admin_addPeer", "[]".into()),
        ("admin_removePeer", r#"["enode://bad"]"#.into()),
        ("admin_addTrustedPeer", r#"["foo"]"#.into()),
        ("admin_removeTrustedPeer", r#"["foo"]"#.into()),
        ("admin_startHTTP", "[]".into()),
        ("admin_startRPC", "[]".into()),
        ("admin_startWS", "[]".into()),
        ("admin_nosuch", "[]".into()),
        ("debug_verbosity", "[3]".into()),
        ("debug_verbosity", r#"["x"]"#.into()),
        ("debug_vmodule", r#"["foo=3"]"#.into()),
        ("debug_vmodule", r#"["bad"]"#.into()),
        ("debug_backtraceAt", r#"["x.go:1"]"#.into()),
        ("debug_backtraceAt", r#"["bad"]"#.into()),
        ("debug_setGCPercent", "[100]".into()),
        ("debug_setGCPercent", "[50]".into()),
        ("debug_freeOSMemory", "[]".into()),
    ] {
        p.same(m, &params);
    }
    // valid enode URL answers
    let enode = "enode://bf6969319fa5183cbcd9aa98f527a0bda8e20d0f7cc09e56e718627a9a3485206f56cc0936ce7b170e1fcd1083bcfc153f9bc7b545d4accf6870bc3e42b3920c@127.0.0.1:62150";
    for m in ["admin_addPeer", "admin_removePeer", "admin_addTrustedPeer", "admin_removeTrustedPeer"] {
        p.same(m, &format!(r#"["{}"]"#, enode));
    }
    // batch
    let b = r#"[{"jsonrpc":"2.0","id":1,"method":"web3_sha3","params":["0x00"]},{"jsonrpc":"2.0","id":2,"method":"admin_datadir"},{"jsonrpc":"2.0","id":3,"method":"nope"}]"#;
    let (g, r) = (post(p.go.http, b), post(p.rs_http, b));
    assert_eq!(norm(&g, &[], &[(&p.go_dir, "D")]), norm(&r, &[], &[(&p.rs_dir, "D")]));

    // clientVersion: identical but for the runtime component
    let (g, r) = p.both("web3_clientVersion", "[]");
    let strip = |s: &str| s.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap();
    assert_eq!(strip(&g), strip(&r));

    // nodeInfo: same node identity (the nodekey of the Go datadir is reused), same shape
    let (g, r) = p.both("admin_nodeInfo", "[]");
    let (g, r): (serde_json::Value, serde_json::Value) = (
        serde_json::from_str(&g).unwrap_or_else(|e| panic!("go nodeInfo {}: {}", e, g)),
        serde_json::from_str(&r).unwrap_or_else(|e| panic!("rust nodeInfo {}: {}", e, r)),
    );
    for k in ["id", "ip", "listenAddr", "name", "plugins"] {
        if k == "name" {
            assert_eq!(strip(g["result"][k].as_str().unwrap()), strip(r["result"][k].as_str().unwrap()), "nodeInfo.name");
        } else {
            assert_eq!(g["result"][k], r["result"][k], "nodeInfo.{}", k);
        }
    }
    assert_eq!(g["result"]["enode"], r["result"]["enode"], "enode URL");
    let keys = |v: &serde_json::Value| v["result"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&g), keys(&r));
    assert_eq!(g["result"]["ports"], r["result"]["ports"]);
    drop(p);
}

/// HTTP and WebSocket behaviour of the stack: status codes, headers, vhost/CORS rejections,
/// body size limits, WS origin checks.
#[test]
fn http_and_ws_behaviour_matches_go() {
    if no_go_oracle() {
        return;
    }
    let p = Pair::start();
    let big = vec![b' '; 5 * 1024 * 1024 + 1];
    let cases: Vec<(&str, &str, Vec<(&str, &str)>, Vec<u8>)> = vec![
        ("POST", "/", vec![("content-type", "application/json")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules","params":[]}"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json; charset=utf-8")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules"}"#.to_vec()),
        ("GET", "/", vec![], vec![]),
        ("GET", "/?x=1", vec![], vec![]),
        ("GET", "/nope", vec![], vec![]),
        ("POST", "/nope", vec![("content-type", "application/json")], b"{}".to_vec()),
        ("POST", "/", vec![("content-type", "text/plain")], b"{}".to_vec()),
        ("POST", "/", vec![], b"{}".to_vec()),
        ("PUT", "/", vec![("content-type", "application/json")], b"{}".to_vec()),
        ("DELETE", "/", vec![], vec![]),
        ("OPTIONS", "/", vec![("origin", "http://evil.com"), ("access-control-request-method", "POST")], vec![]),
        ("POST", "/", vec![("content-type", "application/json"), ("origin", "http://evil.com")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules"}"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json"), ("host", "evil.com")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules"}"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json"), ("host", "localhost")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules"}"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json"), ("host", "localhost:1234")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules"}"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json"), ("host", "[::1]:80")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules"}"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json")], b"{not json".to_vec()),
        ("POST", "/", vec![("content-type", "application/json")], b"[]".to_vec()),
        ("POST", "/", vec![("content-type", "application/json")], b"".to_vec()),
        ("POST", "/", vec![("content-type", "application/json")], br#"[{"jsonrpc":"2.0","id":1,"method":"web3_sha3","params":["0x00"]},{"jsonrpc":"2.0","method":"web3_sha3","params":["0x00"]}]"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json"), ("accept-encoding", "gzip")], br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules"}"#.to_vec()),
        ("POST", "/", vec![("content-type", "application/json")], big.clone()),
    ];
    for (i, (m, path, hdrs, body)) in cases.iter().enumerate() {
        let run = |port: u16| {
            let mut h: Vec<(&str, &str)> = hdrs.clone();
            let _ = &mut h;
            block(http_request(m, &format!("http://127.0.0.1:{}{}", port, path), &h, body))
        };
        let (g, r) = (run(p.go.http), run(p.rs_http));
        let (g, r) = match (g, r) {
            (Ok(g), Ok(r)) => (g, r),
            (g, r) => panic!("case {} {} {}: no HTTP response (go: {:?}, rust: {:?})", i, m, path, g.as_ref().err(), r.as_ref().err()),
        };
        assert_eq!(g.status, r.status, "case {} {} {} {:?}: status", i, m, path, hdrs);
        for k in ["content-type", "access-control-allow-origin", "access-control-allow-methods", "access-control-allow-headers", "content-encoding", "allow", "vary"] {
            assert_eq!(g.header(k), r.header(k), "case {} {} {} {:?}: header {}", i, m, path, hdrs, k);
        }
        // gzip output of Go's compress/flate and of flate2 differ byte-wise; the payloads match
        let plain = |r: &Resp| -> Vec<u8> {
            if r.header("content-encoding") == "gzip" {
                let mut out = vec![];
                std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&r.body[..]), &mut out).unwrap();
                out
            } else {
                r.body.clone()
            }
        };
        assert_eq!(plain(&g), plain(&r), "case {} {} {} {:?}: body", i, m, path, hdrs);
    }
    // WebSocket origins: default config accepts same-host origins and no origin
    for origin in ["", "http://evil.com", "http://127.0.0.1", "http://localhost", "https://127.0.0.1:1"] {
        let g = block(ws_request(&format!("ws://127.0.0.1:{}", p.go.http), origin)).is_ok();
        let r = block(ws_request(&format!("ws://127.0.0.1:{}", p.rs_http), origin)).is_ok();
        assert_eq!(g, r, "ws origin {:?}: go accepts={} rust accepts={}", origin, g, r);
    }
    drop(p);
}

/// Rule 10, LOCK semantics both ways, nodekey reuse, IPC path.
#[test]
fn datadir_lock_nodekey_and_ipc_interop() {
    if no_go_oracle() {
        return;
    }
    let have_unix = unix_sockets_available();
    let (_t, dir) = unpack("D10-keystore-txjournal");

    // 1. The archive was written by a real Go node; its nodekey must be read as is.
    let key_before = std::fs::read(format!("{}/geth/nodekey", dir)).unwrap();
    let mut cfg = Config::default();
    cfg.name = "geth".into();
    cfg.data_dir = dir.clone();
    let rust_key = cfg.node_key();
    assert_eq!(std::fs::read(format!("{}/geth/nodekey", dir)).unwrap(), key_before, "an existing nodekey must not be rewritten");

    // 2. Go is running on the datadir: the Rust node must refuse with ErrDatadirUsed.
    let mut go = GoNode::start(&dir, &[]);
    let ipc_path = cfg_ipc(&dir);
    if have_unix {
        assert!(std::path::Path::new(&ipc_path).exists(), "Go IPC endpoint is not at the path the Rust config computes: {}", ipc_path);
    } else {
        // Go and Rust both resolve the default endpoint to <datadir>/geth.ipc; the sandbox
        // simply does not let either process bind it.
        assert_eq!(std::path::Path::new(&ipc_path), std::path::Path::new(&dir).join("geth.ipc"));
    }
    match Node::new(&cfg) {
        Err(Error::DatadirUsed) => {}
        Err(e) => panic!("expected ErrDatadirUsed, got {}", e),
        Ok(_) => panic!("Rust node opened a datadir locked by a running Go node"),
    }
    // Go and Rust agree on the node identity (admin_nodeInfo id == public key of the nodekey)
    let ni: serde_json::Value = serde_json::from_str(&call(go.http, "admin_nodeInfo", "[]")).unwrap();
    let want_id = quorum_p2p::enode::new_v4(&rust_key.public_key(), None, 0, 0).id().to_string();
    assert_eq!(ni["result"]["id"].as_str().unwrap(), want_id);
    let st = go.stop();
    assert!(st.success(), "go geth exit: {}", st);

    // 3. Rust holds the datadir: Go must refuse with the same error and exit non-zero.
    cfg.p2p.no_discovery = true;
    let rs_http = free_port();
    if have_unix {
        cfg.ipc_path = "geth.ipc".into();
    } else {
        cfg.http_host = "127.0.0.1".into();
        cfg.http_port = rs_http as i64;
        cfg.http_modules = vec!["admin".into(), "web3".into(), "debug".into()];
    }
    let node = Node::new(&cfg).expect("rust node after go stopped");
    node.start().expect("start");
    let mut go_args: Vec<String> = vec![
        "--datadir".into(),
        dir.clone(),
        "--nodiscover".into(),
        "--nat".into(),
        "none".into(),
        "--networkid".into(),
        "2026".into(),
        "--port".into(),
        free_port().to_string(),
        "--http".into(),
        "--http.port".into(),
        free_port().to_string(),
    ];
    if !have_unix {
        go_args.push("--ipcdisable".into());
    }
    let go_args_ref: Vec<&str> = go_args.iter().map(String::as_str).collect();
    let (code, stderr) = run_go(&go_args_ref);
    assert_ne!(code, 0, "Go geth started on a datadir locked by Rust: {}", stderr);
    assert!(stderr.contains("datadir already used by another process"), "unexpected Go error: {}", stderr);

    // 4. The Rust endpoint can be used by a Go client.
    if have_unix {
        let ipc = node.ipc_endpoint();
        assert_eq!(ipc, ipc_path, "IPC path differs between Go and Rust");
        let o = Command::new(go_geth()).args(["attach", &ipc, "--exec", "admin.datadir"]).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert_eq!(out.trim(), format!("\"{}\"", dir), "go attach to Rust IPC failed: {}", String::from_utf8_lossy(&o.stderr));
        let o = Command::new(go_geth()).args(["attach", &ipc, "--exec", "admin.nodeInfo.id"]).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), format!("\"{}\"", want_id));
    } else {
        // No unix sockets in the sandbox: the Go client attaches to the Rust HTTP endpoint
        // (the same admin API), while the IPC path naming was compared above.
        assert_eq!(node.ipc_endpoint(), "");
        let url = format!("http://127.0.0.1:{}", rs_http);
        let o = Command::new(go_geth()).args(["attach", &url, "--exec", "admin.datadir"]).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert_eq!(out.trim(), format!("\"{}\"", dir), "go attach to Rust HTTP RPC failed: {}", String::from_utf8_lossy(&o.stderr));
        let o = Command::new(go_geth()).args(["attach", &url, "--exec", "admin.nodeInfo.id"]).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), format!("\"{}\"", want_id));
    }
    node.close().unwrap();
    assert_eq!(std::fs::read(format!("{}/geth/nodekey", dir)).unwrap(), key_before);

    // 5. After the Rust node closed, Go can take the datadir again.
    let mut go = GoNode::start(&dir, &[]);
    let ni2: serde_json::Value = serde_json::from_str(&call(go.http, "admin_nodeInfo", "[]")).unwrap();
    assert_eq!(ni2["result"]["id"], ni["result"]["id"]);
    go.stop();
}

fn cfg_ipc(dir: &str) -> String {
    let mut c = Config::default();
    c.data_dir = dir.into();
    c.ipc_path = "geth.ipc".into();
    c.ipc_endpoint()
}

/// static-nodes.json written by a real Go node (a raft datadir) is read as it is.
#[test]
fn static_nodes_of_go_datadir_are_read() {
    if no_go_oracle() {
        return;
    }
    let (_t, dir) = unpack("D4-raft");
    let raw = std::fs::read_to_string(format!("{}/static-nodes.json", dir)).unwrap();
    let want: Vec<String> = serde_json::from_str(&raw).unwrap();
    let mut cfg = Config::default();
    cfg.name = "geth".into();
    cfg.data_dir = dir.clone();
    let got: Vec<String> = cfg.static_nodes().iter().map(|n| n.to_string()).collect();
    assert_eq!(got.len(), 1);
    assert_eq!(got, want, "static node URL roundtrip (incl. raftport/discport)");
    assert!(cfg.trusted_nodes().is_empty());
    // A node named otherwise looks in its instance directory instead
    cfg.name = "other".into();
    assert!(cfg.static_nodes().is_empty());
}

/// The same differential with CORS origins, virtual hosts, WebSocket origins and path prefixes
/// configured on both nodes (so allowed-origin echo, preflight headers and rejections are
/// actually compared, not empty against empty).
#[test]
fn cors_vhosts_ws_origins_and_prefixes_match_go() {
    if no_go_oracle() {
        return;
    }
    let p = Pair::start_with(
        &["--http.corsdomain", "http://allowed.com,test.com", "--http.vhosts", "good.host,localhost", "--ws.origins", "http://allowed.com,https://other.org:8443", "--http.rpcprefix", "/pfx", "--ws.rpcprefix", "/wsp"],
        |c| {
            c.http_cors = vec!["http://allowed.com".into(), "test.com".into()];
            c.http_virtual_hosts = vec!["good.host".into(), "localhost".into()];
            c.ws_origins = vec!["http://allowed.com".into(), "https://other.org:8443".into()];
            c.http_path_prefix = "/pfx".into();
            c.ws_path_prefix = "/wsp".into();
        },
    );
    let body = br#"{"jsonrpc":"2.0","id":1,"method":"rpc_modules","params":[]}"#.to_vec();
    let json = ("content-type", "application/json");
    let mut cases: Vec<(&str, &str, Vec<(&str, &str)>, Vec<u8>)> = vec![];
    for path in ["/", "/pfx", "/pfx/x", "/pfx?a=1", "/wsp", "/other"] {
        cases.push(("POST", path, vec![json], body.clone()));
        cases.push(("GET", path, vec![], vec![]));
    }
    for origin in ["http://allowed.com", "test.com", "http://test.com", "http://evil.com", "", "null"] {
        let mut h = vec![json];
        if !origin.is_empty() {
            h.push(("origin", origin));
        }
        cases.push(("POST", "/pfx", h, body.clone()));
        cases.push(("OPTIONS", "/pfx", vec![("origin", origin), ("access-control-request-method", "POST"), ("access-control-request-headers", "content-type,x-custom")], vec![]));
    }
    for host in ["good.host", "good.host:8545", "localhost", "evil.host", "bad.host:1", "127.0.0.1", "[::1]", "GOOD.HOST"] {
        cases.push(("POST", "/pfx", vec![json, ("host", host)], body.clone()));
    }
    let (mut echoed, mut forbidden, mut not_found, mut ok) = (0, 0, 0, 0);
    for (i, (m, path, hdrs, body)) in cases.iter().enumerate() {
        let run = |port: u16| block(http_request(m, &format!("http://127.0.0.1:{}{}", port, path), hdrs, body));
        let (g, r) = (run(p.go.http).expect("go response"), run(p.rs_http).expect("rust response"));
        echoed += (g.header("access-control-allow-origin") != "") as u32;
        forbidden += (g.status == 403) as u32;
        not_found += (g.status == 404) as u32;
        ok += (g.status == 200) as u32;
        assert_eq!(g.status, r.status, "case {} {} {} {:?}: status", i, m, path, hdrs);
        for k in ["content-type", "access-control-allow-origin", "access-control-allow-methods", "access-control-allow-headers", "access-control-max-age", "access-control-allow-credentials", "access-control-expose-headers", "vary", "allow"] {
            assert_eq!(g.header(k), r.header(k), "case {} {} {} {:?}: header {}", i, m, path, hdrs, k);
        }
        assert_eq!(g.body, r.body, "case {} {} {} {:?}: body", i, m, path, hdrs);
    }
    // the comparison above must have seen the interesting outcomes, not only empty answers
    assert!(echoed > 0 && forbidden > 0 && not_found > 0 && ok > 0, "vacuous: echoed={} 403={} 404={} 200={}", echoed, forbidden, not_found, ok);
    // WebSocket: allowed origins, rejected origins, and the prefixes
    let (mut compared, mut accepted) = (0, 0);
    for path in ["/wsp", "/wsp/x", "/", "/pfx"] {
        for origin in ["", "http://allowed.com", "https://other.org:8443", "https://other.org", "http://evil.com", "http://127.0.0.1", "null"] {
            let g = block(ws_request(&format!("ws://127.0.0.1:{}{}", p.go.http, path), origin)).is_ok();
            let r = block(ws_request(&format!("ws://127.0.0.1:{}{}", p.rs_http, path), origin)).is_ok();
            assert_eq!(g, r, "ws {} origin {:?}: go accepts={} rust accepts={}", path, origin, g, r);
            compared += 1;
            accepted += g as u32;
        }
    }
    assert_eq!(compared, 28);
    assert!(accepted > 0 && accepted < compared, "vacuous ws origin comparison: accepted {}/{}", accepted, compared);
    drop(p);
}
