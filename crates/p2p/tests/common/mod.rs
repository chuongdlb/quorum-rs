//! Helpers for the Go-oracle interop tests: start/stop a Go `geth` node bound to 127.0.0.1 on a
//! random high port, and talk JSON-RPC to it over IPC. Started processes are killed by their
//! recorded PID when the guard is dropped.

#![allow(dead_code)]

mod watchdog;
pub use watchdog::{register as watch_register, register_for as watch_register_for, unregister as watch_unregister};

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const GETH: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/geth";
pub const BOOTNODE: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/bootnode";

/// PORTING.md rule 11: tests that need a Go oracle run against the real binaries and fail when
/// they are missing. The only opt-out is `QUORUM_NO_GO_ORACLE=1`, which is reported loudly.
pub fn skip_without_go_oracle(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1 (Go oracle not run)");
        true
    } else {
        false
    }
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

pub fn geth_path() -> String {
    std::env::var("QUORUM_GETH").unwrap_or_else(|_| GETH.to_string())
}

pub fn bootnode_path() -> String {
    std::env::var("QUORUM_BOOTNODE").unwrap_or_else(|_| BOOTNODE.to_string())
}

/// A port on 127.0.0.1 that no other caller in this test process has been given.
///
/// The probe socket has to be closed before the server binds, so `bind(0)` alone is not
/// enough when many servers start concurrently: two callers can be handed the same
/// ephemeral port while it is free, and the second server then fails to start with
/// "Address already in use". It is also not enough to reserve an ephemeral port only:
/// outgoing connections use source ports from that same ephemeral range, so a connection
/// can occupy a port between our probe and the server's bind. Listen ports therefore come
/// from a range below the Linux ephemeral range (16384..32767) and are reserved for the
/// life of the process.
static RESERVED_PORTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u16>>> = std::sync::OnceLock::new();
static NEXT_PORT: AtomicU32 = AtomicU32::new(0);

const PORT_BASE: u32 = 16384;
const PORT_COUNT: u32 = 16384;

fn free_port(udp: bool) -> u16 {
    let reserved = RESERVED_PORTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    // Start at a per-process offset so concurrently running test binaries do not scan the
    // same sequence of ports in lock step.
    static SALT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let salt = *SALT.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        (std::process::id().wrapping_mul(2654435761) ^ nanos) % PORT_COUNT
    });
    let mut set = reserved.lock().unwrap();
    for _ in 0..PORT_COUNT {
        let idx = NEXT_PORT.fetch_add(1, Ordering::Relaxed) % PORT_COUNT;
        let port = (PORT_BASE + (salt + idx) % PORT_COUNT) as u16;
        if set.contains(&port) {
            continue;
        }
        let free = if udp {
            std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok()
        } else {
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
        };
        if free {
            set.insert(port);
            return port;
        }
    }
    panic!("no free {} port in {PORT_BASE}..{}", if udp { "UDP" } else { "TCP" }, PORT_BASE + PORT_COUNT);
}

/// A free TCP port on 127.0.0.1 from the non-ephemeral test range.
pub fn free_tcp_port() -> u16 {
    free_port(false)
}

pub fn free_udp_port() -> u16 {
    free_port(true)
}

/// Whether this process can bind a filesystem unix socket. The goal sandbox denies
/// `socket(AF_UNIX)`, so the Go oracle is then driven over HTTP RPC instead of IPC.
pub fn unix_sockets_available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let p = format!("/tmp/qrs-probe-{}-{}", std::process::id(), free_tcp_port());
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

/// A short unique scratch directory (IPC socket paths are limited to ~104 bytes on macOS).
///
/// The directories are removed when the test process exits, unless a test panicked (then they stay
/// for the post-mortem).
pub fn short_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let d = PathBuf::from(format!("/tmp/qrs-{}-{}-{}", std::process::id(), tag, n));
    std::fs::create_dir_all(&d).unwrap();
    register_cleanup(&d);
    d
}

static CLEANUP_DIRS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
static CLEANUP_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn cleanup_at_exit() {
    if CLEANUP_FAILED.load(Ordering::SeqCst) {
        return;
    }
    if let Ok(dirs) = CLEANUP_DIRS.lock() {
        for d in dirs.iter() {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn register_cleanup(d: &std::path::Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            CLEANUP_FAILED.store(true, Ordering::SeqCst);
            prev(info);
        }));
        unsafe {
            libc::atexit(cleanup_at_exit);
        }
    });
    CLEANUP_DIRS.lock().unwrap().push(d.to_path_buf());
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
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

fn http_rpc(port: u16, method: &str, params: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("http connect");
    let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
    let head = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        port,
        body.len()
    );
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body.as_bytes()).unwrap();
    s.flush().unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http response head") + 4;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") { dechunk(&raw[split..]) } else { raw[split..].to_vec() };
    let mut resp: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|e| panic!("rpc {method}: invalid JSON response {:?}: {e}", String::from_utf8_lossy(&body)));
    if let Some(e) = resp.get("error") {
        panic!("rpc {method} failed: {e}");
    }
    resp["result"].clone()
}

pub struct Geth {
    child: Child,
    pub pid: u32,
    pub dir: PathBuf,
    pub port: u16,
    ipc: Option<PathBuf>,
    http: Option<u16>,
    pub nodekey_hex: Option<String>,
}

impl Geth {
    /// Starts geth with discovery disabled, listening on 127.0.0.1:`port`. `extra` are
    /// additional command line flags.
    pub fn start(extra: &[&str]) -> Geth {
        Self::start_with(extra, true, None)
    }

    pub fn start_with(extra: &[&str], nodiscover: bool, bootnodes: Option<&str>) -> Geth {
        Self::start_ex(extra, nodiscover, bootnodes, &[])
    }

    /// Like `start_with`, additionally writing `files` (name, content) into the instance
    /// directory `<datadir>/geth` before the node starts. `static-nodes.json` and
    /// `trusted-nodes.json` are only read by Go when the TOML config does not set the lists, so
    /// the corresponding config lines are dropped.
    pub fn start_ex(extra: &[&str], nodiscover: bool, bootnodes: Option<&str>, files: &[(&str, String)]) -> Geth {
        let dir = short_dir("geth");
        let port = free_tcp_port();
        let ipc = dir.join("g.ipc");
        let cfg = dir.join("cfg.toml");
        // Generate the default config and pin the listen address and bootnodes.
        let out = Command::new(geth_path())
            .env("PRIVATE_CONFIG", "ignore")
            .args(["--datadir", dir.join("d").to_str().unwrap(), "dumpconfig"])
            .output()
            .expect("cannot run the Go oracle geth");
        assert!(out.status.success(), "dumpconfig failed: {}", String::from_utf8_lossy(&out.stderr));
        let mut text = String::new();
        for line in String::from_utf8(out.stdout).unwrap().lines() {
            if line.starts_with("ListenAddr = ") {
                text.push_str(&format!("ListenAddr = \"127.0.0.1:{port}\"\n"));
            } else if line.starts_with("BootstrapNodes = ") {
                text.push_str(&format!("BootstrapNodes = [{}]\n", bootnodes.map(|b| format!("\"{b}\"")).unwrap_or_default()));
            } else if line.starts_with("BootstrapNodesV5 = ") {
                text.push_str("BootstrapNodesV5 = []\n");
            } else if (line.starts_with("StaticNodes = ") && files.iter().any(|f| f.0 == "static-nodes.json"))
                || (line.starts_with("TrustedNodes = ") && files.iter().any(|f| f.0 == "trusted-nodes.json"))
            {
                // let Go read the file
            } else if line.starts_with("NoDiscovery = ") {
                text.push_str(&format!("NoDiscovery = {}\n", nodiscover));
            } else {
                text.push_str(line);
                text.push('\n');
            }
        }
        std::fs::write(&cfg, text).unwrap();
        // Quorum geth refuses to start without a consensus engine in the genesis.
        let genesis = dir.join("genesis.json");
        std::fs::write(
            &genesis,
            r#"{"config":{"chainId":1337,"homesteadBlock":0,"eip150Block":0,"eip155Block":0,"eip158Block":0,"byzantiumBlock":0,"constantinopleBlock":0,"petersburgBlock":0,"istanbulBlock":0,"clique":{"period":5,"epoch":30000}},"difficulty":"0x1","gasLimit":"0x47b760","extraData":"0x000000000000000000000000000000000000000000000000000000000000000011111111111111111111111111111111111111110000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000","alloc":{}}"#,
        )
        .unwrap();
        let init = Command::new(geth_path())
            .env("PRIVATE_CONFIG", "ignore")
            .args(["--datadir", dir.join("d").to_str().unwrap(), "init", genesis.to_str().unwrap()])
            .output()
            .expect("geth init");
        assert!(init.status.success(), "geth init failed: {}", String::from_utf8_lossy(&init.stderr));
        for (name, content) in files {
            let inst = dir.join("d").join("geth");
            std::fs::create_dir_all(&inst).unwrap();
            std::fs::write(inst.join(name), content).unwrap();
        }
        let use_ipc = unix_sockets_available();
        let ipc = dir.join("g.ipc");
        let http_port = free_tcp_port();
        let mut cmd = Command::new(geth_path());
        cmd.env("PRIVATE_CONFIG", "ignore")
            .args(["--config", cfg.to_str().unwrap(), "--datadir", dir.join("d").to_str().unwrap()])
            .args(["--nat", "none", "--maxpeers", "10", "--verbosity", "4"]);
        if use_ipc {
            cmd.args(["--ipcpath", ipc.to_str().unwrap()]);
        } else {
            // The sandbox forbids AF_UNIX sockets; expose the admin/eth APIs over HTTP instead.
            cmd.args([
                "--ipcdisable",
                "--http",
                "--http.addr",
                "127.0.0.1",
                "--http.port",
                &http_port.to_string(),
                "--http.api",
                "admin,eth,net,web3,debug,personal,txpool",
                "--http.vhosts",
                "*",
            ]);
        }
        cmd.args(extra).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("cannot start the Go oracle geth");
        let pid = child.id();
        watch_register(pid, "child");
        let stderr = child.stderr.take().unwrap();
        let logpath = dir.join("geth.log");
        let mut logf = std::fs::File::create(&logpath).ok();
        let mut rd = BufReader::new(stderr);
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        // keep draining so geth never blocks on a full pipe, and keep the log for diagnostics
        std::thread::spawn(move || {
            let mut l = String::new();
            while rd.read_line(&mut l).map(|n| n > 0).unwrap_or(false) {
                if let Some(f) = logf.as_mut() {
                    let _ = f.write_all(l.as_bytes());
                }
                let _ = tx.send(l.clone());
                l.clear();
            }
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(st) = child.try_wait().expect("wait geth") {
                panic!("geth exited before opening RPC ({}): {}: {}", st, if use_ipc { "IPC" } else { "HTTP" }, std::fs::read_to_string(&logpath).unwrap_or_default());
            }
            while let Ok(line) = rx.try_recv() {
                if line.starts_with("Fatal:") {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("geth: {line}");
                }
            }
            let ready = if use_ipc { UnixStream::connect(&ipc).is_ok() } else { TcpStream::connect(("127.0.0.1", http_port)).is_ok() };
            if ready {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("geth did not open RPC in 60s: {}", std::fs::read_to_string(&logpath).unwrap_or_default());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Geth {
            child,
            pid,
            dir,
            port,
            ipc: if use_ipc { Some(ipc) } else { None },
            http: if use_ipc { None } else { Some(http_port) },
            nodekey_hex: None,
        }
    }

    /// JSON-RPC request over IPC (or HTTP when the sandbox forbids unix sockets).
    pub fn rpc(&self, method: &str, params: Value) -> Value {
        if let Some(port) = self.http {
            return http_rpc(port, method, params);
        }
        self.rpc_ipc(method, params)
    }

    /// JSON-RPC request over IPC.
    fn rpc_ipc(&self, method: &str, params: Value) -> Value {
        let ipc = self.ipc.as_ref().expect("geth IPC endpoint");
        let _ = ipc;
        let mut s = UnixStream::connect(ipc).expect("ipc connect");
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        s.write_all(req.to_string().as_bytes()).unwrap();
        let mut it = serde_json::Deserializer::from_reader(&s).into_iter::<Value>();
        let resp = it.next().expect("ipc response").expect("ipc json");
        if let Some(e) = resp.get("error") {
            panic!("rpc {method} failed: {e}");
        }
        resp["result"].clone()
    }

    pub fn node_info(&self) -> Value {
        self.rpc("admin_nodeInfo", json!([]))
    }

    /// The 64-byte public key (128 hex chars) of the geth node, taken from its enode URL.
    pub fn pubkey_hex(&self) -> String {
        let e = self.enode();
        e.strip_prefix("enode://").unwrap().split('@').next().unwrap().to_string()
    }

    /// The node ID (hash of the public key, 64 hex chars) of the geth node.
    pub fn node_id(&self) -> String {
        self.node_info()["id"].as_str().unwrap().to_string()
    }

    pub fn enode(&self) -> String {
        self.node_info()["enode"].as_str().unwrap().to_string()
    }

    pub fn peers(&self) -> Value {
        self.rpc("admin_peers", json!([]))
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("geth.log")).unwrap_or_default()
    }
}

impl Drop for Geth {
    fn drop(&mut self) {
        // kill by the recorded PID only
        let _ = self.child.kill();
        let _ = self.child.wait();
        watch_unregister(self.pid);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub const DEVP2P: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/devp2p";

pub fn devp2p_path() -> String {
    std::env::var("QUORUM_DEVP2P").unwrap_or_else(|_| DEVP2P.to_string())
}

/// Runs a short-lived command with a hard timeout; on timeout the child is killed by PID.
pub fn run_with_timeout(mut cmd: Command, secs: u64) -> (bool, String) {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd.spawn().expect("spawn");
    let pid = child.id();
        watch_register(pid, "child");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let out = child.wait_with_output();
        let _ = tx.send(out);
    });
    let res = rx.recv_timeout(std::time::Duration::from_secs(secs));
    watch_unregister(pid);
    match res {
        Ok(Ok(out)) => {
            let mut text = String::from_utf8_lossy(&out.stdout).to_string();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            (out.status.success(), text)
        }
        _ => {
            // kill only the recorded PID
            let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
            (false, "timeout".into())
        }
    }
}

/// A running Go `bootnode` (discv4 only), bound to 127.0.0.1.
pub struct Bootnode {
    child: Child,
    pub pid: u32,
    pub udp_port: u16,
    pub enode: String,
}

impl Bootnode {
    pub fn start(key_hex: &str, v5: bool) -> Bootnode {
        let udp_port = free_udp_port();
        let key = quorum_crypto::hex_to_ecdsa(key_hex).unwrap();
        let pubhex = hex::encode(&key.public_key().to_uncompressed()[1..]);
        let mut cmd = Command::new(bootnode_path());
        cmd.args(["-nodekeyhex", key_hex, "-addr", &format!("127.0.0.1:{udp_port}"), "-verbosity", "5"]);
        if v5 {
            cmd.arg("-v5");
        }
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("cannot start the Go oracle bootnode");
        let pid = child.id();
        watch_register(pid, "child");
        // Wait (event based) for the "UDP listener up" line.
        let stderr = child.stderr.take().unwrap();
        let mut rd = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            if rd.read_line(&mut line).expect("bootnode stderr") == 0 {
                panic!("bootnode exited early");
            }
            if line.contains("New local node record") {
                break;
            }
        }
        std::thread::spawn(move || {
            let mut l = String::new();
            while rd.read_line(&mut l).map(|n| n > 0).unwrap_or(false) {
                l.clear();
            }
        });
        Bootnode { child, pid, udp_port, enode: format!("enode://{pubhex}@127.0.0.1:{udp_port}") }
    }
}

impl Drop for Bootnode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        watch_unregister(self.pid);
    }
}

pub const DISCV5PEER: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/discv5peer";

/// A running Go discovery v5 node (`oracle/discv5peer`), bound to 127.0.0.1. It prints one JSON
/// object per line on stdout; `lines` are read lazily with `next_json`.
pub struct Discv5Peer {
    child: Child,
    pub pid: u32,
    pub enr: String,
    pub id: String,
    pub port: u16,
    rd: BufReader<std::process::ChildStdout>,
}

impl Discv5Peer {
    pub fn start(key_hex: Option<&str>, bootnodes: &[String], target: Option<&str>, hold: bool) -> Discv5Peer {
        let path = std::env::var("QUORUM_DISCV5PEER").unwrap_or_else(|_| DISCV5PEER.to_string());
        let mut cmd = Command::new(path);
        if let Some(k) = key_hex {
            cmd.args(["-key", k]);
        }
        if !bootnodes.is_empty() {
            cmd.args(["-bootnodes", &bootnodes.join(",")]);
        }
        if let Some(t) = target {
            cmd.args(["-target", t]);
        }
        if hold {
            cmd.arg("-hold");
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().expect("cannot start discv5peer");
        let pid = child.id();
        watch_register(pid, "child");
        let mut rd = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        rd.read_line(&mut line).expect("discv5peer stdout");
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("discv5peer first line {line:?}: {e}"));
        Discv5Peer {
            child,
            pid,
            enr: v["enr"].as_str().unwrap().to_string(),
            id: v["id"].as_str().unwrap().to_string(),
            port: v["port"].as_u64().unwrap() as u16,
            rd,
        }
    }

    /// The next JSON line the peer prints (blocking).
    pub fn next_json(&mut self) -> Option<Value> {
        let mut line = String::new();
        if self.rd.read_line(&mut line).ok()? == 0 {
            return None;
        }
        serde_json::from_str(&line).ok()
    }
}

impl Drop for Discv5Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        watch_unregister(self.pid);
    }
}

pub const QLIGHTPEER: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/qlightpeer";

/// A Go p2p server using the qlight transports (`oracle/qlightpeer`). Prints JSON lines.
pub struct QlightPeer {
    child: Child,
    pub pid: u32,
    pub enode: String,
    rd: BufReader<std::process::ChildStdout>,
}

impl QlightPeer {
    pub fn gencert(dir: &std::path::Path) {
        let path = std::env::var("QUORUM_QLIGHTPEER").unwrap_or_else(|_| QLIGHTPEER.to_string());
        let st = Command::new(path).args(["gencert", dir.to_str().unwrap()]).status().expect("qlightpeer gencert");
        assert!(st.success());
    }

    /// `args` after the binary name, e.g. `["serve", dir, "tls"]`.
    pub fn start(args: &[&str]) -> QlightPeer {
        let path = std::env::var("QUORUM_QLIGHTPEER").unwrap_or_else(|_| QLIGHTPEER.to_string());
        let mut child = Command::new(path).args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("cannot start qlightpeer");
        let pid = child.id();
        watch_register(pid, "child");
        let mut rd = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        rd.read_line(&mut line).expect("qlightpeer stdout");
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("qlightpeer first line {line:?}: {e}"));
        QlightPeer { child, pid, enode: v["enode"].as_str().unwrap().to_string(), rd }
    }

    pub fn next_json(&mut self) -> Option<Value> {
        let mut line = String::new();
        if self.rd.read_line(&mut line).ok()? == 0 {
            return None;
        }
        serde_json::from_str(&line).ok()
    }

    /// Reads lines until one has `"event" == name`.
    pub fn wait_event(&mut self, name: &str) -> Option<Value> {
        while let Some(v) = self.next_json() {
            if v["event"] == name {
                return Some(v);
            }
        }
        None
    }
}

impl Drop for QlightPeer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        watch_unregister(self.pid);
    }
}

/// Runs a live-interop test body on its own runtime. A failing body must not hang the test
/// binary: after the body ends (or panics) the runtime is shut down with a timeout, abandoning the
/// blocking tasks of an un-stopped p2p server, and the panic is then propagated.
pub fn run_test<F: std::future::Future<Output = ()>>(f: F) {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rt.block_on(f)));
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
}
