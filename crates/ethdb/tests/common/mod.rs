//! Helpers shared by the Go-interop integration tests: building and running the Go oracle.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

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
pub const GETH: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/geth";

pub fn go_env(cmd: &mut Command) -> &mut Command {
    let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
    cmd.env("PATH", path).env("GOPATH", GOPATH).env("GOCACHE", gocache_dir()).env("GOFLAGS", "-mod=mod")
}

/// Builds the Go oracle in `tests/oracle` once and returns the binary path.
pub fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        // a prebuilt oracle (for instance cross built for linux, to run these tests in a
        // container whose data directory is on another file system)
        if let Ok(p) = std::env::var("QUORUM_GO_ORACLE_BIN") {
            return PathBuf::from(p);
        }
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ethdb-go-oracle");
        // The Go freezer table implementation is unexported: copy it verbatim (package renamed)
        // from the Go repository into the oracle module.
        let go_src = std::fs::read_to_string("/Users/henry/source/quorum/core/rawdb/freezer_table.go")
            .expect("Go source tree not found");
        std::fs::write(
            src.join("freezertable/freezer_table.go"),
            go_src.replacen("package rawdb", "package freezertable", 1),
        )
        .unwrap();
        let st = go_env(Command::new("go").args(["build", "-o"]).arg(&out).arg(".").current_dir(&src))
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

pub fn run_oracle(args: &[&str]) -> String {
    let out = Command::new(oracle_bin()).args(args).output().unwrap();
    assert!(out.status.success(), "oracle {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

pub fn tempdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn count_files(dir: &Path, ext: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().extension().map_or(false, |x| x == ext))
        .count()
}

use quorum_common::keccak256;
use tiny_keccak::{Hasher, Keccak};

/// Length-prefixed key/value stream hashing shared with the Go oracle (`writeKV`).
pub fn write_kv(h: &mut Keccak, k: &[u8], v: &[u8]) {
    h.update(&(k.len() as u32).to_be_bytes());
    h.update(k);
    h.update(&(v.len() as u32).to_be_bytes());
    h.update(v);
}

pub fn finish(h: Keccak) -> String {
    let mut out = [0u8; 32];
    h.finalize(&mut out);
    hex::encode(out)
}

/// The deterministic test item of the Go oracle (`blob`).
pub fn blob(kind: &str, i: usize, seed: usize) -> Vec<u8> {
    let h = keccak256(format!("{kind}/{i}/{seed}").as_bytes()).0;
    if kind == "hashes" {
        return h.to_vec();
    }
    let size = 1 + (h[0] as usize) % 200 + (h[1] as usize) % 3 * 400;
    let mut out = Vec::with_capacity(size + 32);
    match h[2] % 3 {
        0 => {
            while out.len() < size {
                out.extend_from_slice(&h[..8]);
            }
        }
        1 => {
            let mut cur = h;
            while out.len() < size {
                cur = keccak256(&cur).0;
                out.extend_from_slice(&cur);
            }
        }
        _ => out = vec![0u8; size],
    }
    out.truncate(size);
    out
}

/// Asserts that two directories hold exactly the same files with identical contents.
pub fn assert_dirs_identical(a: &Path, b: &Path) {
    let list = |d: &Path| {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "FLOCK")
            .collect();
        v.sort();
        v
    };
    let (la, lb) = (list(a), list(b));
    assert_eq!(la, lb, "file sets differ between {a:?} and {b:?}");
    for f in la {
        let (x, y) = (std::fs::read(a.join(&f)).unwrap(), std::fs::read(b.join(&f)).unwrap());
        assert!(x == y, "file {f} differs: {} vs {} bytes", x.len(), y.len());
    }
}

/// Recursively copies a directory (used to run Go and Rust on identical starting data).
pub fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        let to = dst.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to);
        } else {
            std::fs::copy(e.path(), to).unwrap();
        }
    }
}
