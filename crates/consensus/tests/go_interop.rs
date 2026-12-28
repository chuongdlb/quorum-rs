//! Go interop of the ethash cache and dataset files, in both directions (rule 10).
//!
//! * A cache file written by Go's `ethash.MakeCache` is picked up as it is by the Rust engine
//!   (the file is not rewritten), and the file Rust writes is byte-identical to Go's.
//! * A (test mode) dataset file written by a Go sealing engine is used as is by the Rust
//!   miner, the Rust file is byte-identical, and a nonce found by Go verifies in Rust.

use quorum_common::{Hash, U256};
use quorum_consensus::ethash::{self, Config, Ethash, Mode};
use quorum_consensus::Engine;
use quorum_types::{encode_nonce, Block, Header};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::channel;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const GO_BIN_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin";
const GOPATH: &str = "/Users/henry/source/quorum-rs-toolchain/gopath";
fn gocache_dir() -> std::path::PathBuf {
    // The toolchain is read-only: never point Go's build cache into it.
    let d = std::env::var_os("QUORUM_GOCACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("quorum-rs-gocache"));
    let _ = std::fs::create_dir_all(&d);
    d
}

const ORACLE_MAIN: &str = include_str!("testdata/ethash_oracle_main.go.txt");
const ORACLE_MOD: &str = include_str!("testdata/ethash_oracle_go.mod.txt");
const ORACLE_SUM: &str = include_str!("testdata/ethash_oracle_go.sum.txt");

fn tempdir(name: &str) -> PathBuf {
    let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let d = base.join(format!("ethash-interop-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = tempdir("oracle-src");
        std::fs::write(dir.join("main.go"), ORACLE_MAIN).unwrap();
        std::fs::write(dir.join("go.mod"), ORACLE_MOD).unwrap();
        std::fs::write(dir.join("go.sum"), ORACLE_SUM).unwrap();
        let out = dir.join("ethashoracle");
        let path = format!("{GO_BIN_DIR}:{}", std::env::var("PATH").unwrap_or_default());
        let st = Command::new("go")
            .args(["build", "-o"])
            .arg(&out)
            .arg(".")
            .current_dir(&dir)
            .env("PATH", path)
            .env("GOPATH", GOPATH)
            .env("GOCACHE", gocache_dir())
            .env("GOFLAGS", "-mod=mod")
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go ethash oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

fn run_oracle(args: &[&str]) -> String {
    let out = Command::new(oracle_bin()).args(args).output().unwrap();
    assert!(out.status.success(), "oracle {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn files(dir: &Path) -> Vec<(String, std::fs::Metadata)> {
    let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).map(|e| (e.file_name().to_string_lossy().to_string(), e.metadata().unwrap())).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn mtime(p: &Path) -> std::time::SystemTime {
    std::fs::metadata(p).unwrap().modified().unwrap()
}

#[test]
fn cache_files_both_ways() {
    for block in [0u64, 30001] {
        let go_dir = tempdir("cache-go");
        let rs_dir = tempdir("cache-rs");
        run_oracle(&["mkcache", go_dir.to_str().unwrap(), &block.to_string()]);
        ethash::make_cache(block, rs_dir.to_str().unwrap());

        // 1. same file name and byte-identical content
        let (g, r) = (files(&go_dir), files(&rs_dir));
        assert_eq!(g.len(), 1, "Go wrote {:?}", g.iter().map(|f| &f.0).collect::<Vec<_>>());
        assert_eq!(r.len(), 1, "Rust wrote {:?}", r.iter().map(|f| &f.0).collect::<Vec<_>>());
        assert_eq!(g[0].0, r[0].0, "file name");
        assert!(g[0].0.starts_with("cache-R23-"));
        let gbytes = std::fs::read(go_dir.join(&g[0].0)).unwrap();
        let rbytes = std::fs::read(rs_dir.join(&r[0].0)).unwrap();
        assert_eq!(gbytes.len(), rbytes.len());
        assert!(gbytes == rbytes, "cache file content differs (block {block})");
        assert_eq!(&gbytes[..8], &[0xfe, 0xca, 0xdd, 0xba, 0xad, 0xde, 0xe1, 0xfe], "dump magic");

        // 2. Rust accepts the Go file as it is (no regeneration: same inode content and mtime)
        let before = mtime(&go_dir.join(&g[0].0));
        std::thread::sleep(Duration::from_millis(20));
        ethash::make_cache(block, go_dir.to_str().unwrap());
        assert_eq!(mtime(&go_dir.join(&g[0].0)), before, "Rust rewrote the Go cache file");
        assert_eq!(files(&go_dir).len(), 1);

        // 3. Go accepts the Rust file as it is
        let before = mtime(&rs_dir.join(&r[0].0));
        std::thread::sleep(Duration::from_millis(20));
        run_oracle(&["mkcache", rs_dir.to_str().unwrap(), &block.to_string()]);
        assert_eq!(mtime(&rs_dir.join(&r[0].0)), before, "Go rewrote the Rust cache file");
        assert_eq!(files(&rs_dir).len(), 1);
    }
}

fn rust_seal(dataset_dir: &Path, number: u64, difficulty: u64) -> (u64, Hash, Hash) {
    let e = Ethash::new(Config { pow_mode: Mode::Test, dataset_dir: dataset_dir.to_str().unwrap().to_string(), datasets_on_disk: 2, datasets_in_mem: 1, ..Default::default() }, Vec::new(), false);
    let h = Header { number: U256::from(number), difficulty: U256::from(difficulty), ..Default::default() };
    let (tx, rx) = channel();
    e.seal_inner(None, Arc::new(Block::new_with_header(&h)), Some(tx), None).unwrap();
    let b = rx.recv_timeout(Duration::from_secs(60)).expect("seal timeout");
    let sh = e.seal_hash(&h);
    e.close_engine();
    (b.nonce(), b.mix_digest(), sh)
}

#[test]
fn dataset_files_both_ways() {
    let go_dir = tempdir("ds-go");
    let rs_dir = tempdir("ds-rs");
    // difficulty 100 mining in test mode (32 KiB dataset) needs ~100 hashes
    let out = run_oracle(&["seal", go_dir.to_str().unwrap(), "1", "100"]);
    let parts: Vec<&str> = out.split_whitespace().collect();
    let (go_nonce, go_mix, go_sealhash) = (u64::from_str_radix(parts[0], 16).unwrap(), parts[1].to_string(), parts[2].to_string());

    let (rs_nonce, rs_mix, rs_sealhash) = rust_seal(&rs_dir, 1, 100);
    assert_eq!(hex::encode(rs_sealhash.0), go_sealhash, "seal hash");

    // same file name and content (the engines also generate the next epoch's dataset in the
    // background, so look at the file of the epoch of the sealed block only)
    let name = format!("full-R23-{}", hex::encode(&ethash::seed_hash(1)[..8]));
    assert!(go_dir.join(&name).exists(), "Go did not write {name}: {:?}", files(&go_dir).iter().map(|f| &f.0).collect::<Vec<_>>());
    assert!(rs_dir.join(&name).exists(), "Rust did not write {name}: {:?}", files(&rs_dir).iter().map(|f| &f.0).collect::<Vec<_>>());
    assert!(std::fs::read(go_dir.join(&name)).unwrap() == std::fs::read(rs_dir.join(&name)).unwrap(), "dataset file differs");
    assert_eq!(std::fs::metadata(go_dir.join(&name)).unwrap().len(), 8 + 32 * 1024);

    // the Go solution verifies in Rust (light verification from a cache, in test mode) and the
    // Rust solution verifies as a Go-sized check of the same dataset words
    let verifier = Ethash::new(Config { pow_mode: Mode::Test, ..Default::default() }, Vec::new(), false);
    let h = Header { number: U256::from(1u64), difficulty: U256::from(100u64), nonce: encode_nonce(go_nonce), mix_digest: Hash::from_slice(&hex::decode(&go_mix).unwrap()), ..Default::default() };
    verifier.verify_seal_for_test(&h).expect("Rust rejects the Go solution");
    let h = Header { number: U256::from(1u64), difficulty: U256::from(100u64), nonce: encode_nonce(rs_nonce), mix_digest: rs_mix, ..Default::default() };
    verifier.verify_seal_for_test(&h).expect("Rust rejects its own solution");
    verifier.close_engine();

    // Rust uses the Go file as it is, and Go uses the Rust file as it is
    let before = mtime(&go_dir.join(&name));
    std::thread::sleep(Duration::from_millis(20));
    let _ = rust_seal(&go_dir, 1, 100);
    assert_eq!(mtime(&go_dir.join(&name)), before, "Rust rewrote the Go dataset file");
    let before = mtime(&rs_dir.join(&name));
    std::thread::sleep(Duration::from_millis(20));
    run_oracle(&["seal", rs_dir.to_str().unwrap(), "1", "100"]);
    assert_eq!(mtime(&rs_dir.join(&name)), before, "Go rewrote the Rust dataset file");
}
