//! The contract extension service of the real binary: Go registers it (`RegisterExtensionService`)
//! only when a private transaction manager is in use, so `quorumExtension` is among the RPC
//! modules with `--ptm.url` and absent with `PRIVATE_CONFIG=ignore`. The calls it makes into the
//! node (`quorum_geth::node_backend`) are exercised against Go in
//! `acceptance/interop` (see the extension row notes in `PORTING.md`).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const GENESIS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/owner-genesis.json");
const MOCK_PTM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../acceptance/compat/mock_ptm.py");

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn rpc(port: u16, method: &str, params: &str) -> Option<serde_json::Value> {
    let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
    let req = format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    s.write_all(req.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    serde_json::from_str(out.split("\r\n\r\n").nth(1)?).ok()
}

struct Proc(Child);
impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_node(root: &Path, name: &str, ptm: Option<u16>) -> (Proc, u16) {
    let dir = root.join(name);
    let o = Command::new(env!("CARGO_BIN_EXE_geth")).env("PRIVATE_CONFIG", "ignore").arg("--datadir").arg(&dir).arg("init").arg(GENESIS).output().unwrap();
    assert!(o.status.success(), "init: {}", String::from_utf8_lossy(&o.stderr));
    let (port, http) = (free_port(), free_port());
    let mut c = Command::new(env!("CARGO_BIN_EXE_geth"));
    c.arg("--datadir").arg(&dir).args(["--nodiscover", "--ipcdisable", "--networkid", "10", "--syncmode", "full", "--nat", "extip:127.0.0.1", "--port", &port.to_string()]);
    c.args(["--http", "--http.addr", "127.0.0.1", "--http.port", &http.to_string(), "--http.api", "admin,net,eth,web3,rpc,quorumExtension"]);
    match ptm {
        Some(p) => {
            c.env_remove("PRIVATE_CONFIG").args(["--ptm.url", &format!("http://127.0.0.1:{p}"), "--ptm.timeout", "5"]);
        }
        None => {
            c.env("PRIVATE_CONFIG", "ignore");
        }
    }
    let log = std::fs::File::create(root.join(format!("{name}.log"))).unwrap();
    let child = Proc(c.stdout(Stdio::null()).stderr(log).spawn().unwrap());
    let t = Instant::now();
    while !rpc(http, "net_version", "[]").map_or(false, |r| r.get("result").is_some()) {
        assert!(t.elapsed() < Duration::from_secs(90), "{name} did not come up; see {}", root.join(format!("{name}.log")).display());
        std::thread::sleep(Duration::from_millis(200));
    }
    (child, http)
}

fn modules(http: u16) -> serde_json::Value {
    rpc(http, "rpc_modules", "[]").expect("rpc answered")["result"].clone()
}

#[test]
fn the_extension_service_is_registered_only_with_a_private_transaction_manager() {
    let root: PathBuf = std::env::temp_dir().join(format!("ext-api-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // without a transaction manager: no quorumExtension namespace (Go: `private.IsQuorumPrivacyEnabled()` is false)
    let (_a, http) = start_node(&root, "plain", None);
    assert!(modules(http).get("quorumExtension").is_none(), "{}", modules(http));

    // with one (the mock Tessera): the namespace is served and starts with no extension in progress
    let ptm = free_port();
    let _mock = Proc(
        Command::new("python3")
            .args([MOCK_PTM, "--port", &ptm.to_string(), "--store"])
            .arg(root.join("ptm.json"))
            .arg("--keys")
            .arg("BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("python3"),
    );
    let t = Instant::now();
    while TcpStream::connect(format!("127.0.0.1:{ptm}")).is_err() {
        assert!(t.elapsed() < Duration::from_secs(20), "mock PTM did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
    let (_b, http) = start_node(&root, "private", Some(ptm));
    let m = modules(http);
    assert_eq!(m["quorumExtension"], "1.0", "{m}");
    let r = rpc(http, "quorumExtension_activeExtensionContracts", "[]").unwrap();
    assert!(r.get("error").is_none(), "{r}");
    assert_eq!(r["result"], serde_json::json!([]), "{r}");
    let _ = std::fs::remove_dir_all(&root);
}
