//! Shared helpers of the integration tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

pub mod cluster;

/// Rule 11: tests that need the Go-written data fail when it is missing; the opt-out is
/// `QUORUM_NO_GO_ORACLE=1`.
pub fn no_go_oracle() -> bool {
    std::env::var("QUORUM_NO_GO_ORACLE").map(|v| v == "1").unwrap_or(false)
}

pub fn archives_dir() -> PathBuf {
    std::env::var("QUORUM_AUDITOR_DATADIRS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs"))
}

/// A fresh empty directory (unique per call) that is removed when the guard drops, unless the
/// test is panicking: then it is kept for inspection and its path is printed. Derefs to the
/// path to use (the directory itself, or a path inside it for `extract_datadir`).
pub struct Scratch {
    root: PathBuf,
    path: PathBuf,
}

impl std::ops::Deref for Scratch {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("test failed: keeping work dir {}", self.root.display());
            println!("test failed: keeping work dir {}", self.root.display());
        } else if std::env::var("QUORUM_KEEP_SCRATCH").map(|v| v == "1").unwrap_or(false) {
            println!("QUORUM_KEEP_SCRATCH=1: keeping work dir {}", self.root.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// A fresh empty directory under the target dir (unique per call), removed on drop unless the
/// test fails.
pub fn scratch(name: &str) -> Scratch {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let base = std::env::var("CARGO_TARGET_TMPDIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let d = base.join(format!("raft-{}-{}-{}", name, std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch { root: d.clone(), path: d }
}

/// Extracts the auditor archive `<id>.tar.gz` and returns the guard whose path is `<dir>/<id>/data`.
/// Returns `None` only with `QUORUM_NO_GO_ORACLE=1`; panics when the archive is missing.
pub fn extract_datadir(id: &str) -> Option<Scratch> {
    let tgz = archives_dir().join(format!("{}.tar.gz", id));
    if !tgz.exists() {
        if no_go_oracle() {
            return None;
        }
        panic!("Go-written datadir archive {} is missing (set QUORUM_NO_GO_ORACLE=1 to skip)", tgz.display());
    }
    let mut d = scratch(id);
    let st = Command::new("tar").arg("-xzf").arg(&tgz).arg("-C").arg(&d.root).status().expect("tar");
    assert!(st.success(), "tar failed");
    d.path = d.root.join(id).join("data");
    Some(d)
}

/// The shared writable directory for the fixed-port locks. It is deliberately independent of
/// the per-run scratch (ACCEPTANCE_SCRATCH/ACCEPTANCE_SCRATCH differences and `cargo test` must
/// serialize on the same files for the listening ports pinned into D4-raft: 62149 and 62150).
/// The Python compat harness (acceptance/compat/lib.py) uses the same directory and files.
/// Never the read-only toolchain; `QUORUM_FIXED_PORT_LOCK_DIR` overrides the location.
pub fn fixed_port_lock_dir() -> PathBuf {
    let d = std::env::var_os("QUORUM_FIXED_PORT_LOCK_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/quorum-rs-fixed-port-locks"));
    let tc = std::env::var_os("QUORUM_TOOLCHAIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/Users/henry/source/quorum-rs-toolchain"));
    assert!(!d.starts_with(&tc), "fixed-port lock directory {} is inside the read-only toolchain {}", d.display(), tc.display());
    d
}

/// Holds blocking exclusive flocks for fixed listening ports (sorted, deduplicated) until dropped.
pub struct FixedPortGuard {
    files: Vec<std::fs::File>,
}

impl Drop for FixedPortGuard {
    fn drop(&mut self) {
        self.files.clear();
    }
}

pub fn lock_fixed_ports(ports: &[u16]) -> FixedPortGuard {
    use std::os::unix::io::AsRawFd;
    let dir = fixed_port_lock_dir();
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("create fixed-port lock dir {}: {e}", dir.display()));
    let mut sorted: Vec<u16> = ports.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut files = Vec::new();
    for port in sorted {
        let path = dir.join(format!("port-{port}.lock"));
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("open fixed-port lock {}: {e}", path.display()));
        loop {
            let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                panic!("flock {}: {err}", path.display());
            }
        }
        files.push(f);
    }
    FixedPortGuard { files }
}

pub fn dir_listing(p: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(p).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

// ---------------------------------------------------------------------------------------------
// the Go oracle (etcd wal / snap / raftpb of the pinned Consensys etcd fork)

pub const GO_BIN_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin";
pub const GOPATH: &str = "/Users/henry/source/quorum-rs-toolchain/gopath";
fn gocache_dir() -> std::path::PathBuf {
    // The toolchain is read-only: never point Go's build cache into it.
    let d = std::env::var_os("QUORUM_GOCACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("quorum-rs-gocache"));
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn go_env(cmd: &mut Command) -> &mut Command {
    let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
    cmd.env("PATH", path)
        .env("GOROOT", "/Users/henry/source/quorum-rs-toolchain/go1.20/go")
        .env("GOPATH", GOPATH)
        .env("GOCACHE", gocache_dir())
        .env("GOFLAGS", "-mod=readonly")
        .env("GOPROXY", "off")
}

/// Builds the Go oracle once and returns its path; `None` only with `QUORUM_NO_GO_ORACLE=1`.
pub fn oracle_bin() -> Option<&'static Path> {
    use std::sync::OnceLock;
    static BIN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| {
        if no_go_oracle() {
            return None;
        }
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("raft-go-oracle");
        // `go build -overlay`: replace only the draw of the randomized election timeout in
        // etcd raft/raft.go with a seedable function (the pinned module is not modified)
        let raft_dir = Path::new(GOPATH).join("pkg/mod/github.com/!consensys/etcd@v3.3.13-quorum197+incompatible/raft");
        let orig = std::fs::read_to_string(raft_dir.join("raft.go")).expect("etcd raft/raft.go not in the Go module cache");
        let needle = "r.randomizedElectionTimeout = r.electionTimeout + globalRand.Intn(r.electionTimeout)";
        assert!(orig.contains(needle), "etcd raft.go does not contain the expected timeout draw");
        let ov = Path::new(env!("CARGO_TARGET_TMPDIR")).join("raft-go-overlay");
        std::fs::create_dir_all(&ov).unwrap();
        // the helper is appended to raft.go (it needs no new imports)
        let helper = std::fs::read_to_string(src.join("overlay_seeded.go.txt")).unwrap();
        let helper_body = helper.split_once("package raft\n").expect("overlay helper").1;
        let patched = orig.replace(needle, "r.randomizedElectionTimeout = r.electionTimeout + seededTimeout(r)");
        let patched = format!("{}\n{}", patched, helper_body);
        std::fs::write(ov.join("raft.go"), patched).unwrap();
        let json = format!("{{\"Replace\":{{\"{}\":\"{}\"}}}}", raft_dir.join("raft.go").display(), ov.join("raft.go").display());
        let ovj = ov.join("overlay.json");
        std::fs::write(&ovj, json).unwrap();
        let st = go_env(Command::new("go").args(["build", "-o"]).arg(&out).arg("-overlay").arg(&ovj).arg(".").current_dir(&src))
            .output()
            .expect("go toolchain not found (set QUORUM_NO_GO_ORACLE=1 to skip the Go oracle tests)");
        assert!(st.status.success(), "building the Go oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        Some(out)
    })
    .as_deref()
}

pub fn run_oracle(args: &[&str]) -> String {
    let bin = oracle_bin().expect("oracle disabled");
    let out = Command::new(bin).args(args).output().unwrap();
    assert!(out.status.success(), "oracle {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

pub fn hex_enc(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

pub fn hex_dec(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

// ---------------------------------------------------------------------------------------------
// chain helpers (the minter/handler tests)

use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::config::QuorumChainConfig;
use quorum_core::genesis::setup_genesis_block;
use quorum_ethdb::{rawdb, Database};
use std::sync::Arc;

/// Opens `<datadir>/geth/chaindata` the way the node does and a `BlockChain` over it with the
/// ethash full faker (the engine of raft chains).
pub fn open_chain(datadir: &Path) -> (Arc<dyn Database>, Arc<BlockChain>) {
    let chaindata = datadir.join("geth/chaindata");
    let db: Arc<dyn Database> = rawdb::new_level_db_database_with_freezer(&chaindata, 128, 128, chaindata.join("ancient"), "eth/db/chaindata/", false)
        .unwrap_or_else(|e| panic!("open {}: {e}", chaindata.display()));
    let res = setup_genesis_block(&db, None);
    if let Some(e) = &res.err {
        panic!("stored genesis: {e:?}");
    }
    let engine = quorum_consensus::ethash::Ethash::new_full_faker();
    let chain = BlockChain::new(
        db.clone(),
        Some(CacheConfig { snapshot_limit: 0, ..CacheConfig::default() }),
        Arc::new(res.config.clone()),
        engine,
        quorum_vm::interpreter::Config::default(),
        None,
        None,
        Some(QuorumChainConfig::default()),
    )
    .unwrap_or_else(|e| panic!("open blockchain: {e}"));
    (db, chain)
}
