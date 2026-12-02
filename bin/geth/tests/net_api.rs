//! The answers a monitoring script reads from a validator, on two connected nodes of the real
//! binary: `net_peerCount` (the owner's health check) agrees with `admin_peers` and `net_listening`
//! with Go (`PublicNetAPI`: `hexutil.Uint(s.net.PeerCount())`, `s.net.Listening()` is `true`).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const GENESIS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/owner-genesis.json");

fn geth() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geth"));
    c.env("PRIVATE_CONFIG", "ignore");
    c
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn rpc(port: u16, method: &str, params: &str) -> Option<String> {
    let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
    let req = format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    s.write_all(req.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    out.split("\r\n\r\n").nth(1).map(str::to_string)
}

struct Node {
    child: Child,
    http: u16,
    dir: PathBuf,
}
impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(root: &Path, name: &str) -> Node {
    let dir = root.join(name);
    let o = geth().arg("--datadir").arg(&dir).arg("init").arg(GENESIS).output().unwrap();
    assert!(o.status.success(), "init: {}", String::from_utf8_lossy(&o.stderr));
    let (port, http) = (free_port(), free_port());
    let log = std::fs::File::create(root.join(format!("{name}.log"))).unwrap();
    let child = geth()
        .arg("--datadir")
        .arg(&dir)
        .args(["--nodiscover", "--ipcdisable", "--networkid", "10", "--syncmode", "full", "--nat", "extip:127.0.0.1", "--port", &port.to_string()])
        .args(["--http", "--http.addr", "127.0.0.1", "--http.port", &http.to_string(), "--http.api", "admin,net,eth,web3"])
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let n = Node { child, http, dir };
    let t = Instant::now();
    while !rpc(http, "net_version", "[]").map_or(false, |r| r.contains("result")) {
        assert!(t.elapsed() < Duration::from_secs(90), "{name} did not come up");
        std::thread::sleep(Duration::from_millis(200));
    }
    n
}

fn result(r: Option<String>) -> String {
    let r = r.expect("rpc answered");
    let v: serde_json::Value = serde_json::from_str(&r).unwrap_or_else(|e| panic!("{e}: {r}"));
    assert!(v.get("error").is_none(), "{r}");
    v["result"].to_string()
}

#[test]
fn net_peer_count_follows_the_connected_peers() {
    let root = std::env::temp_dir().join(format!("net-api-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let a = start(&root, "a");
    let b = start(&root, "b");
    assert_eq!(result(rpc(a.http, "net_peerCount", "[]")), "\"0x0\"");
    assert_eq!(result(rpc(a.http, "net_listening", "[]")), "true");

    let enode = result(rpc(a.http, "admin_nodeInfo", "[]"));
    let v: serde_json::Value = serde_json::from_str(&enode).unwrap();
    let url = v["enode"].as_str().unwrap().to_string();
    assert_eq!(result(rpc(b.http, "admin_addPeer", &format!("[\"{url}\"]"))), "true");

    // both sides see one peer, through net_peerCount and through admin_peers
    let t = Instant::now();
    loop {
        let (ca, cb) = (result(rpc(a.http, "net_peerCount", "[]")), result(rpc(b.http, "net_peerCount", "[]")));
        if ca == "\"0x1\"" && cb == "\"0x1\"" {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "net_peerCount a={ca} b={cb}; admin_peers a={} b={}", result(rpc(a.http, "admin_peers", "[]")), result(rpc(b.http, "admin_peers", "[]")));
        std::thread::sleep(Duration::from_millis(250));
    }
    for n in [&a, &b] {
        let peers: serde_json::Value = serde_json::from_str(&result(rpc(n.http, "admin_peers", "[]"))).unwrap();
        assert_eq!(peers.as_array().unwrap().len(), 1);
    }
    // the peer goes away: the count follows
    drop(b);
    let t = Instant::now();
    while result(rpc(a.http, "net_peerCount", "[]")) != "\"0x0\"" {
        assert!(t.elapsed() < Duration::from_secs(60), "peer count stayed at 1 after the peer left");
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = std::fs::remove_dir_all(a.dir.parent().unwrap());
}
