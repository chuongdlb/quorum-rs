//! Helpers shared by the Go-interop integration tests: building and running the Go oracle.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const GO_BIN_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin";
pub const GOPATH: &str = "/Users/henry/source/quorum-rs-toolchain/gopath";
pub const GOCACHE: &str = "/Users/henry/source/quorum-rs-toolchain/gocache";
pub const GETH: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/geth";

pub fn go_env(cmd: &mut Command) -> &mut Command {
    let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
    cmd.env("PATH", path).env("GOPATH", GOPATH).env("GOCACHE", GOCACHE).env("GOFLAGS", "-mod=mod")
}

/// Builds the Go oracle in `tests/oracle` once and returns the binary path.
pub fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ethdb-go-oracle");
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
