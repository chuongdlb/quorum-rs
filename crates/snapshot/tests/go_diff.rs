//! Differential and on-disk interop tests against the Go snapshot, pruner and holiman bloom
//! filter code (`tests/oracle`, linking the GoQuorum source tree).
//!
//! - bloom filter files and pruner state bloom files, both directions;
//! - a leveldb directory built by Go (trie, generated snapshot, diff layers, journal) read by
//!   Rust, and a Rust built one read by Go, both after a clean shutdown with diff layers
//!   journalled; plus Rust writing on top of a Go built database;
//! - random layer stacks (update / cap / journal+reload) run by both and compared layer by layer;
//! - Rust regenerating a snapshot from a Go made state trie.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use quorum_common::{Hash, EMPTY_CODE_HASH, EMPTY_ROOT_HASH, U256};
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::rawdb;
use quorum_ethdb::{Closer, Database, KeyValueStore};
use quorum_snapshot::pruner::StateBloom;
use quorum_snapshot::{slim_account_rlp, Account, BloomFilter, KvAdapter, Tree};
use quorum_trie::{Database as TrieDatabase, SecureTrie};
use sha2::{Digest, Sha256};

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

fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("snapshot-go-oracle");
        let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
        let st = Command::new("go")
            .args(["build", "-o"])
            .arg(&out)
            .arg(".")
            .current_dir(&src)
            .env("PATH", path)
            .env("GOPATH", GOPATH)
            .env("GOCACHE", gocache_dir())
            .env("GOFLAGS", "-mod=mod")
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

fn oracle(args: &[&str]) -> Vec<String> {
    let out = Command::new(oracle_bin())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("running the oracle");
    assert!(
        out.status.success(),
        "oracle {:?} failed: {}",
        args.iter().take(2).collect::<Vec<_>>(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().lines().map(|l| l.to_string()).collect()
}

fn tempdir(prefix: &str) -> PathBuf {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    let p = std::env::temp_dir().join(format!("{prefix}-{}", hex::encode(b)));
    std::fs::create_dir_all(&p).unwrap();
    p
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

fn rand_hash(s: &mut u64) -> Hash {
    Hash::from_slice(&bytes_of(s, 32))
}

// ---------------------------------------------------------------------------------------------
// Bloom filters

fn bits_of(f: &BloomFilter, probes: &[u64]) -> String {
    probes.iter().map(|p| if f.contains_hash(*p) { '1' } else { '0' }).collect()
}

fn csv(v: &[u64]) -> String {
    v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")
}

fn probe_set(seed: u64, n: usize) -> Vec<u64> {
    let mut s = seed;
    (0..n).map(|_| splitmix(&mut s)).collect()
}

#[test]
fn bloom_go_written_file_read_by_rust() {
    let dir = tempdir("bloom-g2r");
    for (case, (m, k, n_keys)) in [(1000u64, 4u64, 60usize), (8 * 1024, 4, 500), (200, 3, 150), (1 << 16, 5, 3000)].into_iter().enumerate() {
        let keys = probe_set(7 + case as u64, n_keys);
        // Probes: the inserted keys and as many foreign ones (including false positives for the
        // small filters, which only match if the hashing and the keys are identical).
        let mut probes = keys.clone();
        probes.extend(probe_set(1000 + case as u64, 2000));
        let file = dir.join(format!("go-{case}.gz"));
        let out = oracle(&["bloom-write", file.to_str().unwrap(), &m.to_string(), &k.to_string(), &csv(&keys), &csv(&probes)]);
        let f = BloomFilter::read_file(&file).expect("reading the Go bloom file");
        assert_eq!(out[0], format!("{} {} {} {}", f.m(), f.k(), f.n(), bits_of(&f, &probes)), "case {case}");
        assert!(keys.iter().all(|k| f.contains_hash(*k)), "case {case}: inserted keys must be present");
        // The binary form Go wrote is byte-identical to Rust's re-encoding of the parsed filter
        let go_bin = oracle(&["bloom-bin", file.to_str().unwrap(), "-"]);
        assert_eq!(go_bin[0], hex::encode(f.marshal_binary()), "case {case}: binary form");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bloom_rust_written_file_read_by_go() {
    let dir = tempdir("bloom-r2g");
    for (case, (m, k, n_keys)) in [(1000u64, 4u64, 60usize), (8 * 1024, 4, 500), (200, 3, 150), (1 << 16, 5, 3000)].into_iter().enumerate() {
        let keys = probe_set(77 + case as u64, n_keys);
        let mut probes = keys.clone();
        probes.extend(probe_set(5000 + case as u64, 2000));
        let mut f = BloomFilter::new(m, k).unwrap();
        for key in &keys {
            f.add_hash(*key);
        }
        let file = dir.join(format!("rs-{case}.gz"));
        f.write_file(&file).unwrap();
        let out = oracle(&["bloom-read", file.to_str().unwrap(), &csv(&probes)]);
        assert_eq!(out[0], format!("{} {} {} {}", f.m(), f.k(), f.n(), bits_of(&f, &probes)), "case {case}");
        // And the exact bytes: Go decodes our file and its binary form is ours
        let go_bin = oracle(&["bloom-bin", file.to_str().unwrap(), "-"]);
        assert_eq!(go_bin[0], hex::encode(f.marshal_binary()), "case {case}: binary form");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn hex_keys(seed: u64, n: usize) -> Vec<Vec<u8>> {
    let mut s = seed;
    (0..n).map(|_| bytes_of(&mut s, 32)).collect()
}

#[test]
fn state_bloom_both_directions() {
    use quorum_ethdb::KeyValueWriter;
    let dir = tempdir("statebloom");
    let keys = hex_keys(3, 400);
    let foreign = hex_keys(9, 400);
    let mut probes: Vec<Vec<u8>> = keys.clone();
    probes.extend(foreign);
    let probes_csv = probes.iter().map(hex::encode).collect::<Vec<_>>().join(",");

    // Rust writes the file (Commit: temp file, fsync, rename), Go reads it with the pruner code
    let sb = StateBloom::new_with_size(1).unwrap();
    for k in &keys {
        sb.put(k, &[]).unwrap();
    }
    let file = dir.join("statebloom.0xabc.bf.gz");
    let tmp = dir.join("statebloom.0xabc.bf.gz.tmp");
    sb.commit(&file, &tmp).unwrap();
    assert!(!tmp.exists(), "the temporary file is renamed away");
    let rs_bits: String = probes.iter().map(|k| if sb.contain(k).unwrap() { '1' } else { '0' }).collect();
    let go = oracle(&["state-read", file.to_str().unwrap(), &probes_csv]);
    assert_eq!(go[0], rs_bits);
    assert!(go[0][..400].chars().all(|c| c == '1'));

    // Go writes the file, Rust reads it
    let gofile = dir.join("go.bf.gz");
    let keys_csv = keys.iter().map(hex::encode).collect::<Vec<_>>().join(",");
    oracle(&["state-write", gofile.to_str().unwrap(), "1", &keys_csv]);
    let from_go = StateBloom::from_disk(&gofile).unwrap();
    let go_bits = oracle(&["state-read", gofile.to_str().unwrap(), &probes_csv]);
    let rs_bits: String = probes.iter().map(|k| if from_go.contain(k).unwrap() { '1' } else { '0' }).collect();
    assert_eq!(go_bits[0], rs_bits);
    assert!(rs_bits[..400].chars().all(|c| c == '1'));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------------------------
// Journal and database interop

fn open_ldb(dir: &Path) -> (Arc<dyn Database>, Arc<dyn KeyValueStore>) {
    let ldb = LevelDb::new(dir, 16, 16, "", false).expect("opening leveldb");
    let db = rawdb::new_database(Arc::new(ldb));
    let kv: Arc<dyn KeyValueStore> = Arc::new(KvAdapter(db.clone()));
    (db, kv)
}

fn digest_layer(tree: &Tree, root: &Hash) -> Result<(usize, usize, String), String> {
    let mut h = Sha256::new();
    let dump = std::env::var("SNAP_DUMP").is_ok();
    let mut put = |k: &Hash, v: &[u8]| {
        if dump {
            eprintln!("  {} {}", hex::encode(k.0), hex::encode(v));
        }
        h.update(k.0);
        h.update((v.len() as u32).to_be_bytes());
        h.update(v);
    };
    let (mut accounts, mut slots) = (0, 0);
    let mut it = tree.account_iterator(root, &Hash::ZERO).map_err(|e| e.to_string())?;
    while it.next() {
        let hash = it.hash();
        put(&hash, &it.account().unwrap_or_default());
        accounts += 1;
        let mut sit = tree.storage_iterator(root, &hash, &Hash::ZERO).map_err(|e| e.to_string())?;
        while sit.next() {
            put(&sit.hash(), &sit.slot().unwrap_or_default());
            slots += 1;
        }
        if let Some(e) = sit.error() {
            return Err(e.to_string());
        }
        sit.release();
    }
    if let Some(e) = it.error() {
        return Err(e.to_string());
    }
    it.release();
    drop(put);
    Ok((accounts, slots, hex::encode(h.finalize())))
}

fn manifest(tree: &Tree, roots: &[Hash]) -> Vec<String> {
    roots
        .iter()
        .map(|root| {
            if tree.snapshot(root).is_none() {
                return format!("layer {} none", hex::encode(root.0));
            }
            match digest_layer(tree, root) {
                Ok((a, s, d)) => format!("layer {} accounts={a} slots={s} digest={d}", hex::encode(root.0)),
                Err(e) => format!("layer {} error {e}", hex::encode(root.0)),
            }
        })
        .collect()
}

fn parse_manifest(lines: &[String]) -> (Hash, Vec<Hash>, Vec<String>) {
    let head = Hash::from_slice(&hex::decode(lines[0].strip_prefix("head ").unwrap()).unwrap());
    let roots = lines[1]
        .strip_prefix("roots ")
        .unwrap()
        .split(',')
        .map(|r| Hash::from_slice(&hex::decode(r).unwrap()))
        .collect();
    (head, roots, lines[2..].to_vec())
}

fn load_tree(kv: &Arc<dyn KeyValueStore>, head: Hash) -> Tree {
    let triedb = TrieDatabase::new(kv.clone());
    Tree::new(kv.clone(), triedb, 16, head, false, false, false).expect("loading the journalled snapshot")
}

fn full_account(nonce: u64, balance: u64, root: &Hash) -> Vec<u8> {
    let a = Account { nonce, balance: U256::from(balance), root: root.0.to_vec(), code_hash: EMPTY_CODE_HASH.0.to_vec() };
    quorum_rlp::encode(&a)
}

fn slim(s: &mut u64) -> Vec<u8> {
    let root = if splitmix(s) % 3 == 0 { rand_hash(s) } else { EMPTY_ROOT_HASH };
    let balance = U256::from(splitmix(s) >> 20);
    slim_account_rlp(splitmix(s) >> 40, balance, &root, &EMPTY_CODE_HASH.0)
}

/// The same scenario shape as the Go `build` command (different generator): a state of accounts
/// (a third with storage) in the trie database, the snapshot generated from it, diff layers on
/// top, `cap`, journal.
fn rust_build(kv: &Arc<dyn KeyValueStore>, seed: u64, naccts: usize, nlayers: usize, capto: usize) -> (Hash, Vec<Hash>, Tree) {
    let triedb = TrieDatabase::new(kv.clone());
    let mut s = seed * 0x1234567 + 1;
    let mut acc_trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    let mut known: Vec<Hash> = Vec::new();
    for _ in 0..naccts {
        let key = bytes_of(&mut s, 32);
        let mut root = EMPTY_ROOT_HASH;
        if splitmix(&mut s) % 3 == 0 {
            let mut st = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
            for _ in 0..1 + (splitmix(&mut s) % 6) {
                let k = bytes_of(&mut s, 32);
                let n = 1 + (splitmix(&mut s) % 32) as usize;
                let v = bytes_of(&mut s, n);
                st.update(&k, &v);
            }
            root = st.commit(None);
        }
        let nonce = splitmix(&mut s) >> 40;
        let balance = splitmix(&mut s) >> 20;
        acc_trie.update(&key, &full_account(nonce, balance, &root));
        known.push(quorum_common::keccak256(&key));
    }
    let base = acc_trie.commit(None);
    triedb.commit(base, false, None).unwrap();

    let tree = Tree::new(kv.clone(), triedb, 16, base, false, true, false).unwrap();
    let mut roots = vec![base];
    let mut parent = base;
    stack_layers(&tree, &mut s, &mut known, &mut roots, &mut parent, nlayers);
    if nlayers > 0 {
        tree.cap(&parent, capto).unwrap();
    }
    tree.journal(&parent).unwrap();
    (parent, roots, tree)
}

fn stack_layers(tree: &Tree, s: &mut u64, known: &mut Vec<Hash>, roots: &mut Vec<Hash>, parent: &mut Hash, nlayers: usize) {
    for _ in 0..nlayers {
        let root = rand_hash(s);
        let mut destructs = std::collections::HashSet::new();
        let mut accounts: HashMap<Hash, Vec<u8>> = HashMap::new();
        let mut storage: HashMap<Hash, HashMap<Hash, Vec<u8>>> = HashMap::new();
        for _ in 0..1 + (splitmix(s) % 6) {
            let target = known[(splitmix(s) % known.len() as u64) as usize];
            match splitmix(s) % 4 {
                0 => {
                    destructs.insert(target);
                    if splitmix(s) % 2 == 0 {
                        accounts.insert(target, slim(s));
                    }
                }
                1 => {
                    accounts.insert(target, slim(s));
                    let mut st = HashMap::new();
                    for _ in 0..1 + (splitmix(s) % 4) {
                        let v = if splitmix(s) % 4 != 0 {
                            let n = 1 + (splitmix(s) % 32) as usize;
                            bytes_of(s, n)
                        } else {
                            Vec::new()
                        };
                        st.insert(rand_hash(s), v);
                    }
                    storage.insert(target, st);
                }
                _ => {
                    let nh = rand_hash(s);
                    accounts.insert(nh, slim(s));
                    known.push(nh);
                }
            }
        }
        tree.update(root, *parent, destructs, accounts, storage).unwrap();
        roots.push(root);
        *parent = root;
    }
}

#[test]
fn journal_go_to_rust() {
    // layers kept by the cap: 128 (everything stays a diff layer), 2, 1, 0 (all flattened to disk)
    for (seed, naccts, nlayers, capto) in [(1u64, 30usize, 6usize, 128usize), (2, 40, 8, 2), (3, 25, 5, 1), (4, 25, 5, 0), (5, 60, 12, 4)] {
        let dir = tempdir("journal-g2r");
        let out = oracle(&["build", dir.to_str().unwrap(), &seed.to_string(), &naccts.to_string(), &nlayers.to_string(), &capto.to_string()]);
        let (head, roots, go_manifest) = parse_manifest(&out);

        let (db, kv) = open_ldb(&dir);
        let tree = load_tree(&kv, head);
        let rs_manifest = manifest(&tree, &roots);
        assert_eq!(rs_manifest, go_manifest, "seed {seed}: Rust read of the Go journal differs");
        assert!(go_manifest.iter().any(|l| l.contains("accounts=")), "seed {seed}: no live layer to compare");
        drop(tree);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn journal_rust_to_go() {
    for (seed, naccts, nlayers, capto) in [(1u64, 30usize, 6usize, 128usize), (2, 40, 8, 2), (3, 25, 5, 1), (4, 25, 5, 0), (5, 60, 12, 4)] {
        let dir = tempdir("journal-r2g");
        let (db, kv) = open_ldb(&dir);
        let (head, roots, tree) = rust_build(&kv, seed, naccts, nlayers, capto);
        let rs_manifest = manifest(&tree, &roots);
        drop(tree);
        db.close().unwrap();

        let roots_csv = roots.iter().map(|r| hex::encode(r.0)).collect::<Vec<_>>().join(",");
        let go_manifest = oracle(&["verify", dir.to_str().unwrap(), &hex::encode(head.0), &roots_csv]);
        assert_eq!(go_manifest, rs_manifest, "seed {seed}: Go read of the Rust journal differs");
        assert!(rs_manifest.iter().any(|l| l.contains("accounts=")), "seed {seed}: no live layer to compare");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn rust_writes_on_top_of_go_database() {
    // Go builds the database, Rust loads it, stacks more layers, flattens some of them into the
    // disk layer (writing snapshot entries into the Go made leveldb), journals; Go reads it all.
    let dir = tempdir("journal-rw");
    let out = oracle(&["build", dir.to_str().unwrap(), "11", "50", "8", "3"]);
    let (head, mut roots, _) = parse_manifest(&out);

    let (db, kv) = open_ldb(&dir);
    let tree = load_tree(&kv, head);
    // Known accounts: iterate the head layer
    let mut known = Vec::new();
    let mut it = tree.account_iterator(&head, &Hash::ZERO).unwrap();
    while it.next() {
        known.push(it.hash());
    }
    it.release();
    let mut s = 4242u64;
    let mut parent = head;
    stack_layers(&tree, &mut s, &mut known, &mut roots, &mut parent, 6);
    tree.cap(&parent, 1).unwrap(); // pushes layers into the disk layer
    tree.journal(&parent).unwrap();
    let rs_manifest = manifest(&tree, &roots);
    drop(tree);
    db.close().unwrap();

    let roots_csv = roots.iter().map(|r| hex::encode(r.0)).collect::<Vec<_>>().join(",");
    let go_manifest = oracle(&["verify", dir.to_str().unwrap(), &hex::encode(parent.0), &roots_csv]);
    assert_eq!(go_manifest, rs_manifest);
    assert!(rs_manifest.iter().filter(|l| l.contains("accounts=")).count() >= 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rust_regenerates_snapshot_from_go_trie() {
    // Go makes the trie (and its own generated snapshot); delete the snapshot metadata and let the
    // Rust generator rebuild the flat state from the Go written trie nodes.
    let dir = tempdir("regen");
    let out = oracle(&["build", dir.to_str().unwrap(), "21", "80", "0", "0"]);
    let (head, roots, go_manifest) = parse_manifest(&out);
    assert_eq!(roots, vec![head]);

    let (db, kv) = open_ldb(&dir);
    // Wipe the flat state and its markers as if the snapshot never existed
    let pending = {
        let batch = kv.new_batch();
        rawdb::delete_snapshot_root(&*batch);
        rawdb::delete_snapshot_journal(&*batch);
        rawdb::delete_snapshot_generator(&*batch);
        batch.write().unwrap();
        // The flat entries themselves are rewritten by the generator (stale ones are removed)
        let mut it = kv.new_iterator(rawdb::SNAPSHOT_ACCOUNT_PREFIX, &[]);
        let mut n = 0;
        while it.next() {
            n += 1;
        }
        it.release();
        assert!(n > 0, "the Go snapshot has flat accounts");
        batch
    };
    drop(pending);
    let triedb = TrieDatabase::new(kv.clone());
    let tree = Tree::new(kv.clone(), triedb, 16, head, false, true, false).expect("regenerate");
    let rs_manifest = manifest(&tree, &roots);
    assert_eq!(rs_manifest, go_manifest, "regenerated snapshot differs from the one Go generated");
    tree.journal(&head).unwrap();
    drop(tree);
    db.close().unwrap();
    // And Go reads what Rust generated
    let roots_csv = hex::encode(head.0);
    let again = oracle(&["verify", dir.to_str().unwrap(), &hex::encode(head.0), &roots_csv]);
    assert_eq!(again, go_manifest);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------------------------
// Random layer stacks

struct Script {
    lines: Vec<String>,
    trace: Vec<String>,
}

fn csv_hashes(v: &[Hash]) -> String {
    if v.is_empty() {
        "-".into()
    } else {
        v.iter().map(|h| hex::encode(h.0)).collect::<Vec<_>>().join(",")
    }
}

fn norm_trace(line: &str) -> String {
    // The error texts of both sides differ, only the verdict is compared
    match line.find(" error ") {
        Some(i) => line[..i + 6].to_string(),
        None => line.to_string(),
    }
}

/// Builds a random script and runs it on a Rust tree at the same time: the Rust tree decides which
/// parents are valid (and records what the operations answered), Go replays the same script.
fn random_script(seed: u64, ops: usize) -> Script {
    let mut s = seed.wrapping_mul(0x9e3779b97f4a7c15) | 1;
    let db = Arc::new(MemoryDb::new());
    let kv: Arc<dyn KeyValueStore> = db.clone();
    let triedb = TrieDatabase::new(kv.clone());
    let mut tree = Tree::new(kv.clone(), triedb.clone(), 1, EMPTY_ROOT_HASH, false, true, false).unwrap();

    let accts: Vec<Hash> = (0..24).map(|_| rand_hash(&mut s)).collect();
    let slots: Vec<Hash> = (0..6).map(|_| rand_hash(&mut s)).collect();
    let mut all_roots = vec![EMPTY_ROOT_HASH];
    let mut sc = Script { lines: Vec::new(), trace: Vec::new() };

    let live = |tree: &Tree, roots: &[Hash]| -> Vec<Hash> { roots.iter().filter(|r| tree.snapshot(r).is_some()).copied().collect() };

    for _ in 0..ops {
        let live_roots = live(&tree, &all_roots);
        let kind = splitmix(&mut s) % 100;
        if kind < 62 {
            // update
            let parent = if splitmix(&mut s) % 40 == 0 {
                rand_hash(&mut s) // unknown parent
            } else {
                live_roots[(splitmix(&mut s) % live_roots.len() as u64) as usize]
            };
            let root = if splitmix(&mut s) % 50 == 0 { parent } else { rand_hash(&mut s) }; // a cycle
            let mut destructs = Vec::new();
            let mut accounts: Vec<(Hash, Vec<u8>)> = Vec::new();
            let mut storage: Vec<(Hash, Hash, Vec<u8>)> = Vec::new();
            for _ in 0..splitmix(&mut s) % 5 {
                let a = accts[(splitmix(&mut s) % accts.len() as u64) as usize];
                // (Go panics on nil account blobs: a deleted account is only ever a destruct)
                match splitmix(&mut s) % 5 {
                    0 => destructs.push(a),
                    _ => {
                        accounts.push((a, slim(&mut s)));
                        for _ in 0..splitmix(&mut s) % 4 {
                            let sl = slots[(splitmix(&mut s) % slots.len() as u64) as usize];
                            let n = 1 + (splitmix(&mut s) % 32) as usize;
                            let v = if splitmix(&mut s) % 4 == 0 { Vec::new() } else { bytes_of(&mut s, n) };
                            storage.push((a, sl, v));
                        }
                    }
                }
            }
            // The maps dedupe: build them the way the script is parsed (last write wins)
            let mut dset = std::collections::HashSet::new();
            let mut dlist = Vec::new();
            for d in destructs {
                if dset.insert(d) {
                    dlist.push(d);
                }
            }
            let mut amap: HashMap<Hash, Vec<u8>> = HashMap::new();
            let mut alist: Vec<(Hash, Vec<u8>)> = Vec::new();
            for (a, v) in accounts {
                if amap.insert(a, v.clone()).is_some() {
                    alist.retain(|(x, _)| *x != a);
                }
                alist.push((a, v));
            }
            let mut smap: HashMap<Hash, HashMap<Hash, Vec<u8>>> = HashMap::new();
            let mut slist: Vec<(Hash, Hash, Vec<u8>)> = Vec::new();
            for (a, sl, v) in storage {
                if smap.entry(a).or_default().insert(sl, v.clone()).is_some() {
                    slist.retain(|(x, y, _)| !(*x == a && *y == sl));
                }
                slist.push((a, sl, v));
            }
            let accounts_csv = if alist.is_empty() { "-".to_string() } else { alist.iter().map(|(a, v)| format!("{}={}", hex::encode(a.0), hex::encode(v))).collect::<Vec<_>>().join(",") };
            let storage_csv = if slist.is_empty() { "-".to_string() } else { slist.iter().map(|(a, sl, v)| format!("{}:{}={}", hex::encode(a.0), hex::encode(sl.0), hex::encode(v))).collect::<Vec<_>>().join(",") };
            sc.lines.push(format!("u {} {} {} {} {}", hex::encode(root.0), hex::encode(parent.0), csv_hashes(&dlist), accounts_csv, storage_csv));
            let res = tree.update(root, parent, dset, amap, smap);
            sc.trace.push(format!("u {}", if res.is_ok() { "ok" } else { "err" }));
            if res.is_ok() {
                all_roots.push(root);
            }
        } else if kind < 78 {
            // cap
            let root = live_roots[(splitmix(&mut s) % live_roots.len() as u64) as usize];
            let layers = (splitmix(&mut s) % 5) as usize;
            let res = tree.cap(&root, layers);
            sc.lines.push(format!("c {} {layers}", hex::encode(root.0)));
            sc.trace.push(format!("c {}", if res.is_ok() { "ok" } else { "err" }));
        } else if kind < 84 {
            // journal and reload
            let root = live_roots[(splitmix(&mut s) % live_roots.len() as u64) as usize];
            sc.lines.push(format!("r {}", hex::encode(root.0)));
            let res = tree.journal(&root).and_then(|_| Tree::new(kv.clone(), triedb.clone(), 1, root, false, false, false));
            match res {
                Ok(t) => {
                    tree = t;
                    sc.trace.push("r ok".into());
                }
                Err(_) => sc.trace.push("r err".into()),
            }
        } else {
            // dump a few layers
            let mut pick: Vec<Hash> = Vec::new();
            for _ in 0..1 + splitmix(&mut s) % 4 {
                pick.push(all_roots[(splitmix(&mut s) % all_roots.len() as u64) as usize]);
            }
            sc.lines.push(format!("d {}", csv_hashes(&pick)));
            sc.trace.extend(manifest(&tree, &pick));
        }
    }
    // Finally every layer ever created
    sc.lines.push(format!("d {}", csv_hashes(&all_roots)));
    sc.trace.extend(manifest(&tree, &all_roots));
    sc
}

#[test]
fn random_layer_stacks_match_go() {
    let dir = tempdir("stacks");
    let mut compared_layers = 0;
    for seed in 1..=40u64 {
        let sc = random_script(seed, 60);
        let file = dir.join(format!("script-{seed}.txt"));
        std::fs::write(&file, sc.lines.join("\n") + "\n").unwrap();
        let go: Vec<String> = oracle(&["stack", file.to_str().unwrap()]).iter().map(|l| norm_trace(l)).collect();
        let rs: Vec<String> = sc.trace.iter().map(|l| norm_trace(l)).collect();
        if go != rs {
            let first = go.iter().zip(rs.iter()).position(|(a, b)| a != b).unwrap_or(go.len().min(rs.len()));
            panic!(
                "seed {seed}: traces differ at line {first}\n go: {:?}\n rs: {:?}\n (script {})",
                go.get(first),
                rs.get(first),
                file.display()
            );
        }
        compared_layers += rs.iter().filter(|l| l.contains("accounts=")).count();
    }
    assert!(compared_layers > 500, "only {compared_layers} layer digests were compared");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------------------------
// Real Go data directories (acceptance archives, PORTING rules 10 and 11)

const ARCHIVE_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs";

fn compat_dir() -> PathBuf {
    let rel = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/compat");
    if rel.exists() {
        rel
    } else {
        PathBuf::from("/Users/henry/source/quorum-rs/acceptance/compat")
    }
}

/// Rule 11: oracle and datadir tests run by default; only `QUORUM_NO_GO_ORACLE=1` skips them.
fn oracle_disabled(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1");
        return true;
    }
    false
}

/// Unpacks an acceptance archive (sha256 checked against `ARCHIVES.sha256`) into a fresh
/// directory and returns `<dir>/<id>/data/geth/chaindata`.
fn unpack_chaindata(id: &str) -> (PathBuf, PathBuf) {
    let tarball = Path::new(ARCHIVE_DIR).join(format!("{id}.tar.gz"));
    assert!(tarball.exists(), "Go datadir archive {tarball:?} is missing");
    let sums = std::fs::read_to_string(compat_dir().join("ARCHIVES.sha256")).unwrap();
    let want = sums
        .lines()
        .find(|l| l.ends_with(&format!("{id}.tar.gz")))
        .and_then(|l| l.split_whitespace().next())
        .expect("archive listed in ARCHIVES.sha256");
    let out = Command::new("shasum").args(["-a", "256"]).arg(&tarball).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with(want), "sha256 of {tarball:?} differs from ARCHIVES.sha256");
    let work = tempdir(&format!("datadir-{id}"));
    let st = Command::new("tar").arg("xzf").arg(&tarball).arg("-C").arg(&work).status().unwrap();
    assert!(st.success(), "unpacking {tarball:?}");
    let chaindata = work.join(id).join("data").join("geth").join("chaindata");
    assert!(chaindata.exists(), "{chaindata:?}");
    (work, chaindata)
}

fn copy_dir(from: &Path, to: &Path) {
    let st = Command::new("cp").arg("-R").arg(from).arg(to).status().unwrap();
    assert!(st.success());
}

/// Like `oracle` but returns the failure instead of asserting.
fn try_oracle(args: &[&str]) -> Result<Vec<String>, String> {
    let out = Command::new(oracle_bin()).args(args).stdin(Stdio::null()).output().expect("running the oracle");
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    Ok(String::from_utf8(out.stdout).unwrap().lines().map(|l| l.to_string()).collect())
}

/// Every account of the state trie at `root` equals the snapshot's account (after slim->full
/// conversion), and so does every storage trie, leaf for leaf. Returns (accounts, slots).
fn compare_with_trie(tree: &Tree, triedb: &Arc<TrieDatabase>, root: &Hash) -> (usize, usize) {
    let mut trie = SecureTrie::new(*root, triedb.clone()).expect("state trie root present");
    let mut tit = quorum_trie::Iterator::new(trie.node_iterator(&[]));
    let mut sit = tree.account_iterator(root, &Hash::ZERO).unwrap();
    let (mut accounts, mut slots) = (0, 0);
    loop {
        let t = tit.next();
        let s = sit.next();
        assert_eq!(t, s, "account count differs between trie and snapshot at {accounts}");
        if !t {
            break;
        }
        assert_eq!(tit.key, sit.hash().0.to_vec(), "account hash {accounts}");
        let full = quorum_snapshot::full_account_rlp(&sit.account().unwrap()).unwrap();
        assert_eq!(tit.value, full, "account {} differs", hex::encode(&tit.key));
        accounts += 1;
        let acct: Account = quorum_rlp::decode(&full).unwrap();
        let sroot = Hash::from_slice(&acct.root);
        if sroot != EMPTY_ROOT_HASH {
            let mut st = SecureTrie::new(sroot, triedb.clone()).expect("storage trie present");
            let mut stit = quorum_trie::Iterator::new(st.node_iterator(&[]));
            let mut ssit = tree.storage_iterator(root, &sit.hash(), &Hash::ZERO).unwrap();
            loop {
                let a = stit.next();
                let b = ssit.next();
                assert_eq!(a, b, "slot count differs for account {}", hex::encode(&tit.key));
                if !a {
                    break;
                }
                assert_eq!(stit.key, ssit.hash().0.to_vec());
                assert_eq!(stit.value, ssit.slot().unwrap(), "slot differs");
                slots += 1;
            }
            ssit.release();
        } else {
            let mut ssit = tree.storage_iterator(root, &sit.hash(), &Hash::ZERO).unwrap();
            assert!(!ssit.next(), "snapshot has storage for an account with an empty root");
            ssit.release();
        }
    }
    sit.release();
    (accounts, slots)
}

/// The elements of an RLP list value, as raw encodings.
fn list_elems(list: &[u8]) -> Vec<Vec<u8>> {
    let (mut content, rest) = quorum_rlp::split_list(list).expect("list");
    assert!(rest.is_empty());
    let mut out = Vec::new();
    while !content.is_empty() {
        let (_, _, r) = quorum_rlp::split(content).expect("element");
        out.push(content[..content.len() - r.len()].to_vec());
        content = r;
    }
    out
}

/// A snapshot journal with the order Go's map iteration gave the destructs, accounts and
/// storage entries removed (Go encodes them in random order, so the bytes of two journals of the
/// same layers legitimately differ): per layer, the three lists sorted, storage slots sorted by key.
fn canonical_journal(j: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = j;
    let mut values = Vec::new();
    while !rest.is_empty() {
        let (_, _, r) = quorum_rlp::split(rest).expect("value");
        values.push(rest[..rest.len() - r.len()].to_vec());
        rest = r;
    }
    out.extend(values.iter().take(2).cloned()); // version, disk root
    for layer in values[2..].chunks(4) {
        assert_eq!(layer.len(), 4, "journal layer");
        out.push(layer[0].clone()); // root
        for (i, list) in layer[1..].iter().enumerate() {
            let mut elems = list_elems(list);
            if i == 2 {
                // storage: [hash, [keys], [vals]] with the slots sorted by key
                elems = elems
                    .iter()
                    .map(|e| {
                        let parts = list_elems(e);
                        let keys = list_elems(&parts[1]);
                        let vals = list_elems(&parts[2]);
                        let mut pairs: Vec<_> = keys.into_iter().zip(vals).collect();
                        pairs.sort();
                        let ks: Vec<u8> = pairs.iter().flat_map(|p| p.0.clone()).collect();
                        let vs: Vec<u8> = pairs.iter().flat_map(|p| p.1.clone()).collect();
                        let mut c = parts[0].clone();
                        c.extend(ks);
                        c.extend(vs);
                        c
                    })
                    .collect();
            }
            elems.sort();
            out.push(elems.concat());
        }
    }
    out
}

/// One Go datadir: load Go's snapshot (disk layer + journal) in Rust, compare it with the state
/// trie leaf for leaf and with Go's own reading of it, journal it again from Rust and let Go read
/// that. Returns a one line summary.
fn check_go_snapshot(id: &str) -> String {
    let (work, chaindata) = unpack_chaindata(id);
    let go_copy = work.join("go-copy");
    copy_dir(&chaindata, &go_copy);
    let rs_copy = work.join("rust-copy");
    copy_dir(&chaindata, &rs_copy);

    let (db, kv) = open_ldb(&rs_copy);
    let head_hash = rawdb::read_head_block_hash(&*kv);
    let head_num = rawdb::read_header_number(&*kv, &head_hash).expect("head header number");
    let head = rawdb::read_header(&*db, &head_hash, head_num).expect("head header");
    let head_root = head.root;
    let disk_root = rawdb::read_snapshot_root(&*kv);
    let go_journal = rawdb::read_snapshot_journal(&*kv);
    let mut summary = format!(
        "{id}: head #{head_num} root {} snapshot-root {} journal {} bytes",
        &hex::encode(head_root.0)[..8],
        &hex::encode(disk_root.0)[..8],
        go_journal.len()
    );
    assert!(disk_root != Hash::ZERO, "{id}: no snapshot root in the Go database");

    // The root Go itself would load with: the head block's state root when its journal reached
    // it, the disk layer root when the journal is gone (kill -9: Go rewinds to the disk layer).
    let mut loaded_any = false;
    for (label, root) in [("head", head_root), ("disk", disk_root)] {
        let go_roots = hex::encode(root.0);
        let go = try_oracle(&["verify", go_copy.to_str().unwrap(), &go_roots, &go_roots]);
        let triedb = TrieDatabase::new(kv.clone());
        let rs = Tree::new(kv.clone(), triedb.clone(), 16, root, false, false, false);
        match (&go, &rs) {
            (Ok(_), Ok(_)) | (Err(_), Err(_)) => {}
            _ => panic!("{id}: loading at the {label} root: Go {:?} vs Rust {:?}", go.as_ref().map(|_| "ok"), rs.as_ref().map(|_| "ok").map_err(|e| e.to_string())),
        }
        let Ok(tree) = rs else {
            summary += &format!(
                "; {label} root: both refuse to load (Go: {})",
                go.as_ref().err().map(|e| e.lines().last().unwrap_or("").to_string()).unwrap_or_default()
            );
            eprintln!("{summary}");
            continue;
        };
        loaded_any = true;
        let go = go.unwrap();
        let rs_manifest = manifest(&tree, &[root]);
        assert_eq!(rs_manifest, go, "{id}: Rust layer manifest differs from Go's at the {label} root");
        // Leaf for leaf against the trie at the layer root
        let (accounts, slots) = compare_with_trie(&tree, &triedb, &root);
        tree.verify(&root).unwrap_or_else(|e| panic!("{id}: snapshot verify at {label} root: {e}"));
        summary += &format!("; {label} root: {accounts} accounts/{slots} slots equal the trie and Go's manifest");

        // Rust journals what it loaded; the bytes must equal what Go wrote when the root is the
        // journalled head, and Go must read Rust's database back to the same manifest.
        let before = rawdb::read_snapshot_journal(&*kv);
        tree.journal(&root).unwrap();
        let after = rawdb::read_snapshot_journal(&*kv);
        if label == "head" && !before.is_empty() {
            let first_diff = before.iter().zip(after.iter()).position(|(a, b)| a != b);
            eprintln!("{id}: journal lengths go={} rust={} first differing byte {:?}", before.len(), after.len(), first_diff);
            assert_eq!(before.len(), after.len(), "{id}: journal length");
            assert_eq!(
                canonical_journal(&after),
                canonical_journal(&before),
                "{id}: journal re-written by Rust differs from Go's journal"
            );
            let layers = (canonical_journal(&before).len() - 2) / 4;
            summary += &format!(
                "; Rust journal ({layers} diff layers) equals Go's (byte-identical: {})",
                if after == before { "yes" } else { "only after ordering Go's map iteration" }
            );
        }
        drop(tree);
        db.close().unwrap();
        let rs_read_by_go = work.join(format!("rust-journal-{label}"));
        copy_dir(&rs_copy, &rs_read_by_go);
        let again = oracle(&["verify", rs_read_by_go.to_str().unwrap(), &go_roots, &go_roots]);
        assert_eq!(again, go, "{id}: Go's read of the Rust-written journal differs");
        summary += "; Go reads Rust's journal";
        // the database was closed: reopen for the next candidate root
        let (db2, kv2) = open_ldb(&rs_copy);
        let _ = (db2, kv2);
        break;
    }
    assert!(loaded_any, "{id}: neither root loads");
    let _ = std::fs::remove_dir_all(&work);
    summary
}

#[test]
fn go_datadir_snapshots() {
    if oracle_disabled("go_datadir_snapshots") {
        return;
    }
    for id in ["D2-qbft-full-snap", "D7-qbft-archive", "D3-ibft"] {
        eprintln!("{}", check_go_snapshot(id));
    }
}

/// D9b: the Go node was killed (kill -9) with the snapshot on, so no journal for the head was
/// written: the journal in the database is the stale one of the previous clean shutdown. On
/// restart Go finds the head state missing, rewinds below the snapshot disk layer (to block 2,
/// the disk layer root belongs to block 3), persists the recovery number (3 > 2) and calls
/// `snapshot.New(root of block 2, rebuild = true, recovery = true)`, which keeps the journal and
/// the disk layer although the snapshot is ahead of the chain. Rust does the same on a copy; both
/// layer stacks must agree, and Go reads what Rust journals.
fn check_go_rewind(id: &str, want_head: u64, want_disk_block: u64) -> String {
    let (work, chaindata) = unpack_chaindata(id);
    let go_copy = work.join("go-copy");
    copy_dir(&chaindata, &go_copy);
    let rs_copy = work.join("rust-copy");
    copy_dir(&chaindata, &rs_copy);
    let (db, kv) = open_ldb(&rs_copy);

    let disk_root = rawdb::read_snapshot_root(&*kv);
    let head_hash = rawdb::read_head_block_hash(&*kv);
    let head_num = rawdb::read_header_number(&*kv, &head_hash).unwrap();
    let header_at = |n: u64| {
        let h = rawdb::read_canonical_hash(&*db, n);
        rawdb::read_header(&*db, &h, n).unwrap_or_else(|| panic!("{id}: header {n}"))
    };
    let disk_block = (0..=head_num).find(|n| header_at(*n).root == disk_root).expect("block of the disk layer root");
    assert_eq!(disk_block, want_disk_block, "{id}: block of the snapshot disk layer");
    let journal_head = {
        // the head of the stale journal (the last layer's root) is what a clean shutdown left
        let j = rawdb::read_snapshot_journal(&*kv);
        let (_, _, r) = quorum_rlp::split(&j).unwrap();
        let (_, _, r) = quorum_rlp::split(r).unwrap();
        let mut rest = r;
        let mut last_root = None;
        while !rest.is_empty() {
            let (_, content, r2) = quorum_rlp::split(rest).unwrap();
            last_root = Some(Hash::from_slice(content));
            let mut r3 = r2;
            for _ in 0..3 {
                r3 = quorum_rlp::split(r3).unwrap().2;
            }
            rest = r3;
        }
        last_root.expect("journal has diff layers")
    };
    // the chain head Go rewinds to: the state of block `want_head` is in the trie database
    let root = header_at(want_head).root;
    assert!(want_head < disk_block);
    let triedb = TrieDatabase::new(kv.clone());
    assert!(SecureTrie::new(root, triedb.clone()).is_ok(), "{id}: state of the rewound head is on disk");
    let go_roots = hex::encode(root.0);
    let roots_csv = format!("{},{},{}", hex::encode(disk_root.0), hex::encode(journal_head.0), go_roots);

    // Without the recovery flag both refuse the stale journal (head doesn't match snapshot)
    let go_plain = try_oracle(&["verify", go_copy.to_str().unwrap(), &go_roots, &roots_csv]);
    let plain = Tree::new(kv.clone(), triedb.clone(), 16, root, false, false, false);
    assert!(go_plain.is_err() && plain.is_err(), "{id}: both refuse a stale journal without recovery");
    drop(plain);
    // In recovery mode both keep the disk layer and every journalled diff layer
    let go = oracle(&["verify", go_copy.to_str().unwrap(), &go_roots, &roots_csv, "recover"]);
    let tree = Tree::new(kv.clone(), triedb.clone(), 16, root, false, true, true).expect("recovery load");
    let rs = manifest(&tree, &[disk_root, journal_head, root]);
    assert_eq!(rs, go, "{id}: layers in recovery mode differ from Go's");
    assert!(rs[0].contains("accounts=") && rs[1].contains("accounts="), "{id}: disk layer and journal head are live");
    assert!(rs[2].contains(" none"), "the rewound head has no snapshot layer");
    // the disk layer (block 3's state) against the trie, when the trie still has that state
    let mut compared = String::from("disk layer trie state absent: only compared with Go");
    if SecureTrie::new(disk_root, triedb.clone()).is_ok() {
        let (a, s) = compare_with_trie(&tree, &triedb, &disk_root);
        tree.verify(&disk_root).unwrap();
        compared = format!("disk layer {a} accounts/{s} slots equal the trie");
    }
    tree.journal(&journal_head).unwrap();
    drop(tree);
    db.close().unwrap();
    let rs_read_by_go = work.join("rust-journal");
    copy_dir(&rs_copy, &rs_read_by_go);
    let again = oracle(&["verify", rs_read_by_go.to_str().unwrap(), &go_roots, &roots_csv, "recover"]);
    assert_eq!(again, go, "{id}: Go's read of the Rust journal differs");
    let _ = std::fs::remove_dir_all(&work);
    format!(
        "{id}: head #{head_num} state missing, rewound to #{want_head} (disk layer = block {disk_block}); both refuse the stale journal without recovery, both load the same layers with it; {compared}; Go reads Rust's journal"
    )
}

#[test]
fn go_datadir_kill9_rewind() {
    if oracle_disabled("go_datadir_kill9_rewind") {
        return;
    }
    eprintln!("{}", check_go_rewind("D9b-qbft-unclean-snap", 2, 3));
}
