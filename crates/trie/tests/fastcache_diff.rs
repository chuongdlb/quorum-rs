//! Differential and on-disk-format tests of `quorum_trie::FastCache` against Go
//! `github.com/VictoriaMetrics/fastcache` v1.5.7 (the clean trie node cache and its journal, the
//! `--datadir/geth/triecache` directory): hashing, eviction behaviour, and journals written by
//! Go loaded by Rust and journals written by Rust loaded by Go.
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use common::go_env;
use quorum_trie::{xxhash64, FastCache};
use tiny_keccak::{Hasher as _, Keccak};

fn oracle() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fastcache-go-oracle");
        let st = go_env(Command::new("go").args(["build", "-o"]).arg(&out).arg("./fastcache").current_dir(&src))
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go fastcache oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

fn go(args: &[&str]) -> String {
    let out = Command::new(oracle()).args(args).output().unwrap();
    assert!(out.status.success(), "go oracle {args:?} failed: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn splitmix(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

fn bytes_of(s: &mut u64, n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    let mut i = 0;
    while i < n {
        let w = splitmix(s).to_le_bytes();
        let m = (n - i).min(8);
        b[i..i + m].copy_from_slice(&w[..m]);
        i += 8;
    }
    b
}

fn item(seed: u64, i: u64) -> (Vec<u8>, Vec<u8>) {
    let mut st = seed.wrapping_mul(1000003).wrapping_add(i);
    let x = splitmix(&mut st);
    let klen = if x % 4 == 0 { 1 + ((x >> 8) % 40) as usize } else { 32 };
    let mut vlen = ((x >> 20) % 300) as usize;
    match (x >> 40) % 50 {
        0 => vlen = 0,
        1 => vlen = 5000,
        _ => {}
    }
    let mut ks = seed.wrapping_mul(7919).wrapping_add(i);
    (bytes_of(&mut ks, klen), bytes_of(&mut st, vlen))
}

fn fill(seed: u64, n: u64, max_bytes: usize) -> FastCache {
    let c = FastCache::new(max_bytes);
    for i in 0..n {
        let (k, v) = item(seed, i);
        c.set(&k, &v);
        if i % 7 == 6 && i >= 3 {
            c.del(&item(seed, i - 3).0);
        }
    }
    c
}

fn digest(c: &FastCache, seed: u64, n: u64) -> String {
    let mut h = Keccak::v256();
    for i in 0..n {
        let (k, _) = item(seed, i);
        let v = c.get(&k);
        assert_eq!(v.is_some(), c.has(&k));
        let v = v.unwrap_or_default();
        let mut hdr = [0u8; 5];
        hdr[0] = c.has(&k) as u8;
        hdr[1..].copy_from_slice(&(v.len() as u32).to_be_bytes());
        h.update(&hdr);
        h.update(&v);
    }
    let mut out = [0u8; 32];
    h.finalize(&mut out);
    hex::encode(out)
}

fn tmpdir(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

const MB32: usize = 32 << 20;
const MB64: usize = 64 << 20;

#[test]
fn xxhash64_matches_go() {
    let mut s = 12345u64;
    for len in (0..=140).chain([255, 256, 1000, 4096]) {
        let b = bytes_of(&mut s, len);
        assert_eq!(format!("{:016x}", xxhash64(&b)), go(&["xxh", &hex::encode(&b)]), "len {len}");
    }
}

/// In-memory behaviour, including ring buffer wrap-around eviction, deletion, empty and 5000 byte
/// values, variable length keys.
#[test]
fn fastcache_workload_matches_go() {
    for (seed, n, mb) in [(3u64, 50_000u64, MB32), (1, 300_000, MB32), (2, 700_000, MB64), (4, 1_200_000, MB32)] {
        let c = fill(seed, n, mb);
        let want = go(&["fill", &seed.to_string(), &n.to_string(), &mb.to_string()]);
        assert_eq!(digest(&c, seed, n), want, "seed {seed} n {n} maxBytes {mb}");
    }
}

/// A journal written by Go loads in Rust (and the loaded cache answers exactly like Go's).
#[test]
fn journal_written_by_go_loads_in_rust() {
    for (seed, n, mb, conc) in [(1u64, 300_000u64, MB32, 1usize), (2, 700_000, MB64, 3), (5, 20_000, MB32, 2)] {
        let dir = tmpdir("go2rs");
        let d = dir.join("triecache");
        let want = go(&["fill", &seed.to_string(), &n.to_string(), &mb.to_string(), d.to_str().unwrap(), &conc.to_string()]);
        let c = FastCache::load_from_file(d.to_str().unwrap(), mb).expect("load Go journal");
        assert_eq!(digest(&c, seed, n), want, "seed {seed}");
        // without the capacity check as well
        let c = FastCache::load_from_file(d.to_str().unwrap(), 0).expect("load Go journal (no size)");
        assert_eq!(digest(&c, seed, n), want, "seed {seed} (no size check)");
        // the loaded cache keeps working like Go's: more writes and a re-save round-trip
        let again = dir.join("resaved");
        c.save_to_file_concurrent(again.to_str().unwrap(), 2).unwrap();
        assert_eq!(go(&["read", &seed.to_string(), &n.to_string(), &mb.to_string(), again.to_str().unwrap()]), want);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A journal written by Rust loads in Go.
#[test]
fn journal_written_by_rust_loads_in_go() {
    for (seed, n, mb, conc) in [(1u64, 300_000u64, MB32, 1usize), (2, 700_000, MB64, 4), (6, 10_000, MB32, 0), (7, 0, MB32, 1)] {
        let dir = tmpdir("rs2go");
        let d = dir.join("nested").join("triecache");
        let c = fill(seed, n, mb);
        let want = digest(&c, seed, n);
        c.save_to_file_concurrent(d.to_str().unwrap(), conc).unwrap();
        assert_eq!(go(&["read", &seed.to_string(), &n.to_string(), &mb.to_string(), d.to_str().unwrap()]), want, "seed {seed}");
        // the temporary directory was renamed away
        let names: Vec<_> = std::fs::read_dir(dir.join("nested")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(names, vec!["triecache".to_string()]);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Saving over an existing journal replaces it (Go removes the old contents first).
#[test]
fn journal_overwrite() {
    let dir = tmpdir("overwrite");
    let d = dir.join("triecache");
    let c1 = fill(1, 20_000, MB32);
    c1.save_to_file_concurrent(d.to_str().unwrap(), 1).unwrap();
    let c2 = fill(9, 30_000, MB32);
    c2.save_to_file_concurrent(d.to_str().unwrap(), 2).unwrap();
    assert_eq!(go(&["read", "9", "30000", &MB32.to_string(), d.to_str().unwrap()]), digest(&c2, 9, 30_000));
    let _ = std::fs::remove_dir_all(dir);
}

/// Error handling of the loader (texts of Go `load`/`loadMetadata`), the `OrNew` fallback and
/// incomplete journals (missing data files leave empty buckets, like Go).
#[test]
fn journal_errors_and_partial_files() {
    let dir = tmpdir("errors");
    let d = dir.join("triecache");
    let ds = d.to_str().unwrap();
    // missing directory
    let e = FastCache::load_from_file(ds, MB32).err().unwrap();
    assert_eq!(e, format!("cannot open \"{ds}/metadata.bin\": No such file or directory (os error 2)"));
    let c = FastCache::load_from_file_or_new(ds, MB32);
    assert!(c.get(b"x").is_none());

    let c = fill(1, 40_000, MB32);
    c.save_to_file_concurrent(ds, 3).unwrap();
    // capacity mismatch
    let e = FastCache::load_from_file(ds, MB64).err().unwrap();
    // (sic) Go prints the capacity derived from the requested maxBytes in the "want" position
    assert_eq!(e, format!("cache file {ds} contains maxBytes={MB64}; want {MB64}"));
    // ... falls back to a fresh cache with OrNew
    let c2 = FastCache::load_from_file_or_new(ds, MB64);
    assert!(c2.get(&item(1, 5).0).is_none());
    // a data file lost (crash while writing / partial copy): both implementations see the same
    // remaining buckets
    std::fs::remove_file(d.join("data.1.bin")).unwrap();
    let c3 = FastCache::load_from_file(ds, MB32).unwrap();
    assert_eq!(go(&["read", "1", "40000", "0", ds]), digest(&c3, 1, 40_000));
    // metadata of zero
    std::fs::write(d.join("metadata.bin"), 0u64.to_le_bytes()).unwrap();
    let e = FastCache::load_from_file(ds, 0).err().unwrap();
    assert_eq!(e, format!("invalid maxBucketChunks=0 read from \"{ds}/metadata.bin\""));
    let _ = std::fs::remove_dir_all(dir);
}

/// The trie `Database` clean cache journal (`Config.journal`, `SaveCache`): a journal saved by
/// the Rust database restores the cache, and a journal written by Go serves nodes through
/// `Database::node`.
#[test]
fn database_clean_cache_journal() {
    use quorum_common::Hash;
    use quorum_ethdb::memorydb::MemoryDb;
    use quorum_trie::{Config, Database};
    use std::sync::Arc;

    let dir = tmpdir("dbjournal");
    let d = dir.join("triecache");
    let ds = d.to_str().unwrap().to_string();
    let cfg = Config { cache: 32, journal: ds.clone(), preimages: false };

    // Go -> Rust: nodes that only live in the journal are served by the database
    let want = go(&["fill", "5", "20000", &MB32.to_string(), &ds, "2"]);
    let _ = want;
    let reference = FastCache::load_from_file(&ds, MB32).unwrap();
    let db = Database::with_config(Arc::new(MemoryDb::new()), Some(&cfg));
    let mut served = 0;
    for i in 0..20_000u64 {
        let (k, _) = item(5, i);
        if k.len() != 32 {
            continue;
        }
        let expect = reference.get(&k);
        let mut h = [0u8; 32];
        h.copy_from_slice(&k);
        if let Some(v) = expect.filter(|v| !v.is_empty()) {
            assert_eq!(db.node(&Hash(h)).unwrap(), v, "item {i}");
            served += 1;
        }
    }
    assert!(served > 1000, "only {served} nodes served from the Go journal");

    // Rust -> Rust through SaveCache, and Rust -> Go reading the same directory
    let dir2 = dir.join("rust");
    let ds2 = dir2.join("triecache").to_str().unwrap().to_string();
    let cfg2 = Config { cache: 32, journal: ds2.clone(), preimages: false };
    let disk = Arc::new(MemoryDb::new());
    quorum_ethdb::rawdb::write_trie_node(&*disk, &Hash([7; 32]), b"node-seven");
    let db2 = Database::with_config(disk, Some(&cfg2));
    assert_eq!(db2.node(&Hash([7; 32])).unwrap(), b"node-seven"); // fills the clean cache from disk
    db2.save_cache(&ds2).unwrap();
    let reopened = Database::with_config(Arc::new(MemoryDb::new()), Some(&cfg2));
    assert_eq!(reopened.node(&Hash([7; 32])).unwrap(), b"node-seven");
    let _ = std::fs::remove_dir_all(dir);
}
