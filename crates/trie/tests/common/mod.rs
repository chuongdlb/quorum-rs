#![allow(dead_code)]
pub mod gorand;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

pub fn go_env(cmd: &mut Command) -> &mut Command {
    let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
    cmd.env("PATH", path).env("GOPATH", GOPATH).env("GOCACHE", gocache_dir()).env("GOFLAGS", "-mod=mod")
}

/// Builds the Go trie oracle (`tests/oracle`, a program linking the Go `trie` package of the
/// GoQuorum source tree) once and returns the binary path.
pub fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trie-go-oracle");
        let st = go_env(Command::new("go").args(["build", "-o"]).arg(&out).arg(".").current_dir(&src))
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

/// Runs the Go oracle on a script (one operation per line) and returns one output line per
/// operation.
pub fn run_oracle(script: &[String]) -> Vec<String> {
    use std::io::Write;
    let mut child = Command::new(oracle_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let text = script.join("\n") + "\n";
    let writer = std::thread::spawn(move || {
        stdin.write_all(text.as_bytes()).unwrap();
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success(), "oracle failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().lines().map(|l| l.to_string()).collect()
}
