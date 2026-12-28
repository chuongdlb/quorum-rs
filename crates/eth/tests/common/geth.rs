//! A live Go `geth` node (the Go oracle binary) on a copy of an auditor datadir, bound to
//! 127.0.0.1. Started processes are killed by their recorded PID when the guard is dropped.
#![allow(dead_code)]

#[path = "../../../p2p/tests/common/watchdog.rs"]
mod watchdog;
pub use watchdog::{register as watch_register, register_for as watch_register_for, unregister as watch_unregister};

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use std::sync::atomic::{AtomicU32, Ordering};

pub const GETH: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/geth";
pub const ARCHIVES: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs";
pub const GENESIS_DIR: &str = "/Users/henry/source/quorum-rs/acceptance/bench/inputs/gen";

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Rule 11: returns true (and prints) only for the explicit opt-out `QUORUM_NO_GO_ORACLE=1`.
pub fn skip_without_go_oracle(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1 (Go oracle not run, nothing verified)");
        true
    } else {
        false
    }
}

pub fn geth_path() -> String {
    let p = std::env::var("QUORUM_GETH").unwrap_or_else(|_| GETH.to_string());
    assert!(Path::new(&p).is_file(), "Go oracle {p} is missing (set QUORUM_NO_GO_ORACLE=1 to opt out)");
    p
}

tokio::task_local! {
    /// The scratch directories created by the running test body (removed when it ends).
    static DIRS: std::cell::RefCell<Vec<PathBuf>>;
}

struct RemoveDirs(Vec<PathBuf>);
impl Drop for RemoveDirs {
    fn drop(&mut self) {
        for d in &self.0 {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

pub fn short_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let d = PathBuf::from(format!("/tmp/qrs-eth-{}-{}-{}", std::process::id(), tag, n));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let _ = DIRS.try_with(|v| v.borrow_mut().push(d.clone()));
    d
}

/// A port on 127.0.0.1 that no other caller in this test process has been given.
///
/// `bind(0)` alone is not enough: the probe socket is closed before the server binds, so two
/// tests running in parallel can be handed the same ephemeral port, and a port from the
/// ephemeral range can also be taken by an outgoing connection's source port before the
/// server binds. Listen ports therefore come from a range below the Linux ephemeral range
/// (16384..32767) and are reserved for the life of the process; the per-process salt keeps
/// concurrently running test binaries from scanning the same sequence in lock step.
static RESERVED_PORTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u16>>> = std::sync::OnceLock::new();
static NEXT_PORT: AtomicU32 = AtomicU32::new(0);
const PORT_BASE: u32 = 16384;
const PORT_COUNT: u32 = 16384;

pub fn free_tcp_port() -> u16 {
    let reserved = RESERVED_PORTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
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
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            set.insert(port);
            return port;
        }
    }
    panic!("no free TCP port in {PORT_BASE}..{}", PORT_BASE + PORT_COUNT);
}

pub fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == "LOCK" {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// Unpacks the auditor archive `<name>.tar.gz` into a fresh scratch directory and returns the
/// datadir (`.../data`, holding `geth/chaindata`).
pub fn unpack_datadir(name: &str, tag: &str) -> PathBuf {
    let archive = Path::new(&std::env::var("QUORUM_GO_DATADIR_ARCHIVES").unwrap_or_else(|_| ARCHIVES.to_string())).join(format!("{name}.tar.gz"));
    assert!(archive.is_file(), "Go datadir archive {} is missing (set QUORUM_NO_GO_ORACLE=1 to opt out)", archive.display());
    let top = short_dir(tag);
    let st = Command::new("tar").arg("xzf").arg(&archive).arg("-C").arg(&top).status().expect("tar");
    assert!(st.success(), "unpacking {} failed", archive.display());
    let data = top.join(name).join("data");
    assert!(data.join("geth").join("chaindata").is_dir(), "archive layout: no data/geth/chaindata");
    data
}

pub struct Geth {
    child: Child,
    pub pid: u32,
    pub root: PathBuf,
    pub datadir: PathBuf,
    pub port: u16,
    pub http_port: u16,
}

impl Geth {
    /// Starts geth on `datadir` (which must be a private copy), no discovery, listening on a
    /// free 127.0.0.1 port. `extra` are additional command line flags.
    pub fn start_on(datadir: &Path, root: PathBuf, extra: &[&str]) -> Geth {
        Geth::start_on_ptm(datadir, root, extra, None)
    }

    /// Like [`Geth::start_on`] with a private transaction manager (`--ptm.url`): `PRIVATE_CONFIG`
    /// is removed from the environment instead of being `ignore`.
    pub fn start_on_ptm(datadir: &Path, root: PathBuf, extra: &[&str], ptm_url: Option<&str>) -> Geth {
        let port = free_tcp_port();
        // The test sandbox forbids AF_UNIX sockets, so the RPC endpoint is HTTP on 127.0.0.1
        // (IPC disabled); a caller that already chose an HTTP port (--http.port/--http.port=)
        // keeps it and Geth::rpc talks to that port.
        let mut explicit_http = false;
        let mut caller_http_port: Option<u16> = None;
        let mut i = 0;
        while i < extra.len() {
            let a = extra[i];
            if a == "--http" {
                explicit_http = true;
            } else if a == "--http.port" && i + 1 < extra.len() {
                explicit_http = true;
                caller_http_port = extra[i + 1].parse().ok();
            } else if let Some(v) = a.strip_prefix("--http.port=") {
                explicit_http = true;
                caller_http_port = v.parse().ok();
            }
            i += 1;
        }
        let http_port = caller_http_port.unwrap_or_else(free_tcp_port);
        let mut cmd = Command::new(geth_path());
        match ptm_url {
            Some(u) => {
                cmd.env_remove("PRIVATE_CONFIG").args(["--ptm.url", u, "--ptm.timeout", "5"]);
            }
            None => {
                cmd.env("PRIVATE_CONFIG", "ignore");
            }
        }
        cmd.args(["--datadir", datadir.to_str().unwrap(), "--nodiscover", "--nat", "none", "--maxpeers", "10", "--verbosity", "4"])
            .args(["--port", &port.to_string(), "--ipcdisable"]);
        if !explicit_http {
            cmd.args(["--http", "--http.addr", "127.0.0.1", "--http.port", &http_port.to_string(), "--http.api", "admin,eth,net,web3,debug,personal,txpool,istanbul"]);
        }
        cmd.args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("cannot start the Go oracle geth");
        let pid = child.id();
        watch_register(pid, "geth");
        let mut rd = BufReader::new(child.stderr.take().unwrap());
        let logpath = root.join("geth.log");
        let mut logf = std::fs::File::create(&logpath).ok();
        let mut line = String::new();
        let mut seen = String::new();
        loop {
            line.clear();
            if rd.read_line(&mut line).expect("geth stderr") == 0 {
                let _ = child.wait();
                watch_unregister(pid);
                panic!("geth exited before opening HTTP RPC; output:\n{seen}");
            }
            seen.push_str(&line);
            if let Some(f) = logf.as_mut() {
                let _ = f.write_all(line.as_bytes());
            }
            if line.contains("HTTP server started") || line.contains("IPC endpoint opened") {
                break;
            }
            if line.starts_with("Fatal:") {
                let _ = child.kill();
                let _ = child.wait();
                watch_unregister(pid);
                panic!("geth: {line}");
            }
        }
        std::thread::spawn(move || {
            let mut l = String::new();
            while rd.read_line(&mut l).map(|n| n > 0).unwrap_or(false) {
                if let Some(f) = logf.as_mut() {
                    let _ = f.write_all(l.as_bytes());
                }
                l.clear();
            }
        });
        Geth { child, pid, root, datadir: datadir.to_path_buf(), port, http_port }
    }

    /// `geth init <genesis>` on a fresh datadir, then starts it.
    pub fn start_fresh(genesis_file: &str, extra: &[&str]) -> Geth {
        let root = short_dir("fresh");
        let datadir = root.join("d");
        let out = Command::new(geth_path()).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", genesis_file]).output().expect("geth init");
        assert!(out.status.success(), "geth init failed: {}", String::from_utf8_lossy(&out.stderr));
        Geth::start_on(&datadir, root, extra)
    }

    pub fn rpc(&self, method: &str, params: Value) -> Value {
        let mut s = TcpStream::connect(("127.0.0.1", self.http_port)).expect("http connect");
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        write!(s, "POST / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", self.http_port, req.len(), req).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).expect("http response");
        let raw = String::from_utf8_lossy(&raw).into_owned();
        let (head, mut body) = raw.split_once("\r\n\r\n").unwrap_or(("", raw.as_str()));
        if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            let mut dec = String::new();
            let mut rest = body;
            loop {
                let Some((size, r)) = rest.split_once("\r\n") else { break };
                let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
                if n == 0 {
                    break;
                }
                if r.len() < n {
                    dec.push_str(r);
                    break;
                }
                dec.push_str(&r[..n]);
                rest = r.get(n + 2..).unwrap_or("");
            }
            body = Box::leak(dec.into_boxed_str());
        }
        let resp: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("rpc {method}: bad json ({e}): {raw}"));
        if let Some(e) = resp.get("error") {
            panic!("rpc {method} failed: {e}");
        }
        resp["result"].clone()
    }

    /// Replaces the default hard deadline of this node (see `watchdog.rs`).
    pub fn set_deadline(&self, d: Duration) {
        watch_unregister(self.pid);
        watch_register_for(self.pid, "geth", d);
    }

    pub fn enode_url(&self) -> String {
        let e = self.rpc("admin_nodeInfo", json!([]))["enode"].as_str().unwrap().to_string();
        // geth reports [::] / its listen address; the test dials 127.0.0.1 on its port
        let key = e.strip_prefix("enode://").unwrap().split('@').next().unwrap().to_string();
        format!("enode://{key}@127.0.0.1:{}", self.port)
    }

    /// SIGINT to the recorded PID, then waits (bounded) for geth to flush its databases and exit.
    pub fn stop_clean(&mut self) {
        let _ = Command::new("kill").args(["-INT", &self.pid.to_string()]).status();
        let start = std::time::Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if start.elapsed() < Duration::from_secs(60) => std::thread::sleep(Duration::from_millis(100)),
                _ => panic!("geth did not stop within 60 s of SIGINT"),
            }
        }
    }

    /// `geth snapshot verify-state` on this node's (stopped) datadir; the command's output.
    pub fn snapshot_verify_state(&self) -> std::process::Output {
        Command::new(geth_path()).env("PRIVATE_CONFIG", "ignore").args(["--datadir", self.datadir.to_str().unwrap(), "snapshot", "verify-state"]).output().expect("geth snapshot verify-state")
    }

    pub fn block_number(&self) -> u64 {
        u64::from_str_radix(self.rpc("eth_blockNumber", json!([])).as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("geth.log")).unwrap_or_default()
    }
}

impl Drop for Geth {
    fn drop(&mut self) {
        // kill by the recorded PID only
        let _ = self.child.kill();
        let _ = self.child.wait();
        watch_unregister(self.pid);
    }
}

/// Waits until Go's block number reaches `target`. It fails only when the block number stops
/// advancing for `stall` (a slow machine is fine as long as Go makes progress); the hard
/// deadlines of the test body and of the watchdog still bound the total time.
pub async fn wait_go_block(go: &Geth, target: u64, stall: Duration) {
    let mut best = go.block_number();
    let mut last_progress = std::time::Instant::now();
    while best < target {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let n = go.block_number();
        if n > best {
            best = n;
            last_progress = std::time::Instant::now();
        } else {
            assert!(last_progress.elapsed() < stall, "Go stalled at block {best} of {target} for {stall:?}; Go log tail:\n{}", go.log().lines().rev().take(25).collect::<Vec<_>>().join("\n"));
        }
    }
}

/// Runs a live-interop test body on its own runtime. A failing body must not hang the test
/// binary: after the body ends (or panics) the runtime is shut down with a timeout, abandoning
/// blocking tasks of an un-stopped p2p server, and the panic is then propagated.
pub fn run_test<F: std::future::Future<Output = ()>>(f: F) {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let body = DIRS.scope(std::cell::RefCell::new(vec![]), async move {
        // the guard removes the scratch directories (after the Go nodes of the body were dropped)
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                let dirs: Vec<PathBuf> = DIRS.with(|v| v.borrow().clone());
                drop(RemoveDirs(dirs));
            }
        }
        let _g = Guard;
        f.await
    });
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rt.block_on(body)));
    rt.shutdown_timeout(Duration::from_secs(2));
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
}
