//! Tests of the state pruner (Go has no tests for `core/state/pruner`; these cover the bloom
//! file helpers, the state bloom, pruning against an explicit root and the crash recovery path).

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use quorum_common::{keccak256, Hash, EMPTY_CODE_HASH, EMPTY_ROOT_HASH, U256};
use quorum_ethdb::rawdb;
use quorum_ethdb::{Database, Iteratee, KeyValueStore, KeyValueWriter};
use quorum_trie::{Database as TrieDatabase, SecureTrie};
use quorum_types::Header;

use super::helpers::*;
use crate::account::Account;
use crate::kv::KvAdapter;
use crate::pruner::{bloom_filter_name, find_bloom_filter, is_bloom_filter, recover_pruning, Pruner, StateBloom};
use crate::snapshot::Tree;

fn tempdir(prefix: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("{prefix}-{:016x}", rand_u64()));
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn bloom_file_names() {
    let root = random_hash();
    let dir = tempdir("pruner-names");
    let name = bloom_filter_name(&dir, &root);
    let file = name.file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(file, format!("statebloom.0x{}.bf.gz", hex(&root.0)));
    assert_eq!(is_bloom_filter(&file), (true, root));
    assert_eq!(is_bloom_filter(name.to_str().unwrap()), (true, root));
    assert_eq!(is_bloom_filter("statebloom.0xabc.bf.gz.tmp").0, false);
    assert_eq!(is_bloom_filter("chaindata").0, false);

    // Nothing there, then the file (even nested in a subdirectory) is found
    assert_eq!(find_bloom_filter(&dir).unwrap(), (None, Hash::ZERO));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub").join(&file), b"x").unwrap();
    std::fs::write(dir.join("other.txt"), b"x").unwrap();
    let (path, found_root) = find_bloom_filter(&dir).unwrap();
    assert_eq!(path.unwrap(), dir.join("sub").join(&file));
    assert_eq!(found_root, root);
    let _ = std::fs::remove_dir_all(&dir);
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[test]
fn state_bloom_put_contain_commit() {
    let sb = StateBloom::new_with_size(1).unwrap();
    let keys: Vec<Hash> = (0..200).map(|_| random_hash()).collect();
    let code = random_hash();
    for k in &keys {
        sb.put(&k.0, &[]).unwrap();
    }
    // Contract code entries (prefix + hash) are recorded by their hash
    sb.put(&rawdb::code_key(&code), &[1, 2, 3]).unwrap();
    // Anything else is rejected
    assert!(sb.put(&[1, 2, 3], &[]).is_err());
    for k in &keys {
        assert!(sb.contain(&k.0).unwrap());
    }
    assert!(sb.contain(&code.0).unwrap());
    assert!(!sb.contain(&random_hash().0).unwrap());

    let dir = tempdir("pruner-bloom");
    let file = dir.join("statebloom.0x01.bf.gz");
    let tmp = dir.join("statebloom.0x01.bf.gz.tmp");
    sb.commit(&file, &tmp).unwrap();
    assert!(file.exists() && !tmp.exists());
    let back = StateBloom::from_disk(&file).unwrap();
    for k in &keys {
        assert!(back.contain(&k.0).unwrap());
    }
    assert!(back.contain(&code.0).unwrap());
    assert!(!back.contain(&random_hash().0).unwrap());
    assert_eq!(back.filter().marshal_binary(), sb.filter().marshal_binary());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[should_panic(expected = "not supported")]
fn state_bloom_delete_panics() {
    let sb = StateBloom::new_with_size(1).unwrap();
    let _ = sb.delete(&[0u8; 32]);
}

// ---------------------------------------------------------------------------------------------

struct Entry {
    key: &'static str,
    nonce: u64,
    slots: Vec<(&'static str, &'static str)>,
    code: Option<&'static [u8]>,
}

struct Fixture {
    db: Arc<dyn Database>,
    kv: Arc<dyn KeyValueStore>,
    triedb: Arc<TrieDatabase>,
}

fn new_fixture() -> Fixture {
    let db = rawdb::new_memory_database();
    let kv: Arc<dyn KeyValueStore> = Arc::new(KvAdapter(db.clone()));
    let triedb = TrieDatabase::new(kv.clone());
    Fixture { db, kv, triedb }
}

impl Fixture {
    /// Builds, commits and returns the root of a state of the given accounts.
    fn make_state(&self, entries: &[Entry]) -> Hash {
        let mut acc_trie = SecureTrie::new(Hash::ZERO, self.triedb.clone()).unwrap();
        for e in entries {
            let mut root = EMPTY_ROOT_HASH;
            if !e.slots.is_empty() {
                let mut st = SecureTrie::new(Hash::ZERO, self.triedb.clone()).unwrap();
                for (k, v) in &e.slots {
                    st.update(k.as_bytes(), v.as_bytes());
                }
                root = st.commit(None);
            }
            let mut code_hash = EMPTY_CODE_HASH;
            if let Some(code) = e.code {
                code_hash = keccak256(code);
                rawdb::write_code(&*self.db, &code_hash, code);
            }
            let a = Account { nonce: e.nonce, balance: U256::from(1u64), root: root.0.to_vec(), code_hash: code_hash.0.to_vec() };
            acc_trie.update(e.key.as_bytes(), &quorum_rlp::encode(&a));
        }
        // Like the state database, link every account's storage trie to the account
        let triedb = self.triedb.clone();
        let mut onleaf = |_paths: &[Vec<u8>], _hexpath: &[u8], leaf: &[u8], parent: Hash| -> Result<(), quorum_trie::LeafError> {
            let acc: Account = quorum_rlp::decode(leaf).unwrap();
            if acc.root[..] != EMPTY_ROOT_HASH.0 {
                triedb.reference(Hash::from_slice(&acc.root), parent);
            }
            Ok(())
        };
        let root = acc_trie.commit(Some(&mut onleaf));
        self.triedb.commit(root, false, None).unwrap();
        root
    }

    fn write_block(&self, number: u64, root: Hash) -> Hash {
        let mut header = Header::default();
        header.number = U256::from(number);
        header.root = root;
        header.extra = vec![number as u8];
        let block = quorum_types::Block::new_with_header(&header);
        rawdb::write_block(&*self.db, &block);
        rawdb::write_canonical_hash(&*self.db, &block.hash(), number);
        block.hash()
    }

    fn set_head(&self, hash: &Hash) {
        rawdb::write_head_header_hash(&*self.db, hash);
        rawdb::write_head_block_hash(&*self.db, hash);
    }

    fn trie_keys(&self) -> HashSet<Hash> {
        let mut out = HashSet::new();
        let mut it = self.kv.new_iterator(&[], &[]);
        while it.next() {
            if it.key().len() == 32 {
                out.insert(Hash::from_slice(it.key()));
            }
        }
        it.release();
        out
    }

    /// Every node (and code hash) reachable from a state root.
    fn reachable(&self, root: &Hash) -> (HashSet<Hash>, HashSet<Hash>) {
        let mut nodes = HashSet::new();
        let mut codes = HashSet::new();
        let mut t = SecureTrie::new(*root, self.triedb.clone()).expect("state trie");
        let mut it = t.node_iterator(&[]);
        while it.next(true) {
            if it.hash() != Hash::ZERO {
                nodes.insert(it.hash());
            }
            if it.leaf() {
                let acc: Account = quorum_rlp::decode(it.leaf_blob()).unwrap();
                if acc.root[..] != EMPTY_ROOT_HASH.0 {
                    let mut st = SecureTrie::new(Hash::from_slice(&acc.root), self.triedb.clone()).expect("storage trie");
                    let mut sit = st.node_iterator(&[]);
                    while sit.next(true) {
                        if sit.hash() != Hash::ZERO {
                            nodes.insert(sit.hash());
                        }
                    }
                    assert!(sit.error().is_none());
                }
                if acc.code_hash[..] != EMPTY_CODE_HASH.0 {
                    codes.insert(Hash::from_slice(&acc.code_hash));
                }
            }
        }
        assert!(it.error().is_none(), "walking {root:?}: {:?}", it.error());
        (nodes, codes)
    }
}

fn state_entries(variant: &str) -> Vec<Entry> {
    match variant {
        "genesis" => vec![
            Entry { key: "g-1", nonce: 1, slots: vec![("gk-1", "gv-1"), ("gk-2", "gv-2")], code: Some(b"genesis code") },
            Entry { key: "g-2", nonce: 1, slots: vec![], code: None },
        ],
        "old" => vec![
            Entry { key: "old-1", nonce: 5, slots: vec![("ok-1", "ov-1"), ("ok-2", "ov-2"), ("ok-3", "ov-3")], code: Some(b"stale contract code") },
            Entry { key: "old-2", nonce: 6, slots: vec![("ok-9", "ov-9")], code: None },
            Entry { key: "old-3", nonce: 7, slots: vec![], code: None },
        ],
        "head" => vec![
            Entry { key: "g-1", nonce: 2, slots: vec![("gk-1", "gv-1"), ("gk-2", "gv-2"), ("gk-3", "gv-3")], code: Some(b"genesis code") },
            Entry { key: "new-1", nonce: 1, slots: vec![("nk-1", "nv-1"), ("nk-2", "nv-2")], code: Some(b"fresh contract code") },
            Entry { key: "new-2", nonce: 3, slots: vec![], code: None },
        ],
        _ => unreachable!(),
    }
}

// Pruning against an explicit root keeps the nodes and codes of that state and of the genesis
// state, drops all the others, removes the bloom file and leaves a loadable snapshot.
#[test]
fn prune_explicit_root() {
    let _s = serial();
    let fx = new_fixture();
    let g_root = fx.make_state(&state_entries("genesis"));
    let old_root = fx.make_state(&state_entries("old"));
    let head_root = fx.make_state(&state_entries("head"));
    let genesis = fx.write_block(0, g_root);
    let _ = genesis;
    let head = fx.write_block(1, head_root);
    fx.set_head(&head);

    // The snapshot of the head state: the flat state generated for it sits in a disk layer of
    // another (older) root and the head is an empty diff layer on top; Go's `prune` caps the
    // target into the disk layer, so the target must be a diff layer.
    let tree = Tree::new(fx.kv.clone(), fx.triedb.clone(), 1, head_root, false, true, false).unwrap();
    drop(tree);
    let older = random_hash();
    rawdb::write_snapshot_root(&*fx.db, &older);
    rawdb::delete_snapshot_journal(&*fx.db);
    let tree = Tree::new(fx.kv.clone(), fx.triedb.clone(), 1, older, false, false, false).unwrap();
    tree.update(head_root, older, Default::default(), Default::default(), Default::default()).unwrap();
    tree.journal(&head_root).unwrap();
    drop(tree);

    let (head_nodes, head_codes) = fx.reachable(&head_root);
    let (gen_nodes, gen_codes) = fx.reachable(&g_root);
    let (old_nodes, old_codes) = fx.reachable(&old_root);
    let stale: HashSet<Hash> = old_nodes.difference(&head_nodes.union(&gen_nodes).copied().collect()).copied().collect();
    assert!(stale.len() > 5);
    let stale_codes: HashSet<Hash> = old_codes.difference(&head_codes.union(&gen_codes).copied().collect()).copied().collect();
    assert_eq!(stale_codes.len(), 1);
    let before = fx.trie_keys();
    assert!(stale.is_subset(&before));

    let datadir = tempdir("prune-data");
    let cache_dir = tempdir("prune-cache");
    std::fs::write(cache_dir.join("file"), b"cache").unwrap();
    let pruner = Pruner::new(fx.db.clone(), &datadir, &cache_dir, 256).unwrap();
    pruner.prune(head_root).unwrap();

    let after = fx.trie_keys();
    for n in stale.iter() {
        assert!(!after.contains(n), "stale node {n:?} survived");
    }
    for n in head_nodes.iter().chain(gen_nodes.iter()) {
        assert!(after.contains(n), "live node {n:?} was pruned");
    }
    for c in head_codes.iter().chain(gen_codes.iter()) {
        assert!(!rawdb::read_code(&*fx.db, c).is_empty(), "live code {c:?} was pruned");
    }
    for c in stale_codes.iter() {
        assert!(rawdb::read_code(&*fx.db, c).is_empty(), "stale code {c:?} survived");
    }
    // Both states are still fully walkable
    fx.reachable(&head_root);
    fx.reachable(&g_root);
    // The bloom file marking an unfinished pruning is gone, the clean trie cache is deleted
    assert_eq!(find_bloom_filter(&datadir).unwrap(), (None, Hash::ZERO));
    assert!(!cache_dir.exists(), "clean trie cache not deleted");
    // The snapshot is a single journalled disk layer on the pruning target
    let triedb = TrieDatabase::new(fx.kv.clone());
    let tree = Tree::new(fx.kv.clone(), triedb, 1, head_root, false, false, false).expect("snapshot loads after pruning");
    assert_eq!(tree.disk_root(), head_root);
    let _ = std::fs::remove_dir_all(&datadir);
}

// The pruner refuses to run on a state it does not have.
#[test]
fn prune_missing_root_fails() {
    let _s = serial();
    let fx = new_fixture();
    let g_root = fx.make_state(&state_entries("genesis"));
    let head_root = fx.make_state(&state_entries("head"));
    fx.write_block(0, g_root);
    let head = fx.write_block(1, head_root);
    fx.set_head(&head);
    let tree = Tree::new(fx.kv.clone(), fx.triedb.clone(), 1, head_root, false, true, false).unwrap();
    tree.journal(&head_root).unwrap();
    drop(tree);

    let datadir = tempdir("prune-missing");
    let cache_dir = tempdir("prune-missing-cache");
    let pruner = Pruner::new(fx.db.clone(), &datadir, &cache_dir, 256).unwrap();
    let err = pruner.prune(random_hash()).unwrap_err();
    assert!(err.to_string().contains("is not present"), "{err}");
    let _ = std::fs::remove_dir_all(&datadir);
    let _ = std::fs::remove_dir_all(&cache_dir);
}

// A pruning interrupted after the state bloom was committed is resumed (and finished) by
// `recover_pruning`, including the snapshot flattening onto the target layer.
#[test]
fn recover_interrupted_pruning() {
    let _s = serial();
    let fx = new_fixture();
    let g_root = fx.make_state(&state_entries("genesis"));
    let old_root = fx.make_state(&state_entries("old"));
    let target_root = fx.make_state(&state_entries("head"));
    fx.write_block(0, g_root);
    // The chain head is two layers above the pruning target: a fabricated state root
    let head_root = random_hash();
    let head = fx.write_block(2, head_root);
    fx.set_head(&head);

    // Snapshot: the old state on disk, the target and the head as diff layers, journalled
    let tree = Tree::new(fx.kv.clone(), fx.triedb.clone(), 1, old_root, false, true, false).unwrap();
    tree.update(
        target_root,
        old_root,
        Default::default(),
        random_account_set(&["0xa1", "0xa2"]),
        Default::default(),
    )
    .unwrap();
    tree.update(head_root, target_root, Default::default(), random_account_set(&["0xa3"]), Default::default()).unwrap();
    tree.journal(&head_root).unwrap();
    drop(tree);

    let (target_nodes, target_codes) = fx.reachable(&target_root);
    let (gen_nodes, gen_codes) = fx.reachable(&g_root);
    let (old_nodes, old_codes) = fx.reachable(&old_root);
    let live: HashSet<Hash> = target_nodes.union(&gen_nodes).copied().collect();
    let stale: HashSet<Hash> = old_nodes.difference(&live).copied().collect();
    assert!(stale.len() > 5);

    // The bloom a previous (crashed) run left behind
    let datadir = tempdir("recover-data");
    let sb = StateBloom::new_with_size(1).unwrap();
    for n in &live {
        sb.put(&n.0, &[]).unwrap();
    }
    for c in target_codes.iter().chain(gen_codes.iter()) {
        sb.put(&rawdb::code_key(c), &[]).unwrap();
    }
    let file = bloom_filter_name(&datadir, &target_root);
    sb.commit(&file, &Path::new(&format!("{}.tmp", file.display()))).unwrap();
    assert_eq!(find_bloom_filter(&datadir).unwrap().1, target_root);

    let cache_dir = tempdir("recover-cache");
    recover_pruning(&datadir, fx.db.clone(), &cache_dir).unwrap();

    let after = fx.trie_keys();
    for n in &stale {
        assert!(!after.contains(n), "stale node {n:?} survived");
    }
    for n in &live {
        assert!(after.contains(n), "live node {n:?} was pruned");
    }
    for c in target_codes.iter().chain(gen_codes.iter()) {
        assert!(!rawdb::read_code(&*fx.db, c).is_empty());
    }
    let stale_codes: Vec<&Hash> = old_codes.iter().filter(|c| !target_codes.contains(c) && !gen_codes.contains(c)).collect();
    assert_eq!(stale_codes.len(), 1);
    assert!(rawdb::read_code(&*fx.db, stale_codes[0]).is_empty());
    assert_eq!(find_bloom_filter(&datadir).unwrap(), (None, Hash::ZERO));
    // The head layer above the target was dropped, the snapshot is a disk layer at the target
    let triedb = TrieDatabase::new(fx.kv.clone());
    let tree = Tree::new(fx.kv.clone(), triedb, 1, target_root, false, false, false).expect("snapshot loads after recovery");
    assert_eq!(tree.disk_root(), target_root);
    assert!(tree.snapshot(&head_root).is_none());

    // With nothing left to recover, it is a no-op
    recover_pruning(&datadir, fx.db.clone(), &cache_dir).unwrap();
    let _ = std::fs::remove_dir_all(&datadir);
}
