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

/// A listening port outside the Linux ephemeral range 32768..60999 (the OS hands ephemeral
/// ports to outgoing connections, which then collide with a node bound a little later).
pub fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let seed = std::process::id().wrapping_mul(2654435761).wrapping_add(N.fetch_add(1, Ordering::SeqCst).wrapping_mul(40503));
    let mut x = seed as u64 | 1;
    loop {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let p = 20000 + (x % 12000) as u16; // 20000..31999, below the ephemeral range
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
            Err(e) if attempt == 1 => {
                // A Go member that stops answering an RPC may be deadlocked inside the Go
                // runtime (e.g. the nested RLock in NodeInfo). SIGQUIT gives the goroutine dump
                // as evidence; kept in QUORUM_HANG_DUMP_DIR when set.
                dump_go_on_rpc_timeout(port, method, &e);
                panic!("{method} on port {port}: {e}")
            }
            Err(_) => continue,
        }
    }
    unreachable!()
}

/// One JSON-RPC call on a fresh connection with its own read timeout, without the panic and
/// 2x60 s retry of `rpc_call`: used to notice a Go member that stopped answering (the Go
/// `NodeInfo` recursive-RLock deadlock) and restart it like a Go member hung at start.
pub fn rpc_call_once(port: u16, method: &str, params: serde_json::Value, secs: u64) -> Result<serde_json::Value, String> {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    let s = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connect {port}: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(secs))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(secs))).unwrap();
    let mut r = std::io::BufReader::new(s);
    let b = http_post(&mut r, &body)?;
    serde_json::from_slice(&b).map_err(|e| format!("bad rpc reply on port {port} for {method}: {e}: {}", String::from_utf8_lossy(&b)))
}

/// The read timeout errors of `rpc_call_once` on Linux/macOS.
pub fn is_rpc_timeout(e: &str) -> bool {
    e.contains("timed out") || e.contains("temporarily unavailable") || e.contains("WouldBlock")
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


/// Maximum size of a member's log file (the head is kept; the rest is discarded).
pub const LOG_CAP: u64 = 16 * 1024 * 1024;

/// Copies the child's stdout and stderr into `path`, at most `LOG_CAP` bytes in all.
fn capped_log(child: &mut Child, path: &Path) {
    use std::sync::{Arc, Mutex};
    let f = Arc::new(Mutex::new((std::fs::File::create(path).unwrap(), 0u64)));
    fn pump(mut r: impl Read + Send + 'static, f: Arc<Mutex<(std::fs::File, u64)>>) {
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut g = f.lock().unwrap();
                if g.1 < LOG_CAP {
                    let take = n.min((LOG_CAP - g.1) as usize);
                    let _ = g.0.write_all(&buf[..take]);
                    g.1 += take as u64;
                    if g.1 >= LOG_CAP {
                        let _ = g.0.write_all(b"\n[log truncated by the test harness]\n");
                    }
                }
            }
        });
    }
    if let Some(o) = child.stdout.take() {
        pump(o, f.clone());
    }
    if let Some(e) = child.stderr.take() {
        pump(e, f);
    }
}

thread_local! {
    /// Go members started and Go members found hung at start by the current test thread.
    static GO_STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static GO_HANGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Go members that stopped answering an RPC mid-test (the Go `NodeInfo` recursive-RLock
/// deadlock) and were dumped and restarted in place, like a Go member hung at start.
static GO_MID_HANGS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn note_go_mid_hang() {
    GO_MID_HANGS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

pub fn go_mid_hangs() -> usize {
    GO_MID_HANGS.load(std::sync::atomic::Ordering::SeqCst)
}

/// `(go members started, go members that hung at start)` on this test thread.
pub fn go_start_stats() -> (usize, usize) {
    (GO_STARTS.with(|c| c.get()), GO_HANGS.with(|c| c.get()))
}

/// Control mode: `QUORUM_CLUSTER_ALL_GO=1` starts every member as Go (a Go-only cluster of the
/// same scenarios) and hangs are reported, not asserted.
pub fn all_go() -> bool {
    std::env::var("QUORUM_CLUSTER_ALL_GO").map(|v| v == "1").unwrap_or(false)
}

/// End of a test: prints the Go start hang rate and asserts there was no hang (a hang of a Go
/// member must be shown to occur in a Go-only cluster before it is excused: see DESIGN.md).
pub fn assert_no_go_hang(tag: &str) {
    let (starts, hangs) = go_start_stats();
    println!("[{tag}] go-start-hangs {hangs} of {starts} go member starts; go mid-test hang recoveries {}", go_mid_hangs());
    if !all_go() {
        assert_eq!(hangs, 0, "[{tag}] {hangs} Go member(s) hung at start: restart count must be 0 (control: QUORUM_CLUSTER_ALL_GO=1)");
    }
}

/// Calls `method` in a tight loop on one keep-alive connection until `stop`; returns the
/// number of calls made, or `None` when a call did not answer within 6 s (a hung member).
pub fn rpc_hammer(port: u16, method: &str, stop: &std::sync::atomic::AtomicBool) -> Option<u64> {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": []}).to_string();
    let mut n = 0u64;
    let mut conn: Option<std::io::BufReader<std::net::TcpStream>> = None;
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        if conn.is_none() {
            match std::net::TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => {
                    s.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
                    conn = Some(std::io::BufReader::new(s));
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
            }
        }
        match http_post(conn.as_mut().unwrap(), &body) {
            Ok(_) => n += 1,
            Err(e) if e.contains("timed out") || e.contains("temporarily unavailable") || e.contains("WouldBlock") => return None,
            Err(_) => conn = None, // the member was killed or restarted
        }
    }
    Some(n)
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

pub fn start_go(spec: &Spec, join_existing: u16, work: &Path) -> GoMember {
    for attempt in 0..4 {
        let mut m = spawn_go(spec, join_existing, work);
        GO_STARTS.with(|c| c.set(c.get() + 1));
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
        GO_HANGS.with(|c| c.set(c.get() + 1));
        dump_go_stacks(&mut m);
        m.kill();
    }
    panic!("a Go member kept hanging at start");
}

/// SIGQUIT makes the Go runtime print every goroutine's stack and exit: the dump is the
/// evidence of what a hung member waits on (kept in its log, quoted for the lock cycle).
pub fn dump_go_stacks_pub(m: &mut GoMember) {
    dump_go_stacks(m)
}

fn dump_go_stacks(m: &mut GoMember) {
    unsafe {
        libc::kill(m.child.id() as i32, libc::SIGQUIT);
    }
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && m.child.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(300));
    let log = std::fs::read_to_string(&m.log).unwrap_or_default();
    let keep = std::env::var("QUORUM_HANG_DUMP_DIR").ok();
    if let Some(d) = keep {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(Path::new(&d).join(format!("go-hang-{}.txt", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis())), &log);
    }
    println!("go stack dump of the hung member (log {}):", m.log.display());
    for l in log.lines().filter(|l| l.contains("peerExist") || l.contains("addPeer") || l.contains("NodeInfo") || l.contains("isVerifier") || l.contains("isLearner") || l.contains("handleRoleChange") || l.contains("sync.(*RWMutex)") || l.contains("dialScheduler") || l.contains("semacquire")).take(30) {
        println!("    {l}");
    }
}

/// Live Go members by JSON-RPC port: `(pid, log path)`, so a failed RPC can SIGQUIT the
/// process that stopped answering and keep its goroutine dump.
static GO_RPC_PROCS: std::sync::Mutex<Vec<(u16, u32, PathBuf)>> = std::sync::Mutex::new(Vec::new());

fn register_go_rpc_proc(port: u16, pid: u32, log: &Path) {
    let mut g = GO_RPC_PROCS.lock().unwrap();
    g.retain(|(p, _, _)| *p != port);
    g.push((port, pid, log.to_path_buf()));
}

fn unregister_go_rpc_proc(port: u16, pid: u32) {
    GO_RPC_PROCS.lock().unwrap().retain(|(p, q, _)| !(*p == port && *q == pid));
}

/// Called when an RPC to `port` timed out twice: sends SIGQUIT to the Go member on that port,
/// waits for the runtime to print every goroutine's stack, copies the full log to
/// `QUORUM_HANG_DUMP_DIR` (if set) and prints the lock-relevant frames.
fn dump_go_on_rpc_timeout(port: u16, method: &str, err: &str) {
    let Some((_, pid, logp)) = GO_RPC_PROCS.lock().unwrap().iter().find(|(p, _, _)| *p == port).cloned() else { return };
    println!("[{method}] port {port} timed out ({err}); sending SIGQUIT to Go pid {pid}, log {}", logp.display());
    unsafe {
        libc::kill(pid as i32, libc::SIGQUIT);
    }
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && Path::new(&format!("/proc/{pid}")).exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(300));
    let log = std::fs::read_to_string(&logp).unwrap_or_default();
    if let Some(d) = std::env::var_os("QUORUM_HANG_DUMP_DIR") {
        let d = PathBuf::from(d);
        let _ = std::fs::create_dir_all(&d);
        let out = d.join(format!("go-hang-rpc-timeout-{port}-{}.txt", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
        if std::fs::write(&out, &log).is_ok() {
            println!("go goroutine dump of port {port} saved to {}", out.display());
        }
    }
    let all: Vec<&str> = log.lines().collect();
    let want = |l: &str| {
        l.starts_with("goroutine ")
            || ["peerExist", "addPeer", "NodeInfo", "isVerifier", "isLearner", "handleRoleChange", "sync.(*RWMutex)", "dialScheduler", "semacquire", "sync.(*Mutex)", "runtime.gopark"]
                .iter()
                .any(|k| l.contains(k))
    };
    let mut shown = 0;
    for l in all.iter().filter(|l| want(l)) {
        println!("    {l}");
        shown += 1;
        if shown >= 120 {
            println!("    ... (full dump in the log / QUORUM_HANG_DUMP_DIR)");
            break;
        }
    }
}

fn spawn_go(spec: &Spec, join_existing: u16, work: &Path) -> GoMember {
    let (child, log) = spawn_geth(GO_RAFTLO_GETH, "go", spec, join_existing, work);
    register_go_rpc_proc(spec.http, child.id(), &log);
    let mut m = GoMember { spec: spec.clone(), child, log };
    wait_for("go rpc", 180, || {
        if let Some(st) = m.child.try_wait().unwrap() {
            panic!("go geth exited early: {st}; log {}", m.log.display());
        }
        std::net::TcpStream::connect(("127.0.0.1", m.spec.http)).ok().map(|_| ())
    });
    m
}

/// Starts a `geth` (Go's, or `QUORUM_RUST_GETH`) with the flags the interop harness uses for a
/// raft node (`acceptance/interop/adapters/go.py`): archive mode, full sync, raft block time 50.
fn spawn_geth(bin: &str, prefix: &str, spec: &Spec, join_existing: u16, work: &Path) -> (Child, PathBuf) {
    std::fs::create_dir_all(work).unwrap();
    let toml = work.join(format!("{}.toml", spec.http));
    std::fs::write(&toml, format!("[Node.P2P]\nListenAddr = \"127.0.0.1:{}\"\nNoDiscovery = true\nDiscoveryV5 = false\n", spec.p2p)).unwrap();
    let logp = work.join(format!("{prefix}-{}-{}.log", spec.http, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
    let home = work.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut c = Command::new(bin);
    c.arg("--datadir").arg(&spec.dir).arg("--config").arg(&toml).args(["--nodiscover", "--nat", "none", "--ipcdisable", "--nousb", "--networkid", "2026", "--syncmode", "full", "--gcmode", "archive", "--http", "--http.addr", "127.0.0.1", "--http.port"]).arg(spec.http.to_string()).args(["--http.api", "admin,eth,net,web3,txpool,debug,personal,raft", "--allow-insecure-unlock", "--verbosity", "3", "--raft", "--raftport"]).arg(spec.raft.to_string()).args(["--raftblocktime", "50"]);
    if join_existing > 0 {
        c.arg("--raftjoinexisting").arg(join_existing.to_string());
    }
    let mut child = c.env("HOME", &home).env("PRIVATE_CONFIG", "ignore").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("spawn geth");
    capped_log(&mut child, &logp);
    (child, logp)
}

impl GoMember {
    pub fn kill(&mut self) {
        unregister_go_rpc_proc(self.spec.http, self.child.id());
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
        unregister_go_rpc_proc(self.spec.http, self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------------------------

pub struct RustMember {
    pub spec: Spec,
    pub child: Child,
    pub log: PathBuf,
    /// The member is the real `geth` binary (`QUORUM_RUST_GETH=<path>`), not `raft-member`: it
    /// has the `eth_*` RPC and no `tst_*`.
    pub real_geth: bool,
}

/// `QUORUM_RUST_GETH`: run the Rust members as the real `geth --raft` binary.
pub fn rust_geth() -> Option<String> {
    std::env::var("QUORUM_RUST_GETH").ok().filter(|s| !s.is_empty())
}

/// Starts the `raft-member` binary (see `tests/bin/raft_member.rs`) on the datadir.
pub fn start_rust(spec: &Spec, join_existing: u16, work: &Path) -> RustMember {
    if let Some(bin) = rust_geth() {
        let (child, log) = spawn_geth(&bin, "rustgeth", spec, join_existing, work);
        let mut m = RustMember { spec: spec.clone(), child, log, real_geth: true };
        wait_for("rust geth rpc", 180, || {
            if let Some(st) = m.child.try_wait().unwrap() {
                panic!("geth exited early: {st}; log {}:\n{}", m.log.display(), std::fs::read_to_string(&m.log).unwrap_or_default().lines().rev().take(15).collect::<Vec<_>>().join("\n"));
            }
            std::net::TcpStream::connect(("127.0.0.1", m.spec.http)).ok().map(|_| ())
        });
        return m;
    }
    std::fs::create_dir_all(work).unwrap();
    let logp = work.join(format!("rust-{}-{}.log", spec.http, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_raft-member"))
        .arg(&spec.dir)
        .args([spec.p2p.to_string(), spec.raft.to_string(), spec.http.to_string(), join_existing.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn raft-member");
    capped_log(&mut child, &logp);
    let mut m = RustMember { spec: spec.clone(), child, log: logp, real_geth: false };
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
            Member::Rust(r) if r.real_geth => hex_u64(&rpc_call(r.spec.http, "eth_blockNumber", serde_json::json!([]))["result"]),
            Member::Rust(r) => rpc_call(r.spec.http, "tst_head", serde_json::json!([]))["result"].as_u64().unwrap(),
        }
    }
    pub fn hash_at(&self, n: u64) -> String {
        match self {
            Member::Go(g) => {
                let v = rpc_call(g.spec.http, "eth_getBlockByNumber", serde_json::json!([format!("{:#x}", n), false]));
                v["result"]["hash"].as_str().unwrap_or("").to_string()
            }
            Member::Rust(r) if r.real_geth => {
                let v = rpc_call(r.spec.http, "eth_getBlockByNumber", serde_json::json!([format!("{:#x}", n), false]));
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
            Member::Rust(r) if r.real_geth => {
                let v = rpc_call(r.spec.http, "eth_sendRawTransaction", serde_json::json!([format!("0x{}", hex_enc(raw))]));
                assert!(v.get("error").is_none(), "rust geth rejected tx: {v}");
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
            Member::Rust(r) if !r.real_geth => rpc_call(r.spec.http, method, serde_json::json!([]))["result"].as_u64().unwrap(),
            Member::Rust(_) => panic!("tst_ methods exist on the raft-member binary only"),
            Member::Go(_) => panic!("tst_ methods exist on Rust members only"),
        }
    }
    pub fn pid(&self) -> i32 {
        match self {
            Member::Go(g) => g.child.id() as i32,
            Member::Rust(r) => r.child.id() as i32,
        }
    }
    /// SIGSTOP: the process makes no progress (a machine-wide stall such as a seconds-long
    /// fsync) until `resume`.
    pub fn pause(&self) {
        unsafe {
            libc::kill(self.pid(), libc::SIGSTOP);
        }
    }
    pub fn resume(&self) {
        unsafe {
            libc::kill(self.pid(), libc::SIGCONT);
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
