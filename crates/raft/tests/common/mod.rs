//! Shared helpers of the integration tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// A fresh empty directory under the target dir (unique per call).
pub fn scratch(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let base = std::env::var("CARGO_TARGET_TMPDIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let d = base.join(format!("raft-{}-{}-{}", name, std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Extracts the auditor archive `<id>.tar.gz` and returns `<dir>/<id>/data`.
/// Returns `None` only with `QUORUM_NO_GO_ORACLE=1`; panics when the archive is missing.
pub fn extract_datadir(id: &str) -> Option<PathBuf> {
    let tgz = archives_dir().join(format!("{}.tar.gz", id));
    if !tgz.exists() {
        if no_go_oracle() {
            return None;
        }
        panic!("Go-written datadir archive {} is missing (set QUORUM_NO_GO_ORACLE=1 to skip)", tgz.display());
    }
    let d = scratch(id);
    let st = Command::new("tar").arg("-xzf").arg(&tgz).arg("-C").arg(&d).status().expect("tar");
    assert!(st.success(), "tar failed");
    Some(d.join(id).join("data"))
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
pub const GOCACHE: &str = "/Users/henry/source/quorum-rs-toolchain/gocache";

pub fn go_env(cmd: &mut Command) -> &mut Command {
    let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
    cmd.env("PATH", path)
        .env("GOROOT", "/Users/henry/source/quorum-rs-toolchain/go1.20/go")
        .env("GOPATH", GOPATH)
        .env("GOCACHE", GOCACHE)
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
