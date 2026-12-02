//! A mixed Go/Rust raft cluster on one machine: Go members are the `geth` that wrote D4 (the
//! raft-aware Quorum binary), Rust members are a real `quorum_node::Node` with the p2p server,
//! the eth `Handler` in raft mode and the `RaftService` registered like `bin/geth` will do.
#![allow(dead_code)]

use super::*;
use std::path::{Path, PathBuf};
use quorum_common::{Address, U256};
use quorum_crypto::PrivateKey;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const GO_RAFTLO_GETH: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/gobin-raftlo/geth";
pub const GENESIS_RAFT: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/inputs/gen1/genesis-raft.json";
pub const SENDER_KEY: &str = "d2d978ce5b85e1e6be2500deff7620b35a95c09c91e29e4f716196fcafd67fc9";
pub const SENDER_ADDR: &str = "0x6D0DAd6F48f767ADd2Ae263534fCA1f1E47D5E89";

/// A listening port outside the ephemeral range (the OS hands the ephemeral ones to outgoing
/// connections, which then collide with a node bound a little later).
pub fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let seed = std::process::id().wrapping_mul(2654435761).wrapping_add(N.fetch_add(1, Ordering::SeqCst).wrapping_mul(40503));
    let mut x = seed as u64 | 1;
    loop {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let p = 20000 + (x % 20000) as u16;
        if std::net::TcpListener::bind(("0.0.0.0", p)).is_ok() && std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            // not handed out twice
            static USED: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
            let mut u = USED.lock().unwrap();
            if !u.contains(&p) {
                u.push(p);
                return p;
            }
        }
    }
}

pub fn wait_for<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        if Instant::now() > end {
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

thread_local! {
    static CONNS: std::cell::RefCell<std::collections::HashMap<u16, std::io::BufReader<std::net::TcpStream>>> = Default::default();
}

/// One JSON-RPC call over a kept-alive HTTP connection (a fresh connection per poll exhausts the
/// ephemeral ports with TIME_WAIT sockets when several clusters are polled at once).
pub fn rpc_call(port: u16, method: &str, params: serde_json::Value) -> serde_json::Value {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    for attempt in 0..2 {
        let r = CONNS.with(|c| {
            let mut c = c.borrow_mut();
            if !c.contains_key(&port) {
                let s = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connect {port}: {e}"))?;
                s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
                c.insert(port, std::io::BufReader::new(s));
            }
            let r = c.get_mut(&port).unwrap();
            let res = http_post(r, &body);
            if res.is_err() {
                c.remove(&port);
            }
            res
        });
        match r {
            Ok(b) => return serde_json::from_slice(&b).unwrap_or_else(|e| panic!("bad rpc reply {:?}: {e}", String::from_utf8_lossy(&b))),
            Err(e) if attempt == 1 => panic!("{method} on port {port}: {e}"),
            Err(_) => continue,
        }
    }
    unreachable!()
}

fn http_post(r: &mut std::io::BufReader<std::net::TcpStream>, body: &str) -> Result<Vec<u8>, String> {
    use std::io::BufRead;
    write!(r.get_mut(), "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).map_err(|e| e.to_string())?;
    let mut line = String::new();
    r.read_line(&mut line).map_err(|e| e.to_string())?;
    if !line.starts_with("HTTP/1.1 200") {
        return Err(format!("status line {line:?}"));
    }
    let (mut len, mut chunked) = (None, false);
    loop {
        line.clear();
        r.read_line(&mut line).map_err(|e| e.to_string())?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
        let l = line.to_ascii_lowercase();
        if let Some(v) = l.strip_prefix("content-length:") {
            len = v.trim().parse::<usize>().ok();
        }
        if l.starts_with("transfer-encoding:") && l.contains("chunked") {
            chunked = true;
        }
    }
    let mut out = Vec::new();
    if chunked {
        loop {
            line.clear();
            r.read_line(&mut line).map_err(|e| e.to_string())?;
            let n = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0"), 16).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; n + 2];
            r.read_exact(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
    } else {
        let n = len.ok_or("no content-length")?;
        out.resize(n, 0);
        r.read_exact(&mut out).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

pub fn hex_u64(v: &serde_json::Value) -> u64 {
    u64::from_str_radix(v.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

/// A datadir of a cluster member (initialised with the raft genesis, node key written).
#[derive(Clone)]
pub struct Spec {
    pub dir: PathBuf,
    pub key: PrivateKey,
    pub p2p: u16,
    pub raft: u16,
    pub http: u16,
}

impl Spec {
    /// `enode://<pub>@127.0.0.1:<p2p>?discport=0&raftport=<raft>`
    pub fn enode(&self) -> String {
        let pk = quorum_crypto::from_ecdsa_pub(&self.key.public_key());
        format!("enode://{}@127.0.0.1:{}?discport=0&raftport={}", hex_enc(&pk[1..]), self.p2p, self.raft)
    }
}

/// Creates the datadir (`geth init` with the raft genesis) with a fresh node key.
pub fn new_spec(root: &Path, name: &str) -> Spec {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join("geth")).unwrap();
    let key = quorum_crypto::generate_key();
    quorum_crypto::save_ecdsa(dir.join("geth/nodekey"), &key).unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let out = Command::new(GO_RAFTLO_GETH).arg("--datadir").arg(&dir).arg("init").arg(GENESIS_RAFT).env("HOME", &home).env("PRIVATE_CONFIG", "ignore").output().expect("geth init");
    assert!(out.status.success(), "geth init: {}", String::from_utf8_lossy(&out.stderr));
    Spec { dir, key, p2p: free_port(), raft: free_port(), http: free_port() }
}

pub fn write_static_nodes(specs: &[Spec], members: &[&Spec]) {
    let urls: Vec<String> = members.iter().map(|s| s.enode()).collect();
    for s in specs {
        std::fs::write(s.dir.join("static-nodes.json"), serde_json::to_string(&urls).unwrap()).unwrap();
    }
}

// ---------------------------------------------------------------------------------------------

pub struct GoMember {
    pub spec: Spec,
    pub child: Child,
    pub log: PathBuf,
}

/// A single JSON-RPC call on a fresh connection that gives up after `secs` seconds.
fn rpc_probe(port: u16, secs: u64) -> bool {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "raft_leader", "params": []}).to_string();
    let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else { return false };
    s.set_read_timeout(Some(Duration::from_secs(secs))).unwrap();
    if write!(s, "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).is_err() {
        return false;
    }
    let mut buf = [0u8; 1];
    matches!(s.read(&mut buf), Ok(n) if n > 0)
}

/// How many Go members had to be restarted because they hung on a lock inversion of Quorum's
/// raft handler (`addPeer` holds `pm.mu` while the p2p server loop waits for it in `peerExist`).
pub static GO_DEADLOCK_RESTARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn start_go(spec: &Spec, join_existing: u16, work: &Path) -> GoMember {
    for attempt in 0..4 {
        let mut m = spawn_go(spec, join_existing, work);
        // a Go member whose handler deadlocks answers nothing (also not `raft_leader`) for ever
        let end = Instant::now() + Duration::from_secs(5);
        let mut hung = false;
        while Instant::now() < end {
            if !rpc_probe(m.spec.http, 3) {
                hung = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if !hung {
            return m;
        }
        println!("Go member on port {} hung at start (attempt {attempt}, log {}): restarting it", m.spec.http, m.log.display());
        GO_DEADLOCK_RESTARTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        m.kill();
    }
    panic!("a Go member kept hanging at start");
}

fn spawn_go(spec: &Spec, join_existing: u16, work: &Path) -> GoMember {
    std::fs::create_dir_all(work).unwrap();
    let toml = work.join(format!("{}.toml", spec.http));
    std::fs::write(&toml, format!("[Node.P2P]\nListenAddr = \"127.0.0.1:{}\"\nNoDiscovery = true\nDiscoveryV5 = false\n", spec.p2p)).unwrap();
    let logp = work.join(format!("go-{}-{}.log", spec.http, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
    let log = std::fs::File::create(&logp).unwrap();
    let home = work.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut c = Command::new(GO_RAFTLO_GETH);
    c.arg("--datadir").arg(&spec.dir).arg("--config").arg(&toml).args(["--nodiscover", "--nat", "none", "--ipcdisable", "--networkid", "2026", "--syncmode", "full", "--http", "--http.addr", "127.0.0.1", "--http.port"]).arg(spec.http.to_string()).args(["--http.api", "admin,eth,net,web3,txpool,debug,personal,raft", "--allow-insecure-unlock", "--verbosity", "3", "--raft", "--raftport"]).arg(spec.raft.to_string()).args(["--raftblocktime", "50"]);
    if join_existing > 0 {
        c.arg("--raftjoinexisting").arg(join_existing.to_string());
    }
    let child = c.env("HOME", &home).env("PRIVATE_CONFIG", "ignore").stdout(Stdio::null()).stderr(log).spawn().expect("spawn go geth");
    let mut m = GoMember { spec: spec.clone(), child, log: logp };
    wait_for("go rpc", 180, || {
        if let Some(st) = m.child.try_wait().unwrap() {
            panic!("go geth exited early: {st}; log {}", m.log.display());
        }
        std::net::TcpStream::connect(("127.0.0.1", m.spec.http)).ok().map(|_| ())
    });
    m
}

impl GoMember {
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    pub fn stop(&mut self) -> i32 {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGINT);
        }
        let end = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st.code().unwrap_or(-1);
            }
            if Instant::now() > end {
                let _ = self.child.kill();
                panic!("go geth did not stop");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for GoMember {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------------------------

pub struct RustMember {
    pub spec: Spec,
    pub child: Child,
    pub log: PathBuf,
}

/// Starts the `raft-member` binary (see `tests/bin/raft_member.rs`) on the datadir.
pub fn start_rust(spec: &Spec, join_existing: u16, work: &Path) -> RustMember {
    std::fs::create_dir_all(work).unwrap();
    let logp = work.join(format!("rust-{}-{}.log", spec.http, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
    let log = std::fs::File::create(&logp).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_raft-member"))
        .arg(&spec.dir)
        .args([spec.p2p.to_string(), spec.raft.to_string(), spec.http.to_string(), join_existing.to_string()])
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("spawn raft-member");
    let mut m = RustMember { spec: spec.clone(), child, log: logp };
    wait_for("rust member rpc", 180, || {
        if let Some(st) = m.child.try_wait().unwrap() {
            panic!("raft-member exited early: {st}; log {}:\n{}", m.log.display(), std::fs::read_to_string(&m.log).unwrap_or_default().lines().rev().take(15).collect::<Vec<_>>().join("\n"));
        }
        std::net::TcpStream::connect(("127.0.0.1", m.spec.http)).ok().map(|_| ())
    });
    m
}

impl RustMember {
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    /// SIGTERM: the node closes cleanly.
    pub fn stop(&mut self) -> i32 {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st.code().unwrap_or(-1);
            }
            if Instant::now() > end {
                let _ = self.child.kill();
                panic!("raft-member did not stop");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for RustMember {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------------------------

pub enum Member {
    Go(GoMember),
    Rust(RustMember),
}

impl Member {
    pub fn spec(&self) -> &Spec {
        match self {
            Member::Go(g) => &g.spec,
            Member::Rust(r) => &r.spec,
        }
    }
    pub fn is_go(&self) -> bool {
        matches!(self, Member::Go(_))
    }
    pub fn call(&self, m: &str, p: serde_json::Value) -> serde_json::Value {
        rpc_call(self.spec().http, m, p)
    }
    pub fn head(&self) -> u64 {
        match self {
            Member::Go(g) => hex_u64(&rpc_call(g.spec.http, "eth_blockNumber", serde_json::json!([]))["result"]),
            Member::Rust(r) => rpc_call(r.spec.http, "tst_head", serde_json::json!([]))["result"].as_u64().unwrap(),
        }
    }
    pub fn hash_at(&self, n: u64) -> String {
        match self {
            Member::Go(g) => {
                let v = rpc_call(g.spec.http, "eth_getBlockByNumber", serde_json::json!([format!("{:#x}", n), false]));
                v["result"]["hash"].as_str().unwrap_or("").to_string()
            }
            Member::Rust(r) => rpc_call(r.spec.http, "tst_hashAt", serde_json::json!([n]))["result"].as_str().unwrap_or("").to_string(),
        }
    }
    pub fn role(&self) -> String {
        self.call("raft_role", serde_json::json!([]))["result"].as_str().unwrap_or("").to_string()
    }
    pub fn leader(&self) -> Option<String> {
        self.call("raft_leader", serde_json::json!([]))["result"].as_str().map(|s| s.to_string())
    }
    pub fn cluster(&self) -> serde_json::Value {
        self.call("raft_cluster", serde_json::json!([]))["result"].clone()
    }
    /// Sends a signed raw transaction to this member's own pool.
    pub fn send_raw(&self, raw: &[u8]) {
        match self {
            Member::Go(g) => {
                let v = rpc_call(g.spec.http, "eth_sendRawTransaction", serde_json::json!([format!("0x{}", hex_enc(raw))]));
                assert!(v.get("error").is_none(), "go rejected tx: {v}");
            }
            Member::Rust(r) => {
                let v = rpc_call(r.spec.http, "tst_sendRaw", serde_json::json!([format!("0x{}", hex_enc(raw))]));
                assert!(v.get("error").is_none(), "rust rejected tx: {v}");
            }
        }
    }
    /// A number from the `tst` namespace of a Rust member.
    pub fn tst(&self, method: &str) -> u64 {
        match self {
            Member::Rust(r) => rpc_call(r.spec.http, method, serde_json::json!([]))["result"].as_u64().unwrap(),
            Member::Go(_) => panic!("tst_ methods exist on Rust members only"),
        }
    }
    /// SIGKILL.
    pub fn kill(&mut self) {
        match self {
            Member::Go(g) => g.kill(),
            Member::Rust(r) => r.kill(),
        }
    }
}

pub fn signed_tx(nonce: u64, to_byte: u8) -> Vec<u8> {
    let key = quorum_crypto::hex_to_ecdsa(SENDER_KEY).unwrap();
    let signer = quorum_types::latest_signer_for_chain_id(Some(U256::from(2026u64)));
    let tx = quorum_types::Transaction::new_transaction(nonce, Address::from_slice(&[to_byte; 20]), U256::from(1 + nonce), 21000, U256::ZERO, Vec::new());
    quorum_types::sign_tx(&tx, &*signer, &key).unwrap().marshal_binary()
}

/// The members that are up and agree: same head, same hash at every height in `from..=head`.
pub fn assert_same_chain(members: &[&Member], from: u64) -> u64 {
    let head = members[0].head();
    for m in members {
        assert_eq!(m.head(), head, "head of {}", m.spec().dir.display());
    }
    for n in from..=head {
        let h0 = members[0].hash_at(n);
        assert!(!h0.is_empty(), "no block {n}");
        for m in &members[1..] {
            assert_eq!(m.hash_at(n), h0, "block {n} differs on {}", m.spec().dir.display());
        }
    }
    head
}

pub fn wait_same_head(members: &[&Member], min_head: u64, secs: u64) -> u64 {
    wait_for("members to agree on the head", secs, || {
        let h = members[0].head();
        (h >= min_head && members.iter().all(|m| m.head() == h && m.hash_at(h) == members[0].hash_at(h))).then_some(h)
    })
}
