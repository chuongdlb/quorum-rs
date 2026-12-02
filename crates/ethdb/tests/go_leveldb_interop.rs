//! Proves that `quorum_ethdb::leveldb` and Go's `ethdb/leveldb` (goleveldb) read and write
//! each other's on-disk databases: tables with snappy blocks and bloom filters, MANIFEST
//! chains and compactions, alternating Go -> Rust -> Go -> Rust over the same directory.

mod common;
#[allow(unused_imports)]
use common::{blob as _blob};

use std::collections::BTreeMap;
use std::process::Command;

use common::*;
use quorum_common::keccak256;
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::{Batcher, Compacter, KeyValueReader, KeyValueWriter, Iteratee, Closer, Batch};
use tiny_keccak::{Hasher, Keccak};

fn value(prefix: &str, i: usize, size: usize) -> Vec<u8> {
    let seed = keccak256(format!("{prefix}{i}").as_bytes());
    let mut v = Vec::with_capacity(size + 16);
    while v.len() < size {
        v.extend_from_slice(&seed.0[..16]);
    }
    v.truncate(size);
    v
}

fn write_kv(h: &mut Keccak, k: &[u8], v: &[u8]) {
    h.update(&(k.len() as u32).to_be_bytes());
    h.update(k);
    h.update(&(v.len() as u32).to_be_bytes());
    h.update(v);
}

fn digest_model(m: &BTreeMap<Vec<u8>, Vec<u8>>) -> String {
    let mut h = Keccak::v256();
    for (k, v) in m {
        write_kv(&mut h, k, v);
    }
    let mut out = [0u8; 32];
    h.finalize(&mut out);
    format!("{} {}", m.len(), hex::encode(out))
}

fn digest_db(db: &LevelDb) -> String {
    let mut it = db.new_iterator(&[], &[]);
    let mut h = Keccak::v256();
    let mut n = 0;
    while it.next() {
        write_kv(&mut h, it.key(), it.value());
        n += 1;
    }
    it.error().unwrap();
    drop(it);
    // every iterated key is found by point lookups too (exercises the bloom filters)
    let mut it = db.new_iterator(&[], &[]);
    while it.next() {
        assert_eq!(db.get(it.key()).unwrap(), it.value());
        let mut absent = b"absent-".to_vec();
        absent.extend_from_slice(it.key());
        assert!(!db.has(&absent).unwrap());
    }
    let mut out = [0u8; 32];
    h.finalize(&mut out);
    format!("{} {}", n, hex::encode(out))
}

fn load_model(db: &LevelDb) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut it = db.new_iterator(&[], &[]);
    let mut m = BTreeMap::new();
    while it.next() {
        m.insert(it.key().to_vec(), it.value().to_vec());
    }
    m
}

fn fill(db: &LevelDb, model: &mut BTreeMap<Vec<u8>, Vec<u8>>, prefix: &str, n: usize, size: usize, del_every: usize) {
    let b = db.new_batch();
    for i in 0..n {
        let k = format!("{prefix}{i:08}").into_bytes();
        let v = value(prefix, i, size);
        b.put(&k, &v).unwrap();
        model.insert(k, v);
        if b.value_size() > 100 * 1024 {
            b.write().unwrap();
            b.reset();
        }
    }
    b.write().unwrap();
    b.reset();
    if del_every > 0 {
        for i in (0..n).step_by(del_every) {
            let k = format!("{prefix}{i:08}").into_bytes();
            b.delete(&k).unwrap();
            model.remove(&k);
        }
        b.write().unwrap();
    }
}

#[test]
fn go_rust_go_rust_alternating() {
    let dir = tempdir("ldb-interop");
    let d = dir.to_str().unwrap();

    // 1. Go writes ~18 MB (4 MiB write buffer => several flushed, snappy compressed,
    //    bloom filtered .ldb files) and prints the digest of what it wrote.
    let go_digest = run_oracle(&["write", d, "go1-", "60000", "300", "7"]);
    let ldb = count_files(&dir, "ldb");
    assert!(ldb >= 1, "expected Go to have flushed tables, found {ldb} .ldb files");

    // 2. Rust opens it: full iteration digest and point lookups (present and absent).
    {
        let db = LevelDb::new(&dir, 16, 16, "", false).unwrap();
        assert_eq!(digest_db(&db), go_digest, "Rust iteration of a Go written database");
        for i in (0..60000).step_by(997) {
            let k = format!("go1-{i:08}").into_bytes();
            if i % 7 == 0 {
                assert!(!db.has(&k).unwrap(), "deleted key {i} visible");
                assert!(db.get(&k).unwrap_err().is_not_found());
            } else {
                assert_eq!(db.get(&k).unwrap(), value("go1-", i, 300), "key {i}");
            }
        }
        for i in 0..2000 {
            assert!(!db.has(format!("absent-{i}").as_bytes()).unwrap());
        }
        db.close().unwrap();
    }

    // 3. Rust continues the same database: new keys, overwrites and deletes of Go's keys,
    //    enough data to flush more tables, then a full compaction.
    let rust_digest = {
        let db = LevelDb::new(&dir, 16, 16, "", false).unwrap();
        let mut model = load_model(&db);
        fill(&db, &mut model, "rs1-", 40000, 500, 5);
        fill(&db, &mut model, "go1-", 10000, 300, 3); // overwrites + deletes inside Go's range
        db.compact(&[], &[]).unwrap();
        let dg = digest_model(&model);
        assert_eq!(digest_db(&db), dg);
        db.close().unwrap();
        dg
    };

    // The tables Rust wrote carry goleveldb's filter name (so that Go honours the filter blocks)
    // and the tables Go wrote carry it too (so that Rust does).
    let mut scanned = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().map_or(false, |x| x == "ldb") {
            let data = std::fs::read(&p).unwrap();
            let has = |needle: &[u8]| data.windows(needle.len()).any(|w| w == needle);
            assert!(has(b"filter.leveldb.BuiltinBloomFilter"), "{p:?} has no goleveldb-named filter block");
            assert!(!has(b"BuiltinBloomFilter2"), "{p:?} has a LevelDB-named filter block");
            scanned += 1;
        }
    }
    assert!(scanned >= 2, "scanned {scanned} tables");

    // 4. Go reads what Rust wrote (and compacted), with and without its own compaction.
    assert_eq!(run_oracle(&["digest", d]), rust_digest, "Go iteration of a Rust written database");
    assert_eq!(run_oracle(&["digest", d, "compact"]), rust_digest, "after Go compaction of Rust tables");

    // 5. Go continues the database, then Rust reads the result.
    let go2 = run_oracle(&["mutate", d, "go2-", "30000", "400", "4"]);
    {
        let db = LevelDb::new(&dir, 16, 16, "", false).unwrap();
        assert_eq!(digest_db(&db), go2, "Rust iteration after Go continued a Rust written database");
        // 6. Rust writes once more on top of Go's MANIFEST.
        let mut model = load_model(&db);
        fill(&db, &mut model, "rs2-", 5000, 100, 2);
        db.close().unwrap();
        assert_eq!(run_oracle(&["digest", d]), digest_model(&model));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn prefix_iteration_matches_go() {
    // Go and Rust iterate the same database with prefix/start the same way.
    let dir = tempdir("ldb-iter");
    let d = dir.to_str().unwrap();
    run_oracle(&["write", d, "ka", "50", "10", "0"]);
    run_oracle(&["mutate", d, "kb", "50", "10", "0"]);
    let db = LevelDb::new(&dir, 16, 16, "", false).unwrap();
    let mut it = db.new_iterator(b"ka", b"00000030");
    let mut keys = vec![];
    while it.next() {
        keys.push(String::from_utf8(it.key().to_vec()).unwrap());
    }
    assert_eq!(keys.len(), 20);
    assert_eq!(keys[0], "ka00000030");
    assert_eq!(keys[19], "ka00000049");
    drop(it);
    db.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Opens a chaindata directory created by the Go binary (`geth init`) and reads known keys,
/// then has Go read a key written by Rust.
#[test]
fn geth_init_chaindata() {
    let dir = tempdir("geth-init");
    let genesis = dir.join("genesis.json");
    std::fs::write(
        &genesis,
        r#"{
  "config": {"chainId": 1337, "homesteadBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0,
             "byzantiumBlock": 0, "constantinopleBlock": 0, "petersburgBlock": 0, "istanbulBlock": 0,
             "isQuorum": true, "txnSizeLimit": 64, "maxCodeSizeConfig": [{"block": 0, "size": 35}]},
  "nonce": "0x0", "timestamp": "0x0", "gasLimit": "0x47b760", "difficulty": "0x1",
  "mixHash": "0x0000000000000000000000000000000000000000000000000000000000000000",
  "coinbase": "0x0000000000000000000000000000000000000000",
  "alloc": {"0x0000000000000000000000000000000000000001": {"balance": "0x1"}}
}"#,
    )
    .unwrap();
    let datadir = dir.join("data");
    let out = Command::new(GETH).arg("--datadir").arg(&datadir).arg("init").arg(&genesis).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let log = String::from_utf8_lossy(&out.stderr);
    let hash_line = log.lines().find(|l| l.contains("Successfully wrote genesis state") && l.contains("chaindata")).unwrap();
    assert!(hash_line.contains("9450e3..755f25"), "{hash_line}");

    let chaindata = datadir.join("geth/chaindata");
    {
        let db = LevelDb::new(&chaindata, 16, 16, "", false).unwrap();
        // known keys written by geth init: head pointers, header, number mapping, config
        let head = db.get(b"LastBlock").unwrap();
        assert_eq!(hex::encode(&head), "9450e35809e4938640f32866bcf8d64d41ccc07e7eb7af4881d2a217f3755f25");
        assert_eq!(db.get(b"LastHeader").unwrap(), head);
        assert_eq!(db.get(b"LastFast").unwrap(), head);
        let mut num_key = b"H".to_vec();
        num_key.extend_from_slice(&head);
        assert_eq!(db.get(&num_key).unwrap(), vec![0u8; 8]);
        let mut cfg_key = b"ethereum-config-".to_vec();
        cfg_key.extend_from_slice(&head);
        let cfg = String::from_utf8(db.get(&cfg_key).unwrap()).unwrap();
        assert!(cfg.contains("\"chainId\":1337"), "{cfg}");
        let mut hk = vec![b'h', 0, 0, 0, 0, 0, 0, 0, 0];
        hk.extend_from_slice(&head);
        assert!(!db.get(&hk).unwrap().is_empty());
        // Rust writes a key (and a bulk of data that is flushed into a table)
        db.put(b"rust-wrote-this", b"hello from rust").unwrap();
        let mut model = BTreeMap::new();
        fill(&db, &mut model, "bulk-", 30000, 200, 0);
        db.close().unwrap();
    }
    // Go reads the key back through `geth db get` (hex of "rust-wrote-this")
    let out = Command::new(GETH)
        .arg("--datadir")
        .arg(&datadir)
        .args(["db", "get", &format!("0x{}", hex::encode(b"rust-wrote-this"))])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}{}", stdout, String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains(&format!("0x{}", hex::encode(b"hello from rust"))), "{stdout}");
    // and a key from the flushed bulk data
    let bulk_key = format!("0x{}", hex::encode(b"bulk-00012345"));
    let out = Command::new(GETH).arg("--datadir").arg(&datadir).args(["db", "get", &bulk_key]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&hex::encode(value("bulk-", 12345, 200))), "{stdout}");
    // Go still sees the original head
    let out = Command::new(GETH).arg("--datadir").arg(&datadir).args(["db", "get", &format!("0x{}", hex::encode(b"LastBlock"))]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("9450e35809e4938640f32866bcf8d64d41ccc07e7eb7af4881d2a217f3755f25"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Batches of 32 or more records are written in key order; the result must equal applying the
/// records in submission order, also when keys repeat inside a batch (put, delete, put again).
#[test]
fn large_batches_with_repeated_keys_apply_in_order() {
    let dir = tempdir("ldb-sorted-batch");
    let db = LevelDb::new(&dir, 16, 16, "", false).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut x = 0x9e3779b97f4a7c15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut sizes = Vec::new();
    for round in 0..40 {
        let b = db.new_batch();
        let n = if round % 5 == 0 { 10 + (next() % 20) as usize } else { 40 + (next() % 400) as usize }; // every fifth batch is below the sorting threshold
        sizes.push(n);
        for i in 0..n {
            // few distinct keys so that they repeat within the batch; lengths differ
            let k = format!("k{:03}", next() % 60).into_bytes();
            match next() % 3 {
                0 => {
                    b.delete(&k).unwrap();
                    model.remove(&k);
                }
                _ => {
                    let v = value("v", round * 1000 + i, (next() % 40) as usize);
                    b.put(&k, &v).unwrap();
                    model.insert(k, v);
                }
            }
        }
        b.write().unwrap();
        assert_eq!(load_model(&db), model, "round {round}");
    }
    assert!(sizes.iter().any(|n| *n >= 32) && sizes.iter().any(|n| *n < 32));
}
