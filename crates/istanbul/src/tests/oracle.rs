//! Shared helper: builds and runs the Go istanbul oracle (`tests/oracle`, linking the GoQuorum
//! source tree). PORTING rule 11: a missing Go toolchain fails the tests; only
//! `QUORUM_NO_GO_ORACLE=1` skips them (printed).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const GO_BIN_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin";
pub const GOPATH: &str = "/Users/henry/source/quorum-rs-toolchain/gopath";
pub const GOQUORUM: &str = "/Users/henry/source/quorum";
fn gocache_dir() -> std::path::PathBuf {
    // The toolchain is read-only: never point Go's build cache into it.
    let d = std::env::var_os("QUORUM_GOCACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("quorum-rs-gocache"));
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn oracle_disabled(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1");
        return true;
    }
    false
}

pub fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        // one binary per machine, replaced atomically by every process that builds it (no per-process leftovers)
        let out = std::env::temp_dir().join("istanbul-go-oracle-bin");
        let tmp_out = std::env::temp_dir().join(format!("istanbul-go-oracle-{}.tmp", std::process::id()));
        let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
        // The core hooks are added to the Go core packages with a build overlay: the
        // GoQuorum checkout is not touched.
        let go_core = |sub: &str| Path::new(GOQUORUM).join("consensus/istanbul").join(sub).join("zz_oracle_hooks.go");
        let overlay = std::env::temp_dir().join(format!("istanbul-go-overlay-{}.json", std::process::id()));
        let json = format!(
            "{{\"Replace\":{{{:?}:{:?},{:?}:{:?}}}}}",
            go_core("qbft/core").to_str().unwrap(),
            src.join("overlay/qbft_hooks.go.txt").to_str().unwrap(),
            go_core("ibft/core").to_str().unwrap(),
            src.join("overlay/ibft_hooks.go.txt").to_str().unwrap(),
        );
        std::fs::write(&overlay, json).unwrap();
        let st = Command::new("go")
            .args(["build", "-o"])
            .arg(&tmp_out)
            .arg("-overlay")
            .arg(&overlay)
            .arg(".")
            .current_dir(&src)
            .env("PATH", path)
            .env("GOPATH", GOPATH)
            .env("GOCACHE", gocache_dir())
            .env("GOFLAGS", "-mod=mod")
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        let _ = std::fs::remove_file(&overlay);
        std::fs::rename(&tmp_out, &out).expect("installing the Go oracle binary");
        out
    })
}

pub fn oracle(args: &[&str]) -> Vec<u8> {
    let out = Command::new(oracle_bin()).args(args).stdin(Stdio::null()).output().expect("running the oracle");
    assert!(out.status.success(), "oracle {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// Runs the oracle with the given stdin and returns its stdout lines.
pub fn oracle_stdin(args: &[&str], input: &str) -> Vec<String> {
    let mut child = Command::new(oracle_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("running the oracle");
    let mut stdin = child.stdin.take().unwrap();
    let data = input.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(data.as_bytes());
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success(), "oracle {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect()
}
