//! Go interop for `quorum-state`, in both directions, on real LevelDB databases.
//!
//! The Go oracle (`tests/testdata/state_oracle_main.go.txt`, built against the GoQuorum
//! sources) uses Go's own `core/state` with a LevelDB `chaindata`-style database.
//!
//! 1. Go builds a state database from a random op script (accounts, balances, nonces, code,
//!    storage, suicides, snapshots/reverts, Quorum privacy metadata and managed parties),
//!    committing several times.
//! 2. Rust opens a copy of that database and loads every committed root: `Dump` JSON and the
//!    Quorum account extra data must equal what Go prints for the same database.
//! 3. Rust applies a second script on top of Go's head, committing and flushing to disk. Go
//!    applies the same script to its own copy. Every intermediate/committed root must be
//!    equal and the two databases must hold byte-identical key/value sets (trie nodes, code
//!    keys, preimages, account-extra-data root linkage keys).
//! 4. Go opens the database Rust wrote and dumps the final root; the dump must equal Go's.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::{rawdb, Closer, Iteratee};
use quorum_state::{new_state_privacy_metadata, StateDatabase, StateDb};
use quorum_types::PrivacyFlagType;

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

const ORACLE_MAIN: &str = include_str!("testdata/state_oracle_main.go.txt");
const ORACLE_MOD: &str = include_str!("testdata/state_oracle_go.mod.txt");
const ORACLE_SUM: &str = include_str!("testdata/state_oracle_go.sum.txt");

fn tempdir(name: &str) -> PathBuf {
    let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let d = base.join(format!("state-interop-{name}-{}", std::process::id()));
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
        let out = dir.join("stateoracle");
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
        assert!(st.status.success(), "building the Go state oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

fn run_oracle(args: &[&str]) -> String {
    let out = Command::new(oracle_bin()).args(args).output().unwrap();
    assert!(out.status.success(), "oracle {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == "LOCK" {
            continue;
        }
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

// ----------------------------------------------------------------------------- scripts

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn hex(&mut self, n: usize) -> String {
        (0..n).map(|_| format!("{:02x}", self.below(256))).collect()
    }
}

/// A random op script; `accounts` addresses are used, ending with a commit.
fn gen_script(seed: u64, accounts: usize, rounds: usize) -> String {
    let mut r = Rng(seed);
    let addrs: Vec<String> = (0..accounts).map(|i| format!("0x{:040x}", 0x1000 + i as u128 * 0x1111 + (seed as u128 & 0xff))).collect();
    let mut s = String::new();
    let mut depth = 0usize;
    for round in 0..rounds {
        for _ in 0..60 {
            let a = &addrs[r.below(accounts as u64) as usize];
            match r.below(20) {
                0 | 1 => writeln!(s, "bal {a} {}", r.below(1_000_000_000)).unwrap(),
                2 => writeln!(s, "addbal {a} {}", r.below(1000)).unwrap(),
                3 => writeln!(s, "addbal {a} 0").unwrap(),
                4 => writeln!(s, "nonce {a} {}", r.below(50)).unwrap(),
                5 => {
                    let n = 1 + r.below(60) as usize;
                    writeln!(s, "code {a} 0x{}", r.hex(n)).unwrap()
                }
                6..=10 => {
                    let k = r.hex(2);
                    let v = if r.below(4) == 0 { "00".to_string() } else { { let n = 1 + r.below(32) as usize; r.hex(n) } };
                    writeln!(s, "state {a} 0x{k} 0x{v}").unwrap()
                }
                11 => writeln!(s, "suicide {a}").unwrap(),
                12 => writeln!(s, "pm {a} 0x{} {}", r.hex(64), r.below(4)).unwrap(),
                13 => {
                    if r.below(3) == 0 {
                        writeln!(s, "pmnil {a}").unwrap()
                    } else {
                        writeln!(s, "pm {a} 0x{} {}", r.hex(64), r.below(4)).unwrap()
                    }
                }
                14 => {
                    let n = 1 + r.below(3);
                    let ps: Vec<String> = (0..n).map(|_| format!("party{}", r.below(10))).collect();
                    writeln!(s, "parties {a} {}", ps.join(",")).unwrap()
                }
                15 => {
                    depth += 1;
                    s.push_str("snap\n")
                }
                16 => {
                    if depth > 0 {
                        depth -= 1;
                        s.push_str("revert\n")
                    }
                }
                17 => {
                    depth = 0;
                    s.push_str("finalise\n")
                }
                18 => {
                    depth = 0;
                    s.push_str("inter\n")
                }
                _ => writeln!(s, "state {a} 0x{} 0x{}", r.hex(1), r.hex(32)).unwrap(),
            }
        }
        s.push_str(if round % 3 == 2 { "commit0\n" } else { "commit\n" });
        depth = 0;
    }
    s
}

fn addr_of(s: &str) -> Address {
    Address::from_slice(&hex::decode(s.trim_start_matches("0x")).unwrap())
}
fn hash_of(s: &str) -> Hash {
    let mut b = hex::decode(s.trim_start_matches("0x")).unwrap();
    // common.HexToHash: left-pad / keep the rightmost 32 bytes
    while b.len() < 32 {
        b.insert(0, 0);
    }
    Hash::from_slice(&b[b.len() - 32..])
}

/// The Rust twin of the oracle's `apply`; returns the oracle-format output lines.
fn rust_apply(dir: &Path, start: Hash, script: &str) -> String {
    let kv = Arc::new(LevelDb::new(dir, 16, 16, "", false).unwrap());
    let db = rawdb::new_database(kv.clone());
    let sdb = StateDatabase::new(db);
    let mut st = StateDb::new(start, sdb.clone()).unwrap();
    let mut revs: Vec<i32> = Vec::new();
    let mut out = String::new();
    for line in script.lines() {
        let p: Vec<&str> = line.split_whitespace().collect();
        if p.is_empty() {
            continue;
        }
        match p[0] {
            "bal" => st.set_balance(&addr_of(p[1]), &U256::from_str_radix(p[2], 10).unwrap()),
            "addbal" => st.add_balance(&addr_of(p[1]), &U256::from_str_radix(p[2], 10).unwrap()),
            "nonce" => st.set_nonce(&addr_of(p[1]), p[2].parse().unwrap()),
            "code" => st.set_code(&addr_of(p[1]), hex::decode(p[2].trim_start_matches("0x")).unwrap()),
            "state" => st.set_state(&addr_of(p[1]), &hash_of(p[2]), &hash_of(p[3])),
            "suicide" => {
                st.suicide(&addr_of(p[1]));
            }
            "pm" => {
                let h = EncryptedPayloadHash::from_slice(&hex::decode(p[2].trim_start_matches("0x")).unwrap());
                st.set_privacy_metadata(&addr_of(p[1]), Some(new_state_privacy_metadata(h, PrivacyFlagType(p[3].parse().unwrap()))))
            }
            "pmnil" => st.set_privacy_metadata(&addr_of(p[1]), None),
            "parties" => st.set_managed_parties(&addr_of(p[1]), p[2].split(',').map(String::from).collect()),
            "snap" => revs.push(st.snapshot()),
            "revert" => st.revert_to_snapshot(revs.pop().unwrap()),
            "finalise" => {
                st.finalise(true);
                revs.clear();
            }
            "inter" => {
                writeln!(out, "inter {}", hex::encode(st.intermediate_root(true).as_bytes())).unwrap();
                revs.clear();
            }
            "commit" | "commit0" => {
                let root = st.commit(p[0] == "commit").unwrap();
                sdb.trie_db().commit(root, false, None).unwrap();
                writeln!(out, "root {}", hex::encode(root.as_bytes())).unwrap();
                revs.clear();
                st = StateDb::new(root, sdb.clone()).unwrap();
            }
            other => panic!("unknown op {other}"),
        }
    }
    drop(st);
    drop(sdb);
    kv.close().unwrap();
    out
}

fn script_addrs(script: &str) -> Vec<String> {
    let mut v: Vec<String> = script
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|w| w.len() == 42)
        .map(String::from)
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The Rust twin of the oracle's `dump`.
fn rust_dump(dir: &Path, root: &str, script: &str) -> String {
    let kv = Arc::new(LevelDb::new(dir, 16, 16, "", false).unwrap());
    let db = rawdb::new_database(kv.clone());
    let sdb = StateDatabase::new(db);
    let st = StateDb::new(hash_of(root), sdb).unwrap();
    let mut out = String::from_utf8(st.dump(false, false, false)).unwrap();
    out.push('\n');
    for a in script_addrs(script) {
        let addr = addr_of(&a);
        let (pm, err) = match st.get_privacy_metadata(&addr) {
            Ok(Some(pm)) => (format!("{}/{}", hex::encode(pm.creation_tx_hash.as_bytes()), pm.privacy_flag.0), "<nil>".to_string()),
            Ok(None) => ("nil".to_string(), "<nil>".to_string()),
            Err(e) => ("nil".to_string(), e),
        };
        let (mp, err2) = match st.get_managed_parties(&addr) {
            Ok(v) => (v, "<nil>".to_string()),
            Err(e) => (Vec::new(), e),
        };
        writeln!(out, "extra {} pm={pm} err={err} parties=[{}] err2={err2}", hex::encode(addr.as_bytes()), mp.join(" ")).unwrap();
    }
    drop(st);
    kv.close().unwrap();
    out
}

fn kv_set(dir: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
    let kv = LevelDb::new(dir, 16, 16, "", true).unwrap();
    let mut it = kv.new_iterator(&[], &[]);
    let mut v = Vec::new();
    while it.next() {
        v.push((it.key().to_vec(), it.value().to_vec()));
    }
    it.release();
    kv.close().unwrap();
    v
}

fn roots(out: &str) -> Vec<String> {
    out.lines().filter(|l| l.starts_with("root ")).map(|l| l[5..].to_string()).collect()
}

/// Returns whether the final state has: code, storage, privacy metadata, managed parties.
fn run_case(name: &str, seed: u64, accounts: usize, rounds1: usize, rounds2: usize) -> [bool; 4] {
    let work = tempdir(name);
    let s1 = gen_script(seed, accounts, rounds1);
    let s2 = gen_script(seed ^ 0xdead_beef, accounts, rounds2);
    let (f1, f2) = (work.join("s1.txt"), work.join("s2.txt"));
    std::fs::write(&f1, &s1).unwrap();
    std::fs::write(&f2, &s2).unwrap();
    let zero = format!("0x{}", "00".repeat(32));

    // 1. Go builds the database.
    let go_db = work.join("go");
    let out1 = run_oracle(&["apply", go_db.to_str().unwrap(), &zero, f1.to_str().unwrap()]);
    let r1 = roots(&out1);
    assert_eq!(r1.len(), rounds1);
    let head1 = r1.last().unwrap().clone();

    // 2. Rust reads every committed root of Go's database (read-only copy) and dumps it.
    let rust_view = work.join("rust-view");
    copy_dir(&go_db, &rust_view);
    for r in &r1 {
        let go_dump = run_oracle(&["dump", go_db.to_str().unwrap(), r, f1.to_str().unwrap()]);
        let rs_dump = rust_dump(&rust_view, r, &s1);
        assert_eq!(rs_dump, go_dump, "{name}: dump of Go root {r} differs");
    }
    // coverage summary of the final state (callers assert the scripts are not vacuous)
    let last = run_oracle(&["dump", go_db.to_str().unwrap(), &head1, f1.to_str().unwrap()]);
    let cov = [
        last.contains("\"code\": \""),
        last.contains("\"storage\""),
        last.lines().any(|l| l.starts_with("extra ") && !l.contains("pm=nil")),
        last.lines().any(|l| l.starts_with("extra ") && !l.contains("parties=[]")),
    ];
    // The keys Rust computes writing the same script from scratch are exactly Go's.
    let rust_fresh = work.join("rust-fresh");
    let out1_rs = rust_apply(&rust_fresh, Hash::ZERO, &s1);
    assert_eq!(out1_rs, out1, "{name}: roots of the phase 1 script differ");
    assert_eq!(kv_set(&rust_fresh) == kv_set(&go_db), true, "{name}: phase 1 key/value sets differ");

    // 3. Rust continues from Go's head, Go continues from its own copy.
    let rust_db = work.join("rust");
    copy_dir(&go_db, &rust_db);
    let go2 = work.join("go2");
    copy_dir(&go_db, &go2);
    let out2_go = run_oracle(&["apply", go2.to_str().unwrap(), &head1, f2.to_str().unwrap()]);
    let out2_rs = rust_apply(&rust_db, hash_of(&head1), &s2);
    assert_eq!(out2_rs, out2_go, "{name}: roots of the phase 2 script differ");
    let (a, b) = (kv_set(&rust_db), kv_set(&go2));
    assert_eq!(a.len(), b.len(), "{name}: key counts differ after phase 2");
    for (x, y) in a.iter().zip(b.iter()) {
        assert_eq!(x, y, "{name}: key/value mismatch at key {}", hex::encode(&x.0));
    }

    // 4. Go reads the database Rust wrote.
    let head2 = roots(&out2_go).last().unwrap().clone();
    let go_reads_rust = run_oracle(&["dump", rust_db.to_str().unwrap(), &head2, f2.to_str().unwrap()]);
    let go_reads_go = run_oracle(&["dump", go2.to_str().unwrap(), &head2, f2.to_str().unwrap()]);
    assert_eq!(go_reads_rust, go_reads_go, "{name}: Go cannot read Rust's database identically");
    // and the older roots are still intact in the Rust-written database
    for r in &r1 {
        let a = run_oracle(&["dump", rust_db.to_str().unwrap(), r, f1.to_str().unwrap()]);
        let b = run_oracle(&["dump", go_db.to_str().unwrap(), r, f1.to_str().unwrap()]);
        assert_eq!(a, b);
    }
    let _ = std::fs::remove_dir_all(&work);
    cov
}

#[test]
fn go_interop_small() {
    run_case("small", 1, 6, 3, 3);
}

#[test]
fn go_interop_medium() {
    assert_eq!(run_case("medium", 20261202, 12, 6, 6), [true; 4]);
}

#[test]
fn go_interop_seeds() {
    let mut cov = [false; 4];
    for seed in 100..108 {
        let c = run_case(&format!("seed{seed}"), seed, 8, 3, 3);
        for i in 0..4 {
            cov[i] |= c[i];
        }
    }
    assert_eq!(cov, [true; 4], "the random scripts never produced code/storage/privacy metadata/managed parties");
}

#[test]
fn go_interop_many_accounts() {
    run_case("many", 77, 60, 4, 4);
}

/// Databases from before code was prefixed (`c` + hash) keep code under the bare hash;
/// Go still reads those (`rawdb.ReadCode` tries the legacy key first), so must Rust.
#[test]
fn go_interop_legacy_unprefixed_code() {
    use quorum_ethdb::KeyValueWriter;
    let work = tempdir("legacy-code");
    let s1 = gen_script(5, 10, 3);
    let f1 = work.join("s1.txt");
    std::fs::write(&f1, &s1).unwrap();
    let zero = format!("0x{}", "00".repeat(32));
    let go_db = work.join("go");
    let out = run_oracle(&["apply", go_db.to_str().unwrap(), &zero, f1.to_str().unwrap()]);
    let head = roots(&out).last().unwrap().clone();
    let want = run_oracle(&["dump", go_db.to_str().unwrap(), &head, f1.to_str().unwrap()]);
    assert!(want.contains("\"code\": \""));
    // move every code entry to its legacy key
    {
        let kv = LevelDb::new(&go_db, 16, 16, "", false).unwrap();
        let mut it = kv.new_iterator(b"c", &[]);
        let mut moved = Vec::new();
        while it.next() {
            if it.key().len() == 33 {
                moved.push((it.key().to_vec(), it.value().to_vec()));
            }
        }
        it.release();
        assert!(!moved.is_empty());
        for (k, v) in moved {
            kv.delete(&k).unwrap();
            kv.put(&k[1..], &v).unwrap();
        }
        kv.close().unwrap();
    }
    assert_eq!(rust_dump(&go_db, &head, &s1), want);
    assert_eq!(run_oracle(&["dump", go_db.to_str().unwrap(), &head, f1.to_str().unwrap()]), want);
    let _ = std::fs::remove_dir_all(&work);
}

// ----------------------------------------------------------------------------- real geth datadir

fn copy_tree(from: &Path, to: &Path) {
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


const ARCHIVE_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs";

/// Rule 11: the Go datadir of the test is, by default, a fresh unpacked copy of the auditor's
/// archive `D2-qbft-full-snap` (`QUORUM_GO_DATADIR` may point somewhere else). Returns `None`
/// only for the explicit opt-out `QUORUM_NO_GO_ORACLE=1` (printed); a missing archive fails.
fn go_datadir(work: &Path) -> Option<PathBuf> {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("QUORUM_NO_GO_ORACLE=1: SKIPPING the test on the Go datadir (nothing was verified)");
        return None;
    }
    if let Ok(d) = std::env::var("QUORUM_GO_DATADIR") {
        assert!(Path::new(&d).join("geth").join("chaindata").is_dir(), "QUORUM_GO_DATADIR={d} has no geth/chaindata");
        return Some(PathBuf::from(d));
    }
    let dir = std::env::var("QUORUM_GO_DATADIR_ARCHIVES").unwrap_or_else(|_| ARCHIVE_DIR.to_string());
    let archive = Path::new(&dir).join("D2-qbft-full-snap.tar.gz");
    assert!(archive.is_file(), "Go datadir archive {} is missing (set QUORUM_NO_GO_ORACLE=1 to opt out)", archive.display());
    let unpack = work.join("unpacked");
    std::fs::create_dir_all(&unpack).unwrap();
    let st = std::process::Command::new("tar").arg("xzf").arg(&archive).arg("-C").arg(&unpack).status().expect("tar");
    assert!(st.success(), "unpacking {} failed", archive.display());
    let data = unpack.join("D2-qbft-full-snap").join("data");
    assert!(data.join("geth").join("chaindata").is_dir(), "archive layout: no data/geth/chaindata");
    Some(data)
}

/// Rule 10 on a datadir written by the real Go `geth` (not by the oracle): by default a copy of
/// the auditor's archive `D2-qbft-full-snap` (rule 11: the test fails when it is missing;
/// `QUORUM_GO_DATADIR` overrides, `QUORUM_NO_GO_ORACLE=1` opts out and says so).
///
/// 1. Rust reads the head block header of the chaindata and dumps the head state; the dump must
///    equal the one Go's `core/state` prints for the same database.
/// 2. Rust and Go each apply the same random script on top of the head state of their own copy;
///    the roots and the whole key/value sets must be equal, and Go must read Rust's result.
#[test]
fn go_geth_datadir_head_state() {
    let work = tempdir("geth-datadir");
    let Some(datadir) = go_datadir(&work) else { return };
    let chaindata = Path::new(&datadir).join("geth").join("chaindata");
    let go_db = work.join("go");
    copy_tree(&chaindata, &go_db);

    // the head block's state root, read with the Rust rawdb accessors
    let kv = Arc::new(LevelDb::new(&go_db, 16, 16, "", true).unwrap());
    let db = rawdb::new_database(kv.clone());
    let head_hash = rawdb::read_head_block_hash(&*kv);
    assert_ne!(head_hash, Hash::ZERO, "no head block in the Go chaindata");
    let number = rawdb::read_header_number(&*kv, &head_hash).expect("head header number");
    let header = rawdb::read_header(&*db, &head_hash, number).expect("head header");
    let root = hex::encode(header.root.as_bytes());
    eprintln!("Go datadir head: block {number} hash {} state root {root}", hex::encode(head_hash.as_bytes()));
    drop(db);
    kv.close().unwrap();

    // 1. dumps
    let script = work.join("s0.txt");
    std::fs::write(&script, "").unwrap();
    let go_dump = run_oracle(&["dump", go_db.to_str().unwrap(), &root, script.to_str().unwrap()]);
    let rs_view = work.join("rust-view");
    copy_tree(&chaindata, &rs_view);
    let rs_dump = rust_dump(&rs_view, &root, "");
    assert_eq!(rs_dump, go_dump, "dump of the Go datadir head state differs");
    assert!(go_dump.contains("\"accounts\""), "the head state is empty: nothing proven");

    // 2. continue from Go's head, both sides
    let s2 = gen_script(0x5eed, 20, 4);
    let f2 = work.join("s2.txt");
    std::fs::write(&f2, &s2).unwrap();
    let rust_db = work.join("rust");
    copy_tree(&chaindata, &rust_db);
    let go2 = work.join("go2");
    copy_tree(&chaindata, &go2);
    let out2_go = run_oracle(&["apply", go2.to_str().unwrap(), &format!("0x{root}"), f2.to_str().unwrap()]);
    let out2_rs = rust_apply(&rust_db, hash_of(&root), &s2);
    assert_eq!(out2_rs, out2_go, "roots of the script on top of the Go datadir differ");
    let (a, b) = (kv_set(&rust_db), kv_set(&go2));
    assert_eq!(a.len(), b.len(), "key counts differ after applying the script to the Go datadir");
    for (x, y) in a.iter().zip(b.iter()) {
        assert_eq!(x, y, "key/value mismatch at key {}", hex::encode(&x.0));
    }
    let head2 = roots(&out2_go).last().unwrap().clone();
    let go_reads_rust = run_oracle(&["dump", rust_db.to_str().unwrap(), &head2, f2.to_str().unwrap()]);
    let go_reads_go = run_oracle(&["dump", go2.to_str().unwrap(), &head2, f2.to_str().unwrap()]);
    assert_eq!(go_reads_rust, go_reads_go, "Go cannot read Rust's database identically");
    // the original head state is still intact and readable by Go in the Rust-written copy
    let orig = run_oracle(&["dump", rust_db.to_str().unwrap(), &root, script.to_str().unwrap()]);
    assert_eq!(orig, go_dump);
    let _ = std::fs::remove_dir_all(&work);
}
