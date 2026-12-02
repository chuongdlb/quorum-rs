//! Rust side of the trie walk probe (audit 1); same output as `../go/main.go`.
//! Usage: audit-trie-walk CHAINDATA ROOT OUT
use quorum_common::Hash;
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{Iteratee, KeyValueStore};
use quorum_trie::{verify_proof, Database, Trie};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Write;
use std::sync::Arc;

fn sha_list(l: &[Vec<u8>]) -> String {
    let mut h = Sha256::new();
    for x in l {
        h.update(format!("{}\n", hex::encode(x)).as_bytes());
    }
    hex::encode(h.finalize())
}

fn proof_of(t: &Trie, root: Hash, key: &[u8]) -> (String, usize, String) {
    let db = MemoryDb::new();
    if t.prove(key, 0, &db).is_err() {
        return ("ERR".into(), 0, "ERR".into());
    }
    let mut nodes: Vec<Vec<u8>> = Vec::new();
    let mut it = db.new_iterator(&[], &[]);
    while it.next() {
        let mut v = it.key().to_vec();
        v.extend_from_slice(it.value());
        nodes.push(v);
    }
    drop(it);
    nodes.sort();
    let vs = match verify_proof(root, key, &db) {
        Err(_) => "ERR".to_string(),
        Ok(None) => "nil".to_string(),
        Ok(Some(v)) => hex::encode(Sha256::digest(&v)),
    };
    (sha_list(&nodes), nodes.len(), vs)
}

fn walk(w: &mut impl Write, tdb: &Arc<Database>, root: Hash, name: &str, mut storage: Option<&mut BTreeSet<[u8; 32]>>) {
    let mut t = match Trie::new(root, tdb.clone()) {
        Ok(t) => t,
        Err(e) => {
            writeln!(w, "E\t{name}\t{e}").unwrap();
            return;
        }
    };
    let mut leaves: Vec<Vec<u8>> = Vec::new();
    {
        let mut it = t.node_iterator(&[]);
        while it.next(true) {
            if it.leaf() {
                let blob = it.leaf_blob().to_vec();
                writeln!(
                    w,
                    "N\t{name}\t{}\t{}\ttrue\t{}\t{}\t{}",
                    hex::encode(it.path()),
                    hex::encode(it.hash().as_bytes()),
                    hex::encode(it.leaf_key()),
                    hex::encode(Sha256::digest(&blob)),
                    sha_list(&it.leaf_proof())
                )
                .unwrap();
                leaves.push(it.leaf_key());
                if let Some(s) = storage.as_deref_mut() {
                    if let Ok(acc) = quorum_rlp::decode::<quorum_snapshot::Account>(&blob) {
                        if acc.root.len() == 32 && acc.root.iter().any(|b| *b != 0) {
                            s.insert(acc.root[..].try_into().unwrap());
                        }
                    }
                }
            } else {
                writeln!(w, "N\t{name}\t{}\t{}\tfalse\t-\t-\t-", hex::encode(it.path()), hex::encode(it.hash().as_bytes())).unwrap();
            }
        }
        if let Some(e) = it.error() {
            writeln!(w, "E\t{name}\t{e}").unwrap();
        }
    }
    for k in leaves {
        let (s, n, v) = proof_of(&t, root, &k);
        writeln!(w, "P\t{name}\t{}\t{s}\t{n}\t{v}", hex::encode(&k)).unwrap();
        let mut k2 = k.clone();
        *k2.last_mut().unwrap() ^= 1;
        let (s, n, v) = proof_of(&t, root, &k2);
        writeln!(w, "A\t{name}\t{}\t{s}\t{n}\t{v}", hex::encode(&k2)).unwrap();
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let kv: Arc<dyn KeyValueStore> = Arc::new(LevelDb::new(&a[1], 16, 16, "", true).unwrap());
    let mut b = hex::decode(a[2].trim_start_matches("0x")).unwrap();
    while b.len() < 32 {
        b.insert(0, 0);
    }
    let root = Hash::from_slice(&b);
    let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&a[3]).unwrap());
    let tdb = Database::new(kv);
    let mut storage = BTreeSet::new();
    walk(&mut w, &tdb, root, "state", Some(&mut storage));
    for r in storage {
        let h = Hash(r);
        walk(&mut w, &tdb, h, &format!("0x{}", hex::encode(r)), None);
    }
    w.flush().unwrap();
}
