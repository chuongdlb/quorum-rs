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
const GOCACHE: &str = "/Users/henry/source/quorum-rs-toolchain/gocache";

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
            .env("GOCACHE", GOCACHE)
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
