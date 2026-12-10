//! Port of `trie/sync_test.go`.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{Batcher, KeyValueReader, KeyValueWriter};

use super::*;
use crate::database::Database;
use crate::encoding::compact_to_hex;
use crate::secure_trie::SecureTrie;
use crate::sync::{SyncPath, SyncResult, TrieSync};
use crate::sync_bloom::SyncBloom;
use crate::trie::{Trie, EMPTY_ROOT};

fn left_pad(b: &[u8], n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n.saturating_sub(b.len())];
    out.extend_from_slice(b);
    out
}

/// Go `makeTestTrie`: creates a sample test trie to test node-wise reconstruction.
pub(super) fn make_test_trie() -> (Arc<Database>, SecureTrie, HashMap<Vec<u8>, Vec<u8>>) {
    // Create an empty trie
    let triedb = mem_db();
    let mut trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();

    // Fill it with some arbitrary data
    let mut content = HashMap::new();
    for i in 0u8..255 {
        // Map the same data under multiple keys
        let (key, val) = (left_pad(&[1, i], 32), vec![i]);
        content.insert(key.clone(), val.clone());
        trie.update(&key, &val);

        let (key, val) = (left_pad(&[2, i], 32), vec![i]);
        content.insert(key.clone(), val.clone());
        trie.update(&key, &val);

        // Add some other data to inflate the trie
        for j in 3u8..13 {
            let (key, val) = (left_pad(&[j, i], 32), vec![j, i]);
            content.insert(key.clone(), val.clone());
            trie.update(&key, &val);
        }
    }
    trie.commit(None);

    // Return the generated trie
    (triedb, trie, content)
}

/// Go `checkTrieContents`: cross references a reconstructed trie with an expected data content
/// map.
fn check_trie_contents(db: &Arc<Database>, root: Hash, content: &HashMap<Vec<u8>, Vec<u8>>) {
    // Check root availability and trie contents
    let mut trie = SecureTrie::new(root, db.clone()).unwrap_or_else(|e| panic!("failed to create trie at {:x?}: {e}", root));
    check_trie_consistency(db, root).unwrap_or_else(|e| panic!("inconsistent trie at {:x?}: {e}", root));
    for (key, val) in content {
        let have = trie.get(key);
        assert_eq!(have.as_deref(), Some(&val[..]), "entry {}: content mismatch", hex::encode(key));
    }
}

/// Go `checkTrieConsistency`: checks that all nodes in a trie are indeed present.
pub(super) fn check_trie_consistency(db: &Arc<Database>, root: Hash) -> Result<(), crate::MissingNodeError> {
    // Create and iterate a trie rooted in a subnode
    let Ok(mut trie) = SecureTrie::new(root, db.clone()) else {
        return Ok(()); // Consider a non existent state consistent
    };
    let mut it = trie.node_iterator(&[]);
    while it.next(true) {}
    match it.error() {
        None => Ok(()),
        Some(e) => Err(e),
    }
}

fn new_bloom(db: &Arc<MemoryDb>) -> Option<Arc<SyncBloom>> {
    Some(Arc::new(SyncBloom::new(1, db.clone())))
}

fn commit_sched(sched: &mut TrieSync, diskdb: &Arc<MemoryDb>) {
    let batch = diskdb.new_batch();
    sched.commit_batch(&*batch).unwrap_or_else(|e| panic!("failed to commit data: {e}"));
    batch.write().unwrap();
}

fn process_all(sched: &mut TrieSync, results: Vec<SyncResult>) {
    for result in results {
        sched.process(result).unwrap_or_else(|e| panic!("failed to process result {e}"));
    }
}

fn node_data(db: &Database, hash: &Hash) -> Vec<u8> {
    db.node(hash).unwrap_or_else(|e| panic!("failed to retrieve node data for {:x?}: {e}", hash))
}

fn cat(nodes: &[Hash], codes: &[Hash]) -> Vec<Hash> {
    let mut v = nodes.to_vec();
    v.extend_from_slice(codes);
    v
}

/// Tests that an empty trie is not scheduled for syncing.
#[test]
fn test_empty_sync() {
    let db_a = mem_db();
    let db_b = mem_db();
    let mut empty_a = Trie::new(Hash::ZERO, db_a).unwrap();
    let mut empty_b = Trie::new(EMPTY_ROOT, db_b).unwrap();

    for (i, trie) in [&mut empty_a, &mut empty_b].into_iter().enumerate() {
        let disk = Arc::new(MemoryDb::new());
        let mut sync = TrieSync::new(trie.hash(), disk.clone(), None, new_bloom(&Arc::new(MemoryDb::new())));
        let (nodes, paths, codes) = sync.missing(1);
        assert!(
            nodes.is_empty() && paths.is_empty() && codes.is_empty(),
            "test {i}: content requested for empty trie: {nodes:?}, {paths:?}, {codes:?}"
        );
    }
}

/// Tests that given a root hash, a trie can sync iteratively on a single thread, requesting
/// retrieval tasks and returning all of them in one go.
#[test]
fn test_iterative_sync_individual() {
    test_iterative_sync(1, false)
}
#[test]
fn test_iterative_sync_batched() {
    test_iterative_sync(100, false)
}
#[test]
fn test_iterative_sync_individual_by_path() {
    test_iterative_sync(1, true)
}
#[test]
fn test_iterative_sync_batched_by_path() {
    test_iterative_sync(100, true)
}

fn test_iterative_sync(count: usize, bypath: bool) {
    // Create a random trie to copy
    let (src_db, mut src_trie, src_data) = make_test_trie();

    // Create a destination trie and sync with the scheduler
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());
    let mut sched = TrieSync::new(src_trie.hash(), diskdb.clone(), None, new_bloom(&diskdb));

    let (nodes, paths, codes) = sched.missing(count);
    let (mut hash_queue, mut path_queue): (Vec<Hash>, Vec<SyncPath>) =
        if !bypath { (cat(&nodes, &codes), vec![]) } else { (codes.clone(), paths.clone()) };
    while hash_queue.len() + path_queue.len() > 0 {
        let mut results = Vec::new();
        for hash in &hash_queue {
            results.push(SyncResult { hash: *hash, data: node_data(&src_db, hash) });
        }
        for path in &path_queue {
            let (data, _) = src_trie
                .try_get_node(&path[0])
                .unwrap_or_else(|e| panic!("failed to retrieve node data for path {:x?}: {}", path, e.1));
            let data = data.unwrap();
            results.push(SyncResult { hash: quorum_common::keccak256(&data), data });
        }
        process_all(&mut sched, results);
        commit_sched(&mut sched, &diskdb);

        let (nodes, paths, codes) = sched.missing(count);
        if !bypath {
            hash_queue = cat(&nodes, &codes);
        } else {
            hash_queue = codes;
            path_queue = paths;
        }
    }
    // Cross check that the two tries are in sync
    check_trie_contents(&triedb, src_trie.hash(), &src_data);
}

/// Tests that the trie scheduler can correctly reconstruct the state even if only partial
/// results are returned, and the others sent only later.
#[test]
fn test_iterative_delayed_sync() {
    // Create a random trie to copy
    let (src_db, mut src_trie, src_data) = make_test_trie();

    // Create a destination trie and sync with the scheduler
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());
    let mut sched = TrieSync::new(src_trie.hash(), diskdb.clone(), None, new_bloom(&diskdb));

    let (nodes, _, codes) = sched.missing(10000);
    let mut queue = cat(&nodes, &codes);

    while !queue.is_empty() {
        // Sync only half of the scheduled nodes
        let n = queue.len() / 2 + 1;
        let results: Vec<SyncResult> =
            queue[..n].iter().map(|h| SyncResult { hash: *h, data: node_data(&src_db, h) }).collect();
        process_all(&mut sched, results);
        commit_sched(&mut sched, &diskdb);

        let (nodes, _, codes) = sched.missing(10000);
        let mut next = queue[n..].to_vec();
        next.extend(cat(&nodes, &codes));
        queue = next;
    }
    // Cross check that the two tries are in sync
    check_trie_contents(&triedb, src_trie.hash(), &src_data);
}

/// Tests that given a root hash, a trie can sync iteratively on a single thread, requesting
/// retrieval tasks and returning all of them in one go, however in a random order.
#[test]
fn test_iterative_random_sync_individual() {
    test_iterative_random_sync(1)
}
#[test]
fn test_iterative_random_sync_batched() {
    test_iterative_random_sync(100)
}

fn test_iterative_random_sync(count: usize) {
    // Create a random trie to copy
    let (src_db, mut src_trie, src_data) = make_test_trie();

    // Create a destination trie and sync with the scheduler
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());
    let mut sched = TrieSync::new(src_trie.hash(), diskdb.clone(), None, new_bloom(&diskdb));

    let (nodes, _, codes) = sched.missing(count);
    let mut queue: HashSet<Hash> = cat(&nodes, &codes).into_iter().collect();
    while !queue.is_empty() {
        // Fetch all the queued nodes in a random order
        let results: Vec<SyncResult> =
            queue.iter().map(|h| SyncResult { hash: *h, data: node_data(&src_db, h) }).collect();
        // Feed the retrieved results back and queue new tasks
        process_all(&mut sched, results);
        commit_sched(&mut sched, &diskdb);

        let (nodes, _, codes) = sched.missing(count);
        queue = cat(&nodes, &codes).into_iter().collect();
    }
    // Cross check that the two tries are in sync
    check_trie_contents(&triedb, src_trie.hash(), &src_data);
}

/// Tests that the trie scheduler can correctly reconstruct the state even if only partial
/// results are returned (Even those randomly), others sent only later.
#[test]
fn test_iterative_random_delayed_sync() {
    // Create a random trie to copy
    let (src_db, mut src_trie, src_data) = make_test_trie();

    // Create a destination trie and sync with the scheduler
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());
    let mut sched = TrieSync::new(src_trie.hash(), diskdb.clone(), None, new_bloom(&diskdb));

    let (nodes, _, codes) = sched.missing(10000);
    let mut queue: HashSet<Hash> = cat(&nodes, &codes).into_iter().collect();
    while !queue.is_empty() {
        // Sync only half of the scheduled nodes, even those in random order
        let cap = queue.len() / 2 + 1;
        let mut results = Vec::with_capacity(cap);
        for hash in &queue {
            results.push(SyncResult { hash: *hash, data: node_data(&src_db, hash) });
            if results.len() >= cap {
                break;
            }
        }
        let done: Vec<Hash> = results.iter().map(|r| r.hash).collect();
        // Feed the retrieved results back and queue new tasks
        process_all(&mut sched, results);
        commit_sched(&mut sched, &diskdb);
        for h in done {
            queue.remove(&h);
        }
        let (nodes, _, codes) = sched.missing(10000);
        queue.extend(cat(&nodes, &codes));
    }
    // Cross check that the two tries are in sync
    check_trie_contents(&triedb, src_trie.hash(), &src_data);
}

/// Tests that a trie sync will not request nodes multiple times, even if they have such
/// references.
#[test]
fn test_duplicate_avoidance_sync() {
    // Create a random trie to copy
    let (src_db, mut src_trie, src_data) = make_test_trie();

    // Create a destination trie and sync with the scheduler
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());
    let mut sched = TrieSync::new(src_trie.hash(), diskdb.clone(), None, new_bloom(&diskdb));

    let (nodes, _, codes) = sched.missing(0);
    let mut queue = cat(&nodes, &codes);
    let mut requested: HashSet<Hash> = HashSet::new();

    while !queue.is_empty() {
        let mut results = Vec::new();
        for hash in &queue {
            let data = node_data(&src_db, hash);
            assert!(requested.insert(*hash), "hash {:x?} already requested once", hash);
            results.push(SyncResult { hash: *hash, data });
        }
        process_all(&mut sched, results);
        commit_sched(&mut sched, &diskdb);

        let (nodes, _, codes) = sched.missing(0);
        queue = cat(&nodes, &codes);
    }
    // Cross check that the two tries are in sync
    check_trie_contents(&triedb, src_trie.hash(), &src_data);
}

/// Tests that at any point in time during a sync, only complete sub-tries are in the database.
#[test]
fn test_incomplete_sync() {
    // Create a random trie to copy
    let (src_db, mut src_trie, _) = make_test_trie();

    // Create a destination trie and sync with the scheduler
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());
    let mut sched = TrieSync::new(src_trie.hash(), diskdb.clone(), None, new_bloom(&diskdb));

    let mut added: Vec<Hash> = Vec::new();

    let (nodes, _, codes) = sched.missing(1);
    let mut queue = cat(&nodes, &codes);
    while !queue.is_empty() {
        // Fetch a batch of trie nodes
        let results: Vec<SyncResult> =
            queue.iter().map(|h| SyncResult { hash: *h, data: node_data(&src_db, h) }).collect();
        let hashes: Vec<Hash> = results.iter().map(|r| r.hash).collect();
        // Process each of the trie nodes
        process_all(&mut sched, results);
        commit_sched(&mut sched, &diskdb);
        for h in hashes {
            added.push(h);
            // Check that all known sub-tries in the synced trie are complete
            check_trie_consistency(&triedb, h).unwrap_or_else(|e| panic!("trie inconsistent: {e}"));
        }
        // Fetch the next batch to retrieve
        let (nodes, _, codes) = sched.missing(1);
        queue = cat(&nodes, &codes);
    }
    let _ = &mut src_trie;
    // Sanity check that removing any node from the database is detected
    for node in &added[1..] {
        let key = node.0;
        let value = diskdb.get(&key).unwrap();

        diskdb.delete(&key).unwrap();
        assert!(
            check_trie_consistency(&triedb, added[0]).is_err(),
            "trie inconsistency not caught, missing: {}",
            hex::encode(key)
        );
        diskdb.put(&key, &value).unwrap();
    }
}

/// Tests that trie nodes get scheduled lexicographically when having the same depth.
#[test]
fn test_sync_ordering() {
    // Create a random trie to copy
    let (src_db, mut src_trie, src_data) = make_test_trie();

    // Create a destination trie and sync with the scheduler, tracking the requests
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());
    let mut sched = TrieSync::new(src_trie.hash(), diskdb.clone(), None, new_bloom(&diskdb));

    let (nodes, paths, _) = sched.missing(1);
    let mut queue = nodes;
    let mut reqs: Vec<SyncPath> = paths;

    while !queue.is_empty() {
        let results: Vec<SyncResult> =
            queue.iter().map(|h| SyncResult { hash: *h, data: node_data(&src_db, h) }).collect();
        process_all(&mut sched, results);
        commit_sched(&mut sched, &diskdb);

        let (nodes, paths, _) = sched.missing(1);
        queue = nodes;
        reqs.extend(paths);
    }
    // Cross check that the two tries are in sync
    check_trie_contents(&triedb, src_trie.hash(), &src_data);

    // Check that the trie nodes have been requested path-ordered
    for i in 0..reqs.len() - 1 {
        // In the case of the trie tests, there's no storage so the tuples must always be single
        // items. 2-tuples should be tested in state.
        assert!(reqs[i].len() <= 1 && reqs[i + 1].len() <= 1, "Invalid request tuples");
        assert!(
            compact_to_hex(&reqs[i][0]) <= compact_to_hex(&reqs[i + 1][0]),
            "Invalid request order: {:?} before {:?}",
            compact_to_hex(&reqs[i][0]),
            compact_to_hex(&reqs[i + 1][0])
        );
    }
}

/// Not in Go: the sync bloom is never allowed to hide a node that is on disk. After the
/// background initialisation finished, `contains` must be true for every key of the database
/// and `close` must be idempotent.
#[test]
fn test_sync_bloom_init_and_close() {
    let db = Arc::new(MemoryDb::new());
    let mut hashes = vec![];
    for i in 0u32..500 {
        let h = quorum_common::keccak256(&i.to_be_bytes());
        db.put(&h.0, b"x").unwrap();
        hashes.push(h);
    }
    // legacy code key
    let code = quorum_common::keccak256(b"code");
    quorum_ethdb::rawdb::write_code(&*db, &code, b"code");
    let bloom = SyncBloom::new(1, db.clone());
    while !bloom.is_inited() {
        std::thread::yield_now();
    }
    for h in &hashes {
        assert!(bloom.contains(&h.0));
    }
    assert!(bloom.contains(&code.0));
    let absent = quorum_common::keccak256(b"absent");
    assert!(!bloom.contains(&absent.0), "false positive at 500 entries in 1MB is essentially impossible");
    bloom.add(&absent.0);
    assert!(bloom.contains(&absent.0));
    bloom.close();
    bloom.close();
    assert!(bloom.contains(&absent.0), "uninited bloom answers true");
}

// ---- after_children hook (Rust-only; the Go callback calls AddSubTrie/AddCodeEntry itself) ----

enum Registered {
    Sub { root: Hash, path: Vec<u8>, parent: Hash },
    Code { hash: Hash, path: Vec<u8>, parent: Hash },
}

/// Builds a "state-like" two level trie: the outer trie maps hashed keys to either the root of
/// an inner trie or the hash of a code blob, mirroring what an account leaf callback does in
/// `core/state/sync.go` (`AddSubTrie(obj.Root, ...)` / `AddCodeEntry(obj.CodeHash, ...)`).
/// Note a node holds at most one value child (leaf callbacks are per value node, and state
/// keys are 32 bytes so nothing is embedded): with a single entry the root itself is the node
/// whose callback registers the sub-trie/code, which is the case the hook exists for.
/// Returns the source database, the outer trie, the inner tries' contents and the code blobs.
#[allow(clippy::type_complexity)]
fn make_two_level_trie(
    kinds: &[bool], // true: the entry is a code blob, false: an inner trie
) -> (Arc<Database>, SecureTrie, Vec<(Hash, HashMap<Vec<u8>, Vec<u8>>)>, HashMap<Hash, Vec<u8>>) {
    let triedb = mem_db();
    let mut outer = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    let mut inner = Vec::new();
    let mut codes = HashMap::new();
    for (i, &is_code) in kinds.iter().enumerate() {
        let key = left_pad(&[9, i as u8], 32);
        if !is_code {
            let mut t = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
            let mut content = HashMap::new();
            for j in 0u8..40 {
                let (k, v) = (left_pad(&[i as u8, j], 32), vec![i as u8, j, 7]);
                t.update(&k, &v);
                content.insert(k, v);
            }
            let root = t.commit(None);
            outer.update(&key, &root.0);
            inner.push((root, content));
        } else {
            let code = vec![0x60, i as u8, 0x60, 0x00, 0xf3];
            let h = quorum_common::keccak256(&code);
            outer.update(&key, &h.0);
            codes.insert(h, code);
        }
    }
    outer.commit(None);
    (triedb, outer, inner, codes)
}

/// Installs the callback + hook pair on a scheduler for the outer trie of `make_two_level_trie`.
fn two_level_sync(root: Hash, disk: &Arc<MemoryDb>, codes: &HashMap<Hash, Vec<u8>>) -> TrieSync {
    let pending: Arc<std::sync::Mutex<Vec<Registered>>> = Arc::default();
    let known_codes: Arc<HashSet<Hash>> = Arc::new(codes.keys().copied().collect());
    let (p, k) = (pending.clone(), known_codes);
    let callback: crate::sync::SyncCallback = Arc::new(move |_paths, path, value, parent| {
        let h = Hash::from_slice(value);
        let mut p = p.lock().unwrap();
        if k.contains(&h) {
            p.push(Registered::Code { hash: h, path: path.to_vec(), parent });
        } else {
            p.push(Registered::Sub { root: h, path: path.to_vec(), parent });
        }
        Ok(())
    });
    let mut sched = TrieSync::new(root, disk.clone(), Some(callback), new_bloom(disk));
    sched.after_children = Some(Arc::new(move |ts: &mut TrieSync| {
        for r in std::mem::take(&mut *pending.lock().unwrap()) {
            match r {
                Registered::Sub { root, path, parent } => ts.add_sub_trie(root, &path, parent, None),
                Registered::Code { hash, path, parent } => ts.add_code_entry(hash, &path, parent),
            }
        }
    }));
    sched
}

/// A node whose only child is a leaf (so `children` returns no requests) must not be committed
/// while the leaf callback registered a sub-trie or a code entry under it: without the hook the
/// "no requests and deps == 0" test would fire before the registration is visible.
#[test]
fn test_after_children_defers_parent_commit() {
    for is_code in [false, true] {
        let (src_db, mut outer, inner, codes) = make_two_level_trie(&[is_code]);
        assert_eq!((inner.len(), codes.len()), if is_code { (0, 1) } else { (1, 0) });
        let disk = Arc::new(MemoryDb::new());
        let mut sched = two_level_sync(outer.hash(), &disk, &codes);

        let (nodes, _, _) = sched.missing(10);
        assert_eq!(nodes, vec![outer.hash()]);
        sched.process(SyncResult { hash: nodes[0], data: node_data(&src_db, &nodes[0]) }).unwrap();

        // The outer root is still pending together with what hangs off it, and nothing may
        // have been committed yet.
        assert_eq!(sched.pending(), 2, "is_code={is_code}: root + registered entry");
        let batch = disk.new_batch();
        sched.commit_batch(&*batch).unwrap();
        batch.write().unwrap();
        assert!(disk.get(&outer.hash().0).is_err(), "outer root committed before its children");

        // Serve the registered entry; only then does the root go through.
        loop {
            let (nodes, _, codes_req) = sched.missing(100);
            if nodes.is_empty() && codes_req.is_empty() {
                break;
            }
            let mut results = vec![];
            for h in &nodes {
                results.push(SyncResult { hash: *h, data: node_data(&src_db, h) });
            }
            for h in &codes_req {
                results.push(SyncResult { hash: *h, data: codes[h].clone() });
            }
            process_all(&mut sched, results);
        }
        assert_eq!(sched.pending(), 0);
        commit_sched(&mut sched, &disk);
        assert!(disk.get(&outer.hash().0).is_ok());
        for (h, code) in &codes {
            assert_eq!(quorum_ethdb::rawdb::read_code(&*disk, h), *code);
        }
        let triedb = Database::new(disk.clone());
        for (root, content) in &inner {
            check_trie_contents(&triedb, *root, content);
        }
    }
}

/// Full two-level sync with many inner tries and codes: every inner trie and every code blob
/// arrives, and the destination passes the same consistency checks as the plain trie tests.
#[test]
fn test_after_children_two_level_sync() {
    let (src_db, mut outer, inner, codes) = make_two_level_trie(&(0..40).map(|i| i % 2 == 1).collect::<Vec<_>>());
    let disk = Arc::new(MemoryDb::new());
    let triedb = Database::new(disk.clone());
    let mut sched = two_level_sync(outer.hash(), &disk, &codes);

    loop {
        let (nodes, _, codes_req) = sched.missing(7);
        if nodes.is_empty() && codes_req.is_empty() {
            break;
        }
        let mut results = vec![];
        for h in &nodes {
            results.push(SyncResult { hash: *h, data: node_data(&src_db, h) });
        }
        for h in &codes_req {
            results.push(SyncResult { hash: *h, data: codes[h].clone() });
        }
        process_all(&mut sched, results);
        commit_sched(&mut sched, &disk);
    }
    assert_eq!(sched.pending(), 0);
    check_trie_consistency(&triedb, outer.hash()).unwrap();
    for (root, content) in &inner {
        check_trie_contents(&triedb, *root, content);
    }
    for (h, code) in &codes {
        assert_eq!(quorum_ethdb::rawdb::read_code(&*disk, h), *code);
    }
}

/// The hook also runs when a leaf callback fails after registering something: in Go the
/// registration (`AddSubTrie`) already took effect when the callback returned the error.
#[test]
fn test_after_children_runs_on_callback_error() {
    let (src_db, mut outer, _inner, _codes) = make_two_level_trie(&[true]);
    let disk = Arc::new(MemoryDb::new());
    let pending: Arc<std::sync::Mutex<Vec<Hash>>> = Arc::default();
    let p = pending.clone();
    let callback: crate::sync::SyncCallback = Arc::new(move |_paths, _path, value, _parent| {
        p.lock().unwrap().push(Hash::from_slice(value));
        Err("boom".into())
    });
    let mut sched = TrieSync::new(outer.hash(), disk.clone(), Some(callback), new_bloom(&disk));
    let root = outer.hash();
    sched.after_children = Some(Arc::new(move |ts: &mut TrieSync| {
        for h in std::mem::take(&mut *pending.lock().unwrap()) {
            ts.add_code_entry(h, &[], root);
        }
    }));
    let (nodes, _, _) = sched.missing(1);
    let err = sched.process(SyncResult { hash: nodes[0], data: node_data(&src_db, &nodes[0]) });
    assert!(matches!(err, Err(crate::sync::SyncError::Callback(_))), "got {err:?}");
    assert_eq!(sched.pending(), 2, "root + the entry registered before the callback failed");
}
