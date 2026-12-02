//! Trie node storage on a real LevelDB directory, in both directions: tries (plain and secure,
//! with preimages) committed to LevelDB by the Go `trie.Database` are opened and iterated by
//! the Rust port, and tries committed by the Rust port are opened and iterated by Go.
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use common::go_env;
use quorum_common::{keccak256, Hash};
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::Closer;
use quorum_trie::{Config, Database, Iterator, SecureTrie, Trie};
use tiny_keccak::{Hasher as _, Keccak};

fn oracle() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ldbtrie-go-oracle");
        let st = go_env(Command::new("go").args(["build", "-o"]).arg(&out).arg("./ldbtrie").current_dir(&src))
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go ldbtrie oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

fn go(args: &[&str]) -> String {
    let out = Command::new(oracle()).args(args).output().unwrap();
    assert!(out.status.success(), "go oracle {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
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
    let klen = if x % 3 == 0 { 1 + ((x >> 8) % 12) as usize } else { 32 };
    let vlen = 1 + ((x >> 20) % 90) as usize;
    let mut ks = seed.wrapping_mul(7919).wrapping_add(i);
    (bytes_of(&mut ks, klen), bytes_of(&mut st, vlen))
}

struct Dig(Keccak, usize);

impl Dig {
    fn new() -> Dig {
        Dig(Keccak::v256(), 0)
    }
    fn add(&mut self, k: &[u8], v: &[u8]) {
        self.0.update(&(k.len() as u32).to_be_bytes());
        self.0.update(k);
        self.0.update(&(v.len() as u32).to_be_bytes());
        self.0.update(v);
        self.1 += 1;
    }
    fn finish(self) -> (usize, String) {
        let mut out = [0u8; 32];
        self.0.finalize(&mut out);
        (self.1, hex::encode(out))
    }
}

fn tmpdir(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("ldbtrie-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn leaves(it: Box<dyn quorum_trie::NodeIterator>) -> (usize, String) {
    let mut it = Iterator::new(it);
    let mut d = Dig::new();
    while it.next() {
        d.add(&it.key, &it.value);
    }
    assert!(it.err.is_none(), "{:?}", it.err);
    d.finish()
}

const CASES: &[(u64, u64, bool)] = &[(1, 5000, false), (2, 30_000, true), (3, 1, false), (4, 300, true)];

#[test]
fn go_committed_tries_open_in_rust() {
    for &(seed, n, secure) in CASES {
        let dir = tmpdir("go2rs");
        let out = go(&["write", dir.to_str().unwrap(), &seed.to_string(), &n.to_string(), if secure { "1" } else { "0" }]);
        let (root_hex, digest) = out.split_once(' ').unwrap();
        let mut root = [0u8; 32];
        root.copy_from_slice(&hex::decode(root_hex).unwrap());
        let root = Hash(root);

        let kv = Arc::new(LevelDb::new(&dir, 16, 16, "", false).unwrap());
        let cfg = Config { cache: 16, journal: String::new(), preimages: secure };
        let db = Database::with_config(kv.clone(), Some(&cfg));
        let got = if secure {
            let mut t = SecureTrie::new(root, db.clone()).unwrap();
            let r = leaves(t.node_iterator(&[]));
            // point reads and the preimages the Go secure trie stored
            for i in (0..n).step_by(97) {
                let (k, _) = item(seed, i);
                assert!(t.get(&k).is_some(), "item {i}");
                assert_eq!(db.preimage(&Hash(keccak256(&k).0)), Some(k.clone()), "preimage of item {i}");
            }
            r
        } else {
            let mut t = Trie::new(root, db.clone()).unwrap();
            let r = leaves(t.node_iterator(&[]));
            for i in (0..n).step_by(97) {
                let (k, _) = item(seed, i);
                assert!(t.get(&k).is_some(), "item {i}");
            }
            r
        };
        drop(db);
        kv.close().unwrap();
        // Go's own view of the same root (the Rust handle is closed: the directory is locked)
        let r = go(&["read", dir.to_str().unwrap(), root_hex]);
        assert!(r.ends_with(digest), "Go read {r} vs write digest {digest}");
        assert_eq!(format!("{} {}", got.0, got.1), r, "seed {seed} n {n} secure {secure}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn rust_committed_tries_open_in_go() {
    for &(seed, n, secure) in CASES {
        let dir = tmpdir("rs2go");
        let expect = go(&["write", tmpdir("expect").to_str().unwrap(), &seed.to_string(), &n.to_string(), if secure { "1" } else { "0" }]);
        let (go_root, go_digest) = expect.split_once(' ').unwrap();

        let kv = Arc::new(LevelDb::new(&dir, 16, 16, "", false).unwrap());
        let cfg = Config { cache: 16, journal: String::new(), preimages: secure };
        let db = Database::with_config(kv.clone(), Some(&cfg));
        let (root, digest) = if secure {
            let mut t = SecureTrie::new(Hash::ZERO, db.clone()).unwrap();
            for i in 0..n {
                let (k, v) = item(seed, i);
                t.update(&k, &v);
            }
            let d = leaves(t.node_iterator(&[]));
            let root = t.commit(None);
            (root, d)
        } else {
            let mut t = Trie::new(Hash::ZERO, db.clone()).unwrap();
            for i in 0..n {
                let (k, v) = item(seed, i);
                t.update(&k, &v);
            }
            let d = leaves(t.node_iterator(&[]));
            let root = t.commit(None);
            (root, d)
        };
        db.commit(root, false, None).unwrap();
        assert_eq!(hex::encode(root.0), go_root, "root differs from Go (seed {seed} n {n} secure {secure})");
        assert_eq!(digest.1, go_digest);
        drop(db);
        kv.close().unwrap();

        // Go opens the Rust-written LevelDB directory and iterates the same leaves
        let read = go(&["read", dir.to_str().unwrap(), go_root]);
        assert_eq!(read, format!("{} {}", digest.0, digest.1), "seed {seed} n {n} secure {secure}");
        if secure {
            for i in (0..n).step_by(97) {
                let (k, _) = item(seed, i);
                let h = hex::encode(keccak256(&k).0);
                assert_eq!(go(&["preimage", dir.to_str().unwrap(), &h]), hex::encode(&k), "Go reads the preimage of item {i}");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
