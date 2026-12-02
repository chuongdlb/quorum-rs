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
