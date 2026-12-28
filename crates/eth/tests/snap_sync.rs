//! Port of `eth/protocols/snap/sync_test.go`: the snap syncer against in-memory peers that
//! serve a prebuilt state and misbehave in the ways the Go tests do (slow, empty, unresponsive,
//! corrupt proofs and codes, capped responses, bloated proofs), plus the resume tests that Go
//! does not have (the persisted `syncProgress` is Go's JSON).

use quorum_common::{keccak256, Hash, U256};
use quorum_eth::protocols::snap::sync::{estimate_remaining_slots, Syncer, ACCOUNT_CONCURRENCY};
use quorum_eth::protocols::snap::{SyncPeer, TrieNodePathSet};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::rawdb;
use quorum_ethdb::{Database, KeyValueStore, KeyValueWriter};
use quorum_p2p::util::{BoxFuture, Signal};
use quorum_state::{Account, EMPTY_ROOT};
use quorum_trie::{Iterator as TrieIter, SecureTrie, Trie};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

fn init_log() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if std::env::var("SNAP_LOG").is_ok() {
            quorum_log::root().set_handler(quorum_log::stream_handler(std::io::stderr(), quorum_log::terminal_format(false)));
        }
    });
}

// ------------------------------------------------------------------------------------------
// the test peer

type SharedTrie = Arc<Mutex<Trie>>;

#[derive(Clone)]
struct Kv {
    k: Vec<u8>,
    v: Vec<u8>,
}

type AccountHandler = Arc<dyn Fn(&Arc<TestPeer>, u64, Hash, Hash, u64) + Send + Sync>;
type StorageHandler = Arc<dyn Fn(&Arc<TestPeer>, u64, Vec<Hash>, Vec<u8>, Vec<u8>, u64) + Send + Sync>;
type TrieHandler = Arc<dyn Fn(&Arc<TestPeer>, u64, Vec<TrieNodePathSet>) + Send + Sync>;
type CodeHandler = Arc<dyn Fn(&Arc<TestPeer>, u64, Vec<Hash>, u64) + Send + Sync>;

/// What the Go `*testing.T` does for the peers: collects errors and terminates the sync.
struct Ctx {
    cancel: Signal,
    errors: Mutex<Vec<String>>,
}

impl Ctx {
    fn new() -> Arc<Ctx> {
        init_log();
        Arc::new(Ctx { cancel: Signal::new(), errors: Mutex::new(Vec::new()) })
    }
    fn term(&self) {
        self.cancel.fire();
    }
    fn errorf(&self, msg: String) {
        self.errors.lock().unwrap().push(msg);
    }
}

struct TestPeer {
    id: String,
    ctx: Arc<Ctx>,
    remote: Mutex<Option<Arc<Syncer>>>,
    account_trie: Option<SharedTrie>,
    account_values: Vec<Kv>,
    storage_tries: HashMap<Hash, SharedTrie>,
    storage_values: HashMap<Hash, Vec<Kv>>,

    account_request_handler: AccountHandler,
    storage_request_handler: StorageHandler,
    trie_request_handler: TrieHandler,
    code_request_handler: CodeHandler,

    n_account_requests: AtomicUsize,
    n_storage_requests: AtomicUsize,
    n_bytecode_requests: AtomicUsize,
    n_trienode_requests: AtomicUsize,
}

impl TestPeer {
    fn new(id: &str, ctx: &Arc<Ctx>) -> TestPeer {
        TestPeer {
            id: id.to_string(),
            ctx: ctx.clone(),
            remote: Mutex::new(None),
            account_trie: None,
            account_values: Vec::new(),
            storage_tries: HashMap::new(),
            storage_values: HashMap::new(),
            account_request_handler: Arc::new(default_account_request_handler),
            storage_request_handler: Arc::new(default_storage_request_handler),
            trie_request_handler: Arc::new(default_trie_request_handler),
            code_request_handler: Arc::new(default_code_request_handler),
            n_account_requests: AtomicUsize::new(0),
            n_storage_requests: AtomicUsize::new(0),
            n_bytecode_requests: AtomicUsize::new(0),
            n_trienode_requests: AtomicUsize::new(0),
        }
    }

    fn remote(&self) -> Arc<Syncer> {
        self.remote.lock().unwrap().clone().expect("the peer is registered")
    }
}

/// A peer is shared between the syncer and the handler tasks.
#[derive(Clone)]
struct Peer(Arc<TestPeer>);

impl SyncPeer for Peer {
    fn id(&self) -> &str {
        &self.0.id
    }

    fn request_account_range(&self, id: u64, root: Hash, origin: Hash, limit: Hash, bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        let _ = root;
        self.0.n_account_requests.fetch_add(1, Ordering::SeqCst);
        let (p, h) = (self.0.clone(), self.0.account_request_handler.clone());
        tokio::spawn(async move { h(&p, id, origin, limit, bytes) });
        Box::pin(async { Ok(()) })
    }

    fn request_storage_ranges(&self, id: u64, _root: Hash, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        self.0.n_storage_requests.fetch_add(1, Ordering::SeqCst);
        let (p, h) = (self.0.clone(), self.0.storage_request_handler.clone());
        tokio::spawn(async move { h(&p, id, accounts, origin, limit, bytes) });
        Box::pin(async { Ok(()) })
    }

    fn request_byte_codes(&self, id: u64, hashes: Vec<Hash>, bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        self.0.n_bytecode_requests.fetch_add(1, Ordering::SeqCst);
        let (p, h) = (self.0.clone(), self.0.code_request_handler.clone());
        tokio::spawn(async move { h(&p, id, hashes, bytes) });
        Box::pin(async { Ok(()) })
    }

    fn request_trie_nodes(&self, id: u64, _root: Hash, paths: Vec<TrieNodePathSet>, _bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        self.0.n_trienode_requests.fetch_add(1, Ordering::SeqCst);
        let (p, h) = (self.0.clone(), self.0.trie_request_handler.clone());
        tokio::spawn(async move { h(&p, id, paths) });
        Box::pin(async { Ok(()) })
    }
}

/// Go `light.NodeSet`: proof nodes in insertion order, deduplicated.
#[derive(Default)]
struct NodeSet {
    nodes: Mutex<(Vec<Vec<u8>>, std::collections::HashSet<Vec<u8>>)>,
}

impl KeyValueWriter for NodeSet {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        let mut g = self.nodes.lock().unwrap();
        if g.1.insert(key.to_vec()) {
            g.0.push(value.to_vec());
        }
        Ok(())
    }
    fn delete(&self, _key: &[u8]) -> quorum_ethdb::Result<()> {
        Ok(())
    }
}

impl NodeSet {
    fn node_list(&self) -> Vec<Vec<u8>> {
        self.nodes.lock().unwrap().0.clone()
    }
}

const MAX_HASH: Hash = Hash([0xff; 32]);

fn prove(tr: &SharedTrie, key: &[u8], proof: &NodeSet) -> Result<(), String> {
    tr.lock().unwrap().prove(key, 0, proof).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------------------------------
// request handlers

/// Go `defaultTrieRequestHandler`: a well-behaving handler for trie healing requests.
fn default_trie_request_handler(t: &Arc<TestPeer>, request_id: u64, paths: Vec<TrieNodePathSet>) {
    let mut nodes: Vec<Vec<u8>> = Vec::new();
    for pathset in &paths {
        let pathset = &pathset.0;
        match pathset.len() {
            1 => match t.account_trie.as_ref().unwrap().lock().unwrap().try_get_node(&pathset[0]) {
                Ok((blob, _)) => nodes.push(blob.unwrap_or_default()),
                Err(_) => {}
            },
            _ => {
                let account = &t.storage_tries[&Hash::from_slice(&pathset[0])];
                for path in &pathset[1..] {
                    match account.lock().unwrap().try_get_node(path) {
                        Ok((blob, _)) => nodes.push(blob.unwrap_or_default()),
                        Err(_) => break,
                    }
                }
            }
        }
    }
    let _ = t.remote().on_trie_nodes(&t.id, request_id, nodes);
}

/// Go `defaultAccountRequestHandler`: a well-behaving handler for AccountRangeRequests.
fn default_account_request_handler(t: &Arc<TestPeer>, id: u64, origin: Hash, limit: Hash, cap: u64) {
    let (keys, vals, proofs) = create_account_request_response(t, origin, limit, cap);
    if let Err(e) = t.remote().on_accounts(&t.id, id, keys, vals, proofs) {
        t.ctx.errorf(format!("Remote side rejected our delivery: {e}"));
        t.ctx.term();
    }
}

fn create_account_request_response(t: &TestPeer, origin: Hash, mut limit: Hash, cap: u64) -> (Vec<Hash>, Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let (mut keys, mut vals) = (Vec::new(), Vec::new());
    let mut size = 0u64;
    if limit == Hash::default() {
        limit = MAX_HASH;
    }
    for entry in &t.account_values {
        if size > cap {
            break;
        }
        if origin.0[..] <= entry.k[..] {
            keys.push(Hash::from_slice(&entry.k));
            vals.push(entry.v.clone());
            size += (32 + entry.v.len()) as u64;
        }
        // If we've exceeded the request threshold, abort
        if entry.k[..] >= limit.0[..] {
            break;
        }
    }
    // Unless we send the entire trie, we need to supply proofs. Actually, we need to supply
    // proofs either way! This seems to be an implementation quirk in go-ethereum
    let proof = NodeSet::default();
    let tr = t.account_trie.as_ref().unwrap();
    if let Err(e) = prove(tr, &origin.0, &proof) {
        eprintln!("Could not prove inexistence of origin {origin:x}: {e}");
    }
    if let Some(last) = keys.last() {
        if let Err(e) = prove(tr, &last.0, &proof) {
            eprintln!("Could not prove last item: {e}");
        }
    }
    (keys, vals, proof.node_list())
}

/// Go `defaultStorageRequestHandler`: a well-behaving storage request handler.
fn default_storage_request_handler(t: &Arc<TestPeer>, request_id: u64, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, max: u64) {
    let (hashes, slots, proofs) = create_storage_request_response(t, &accounts, &origin, &limit, max);
    if let Err(e) = t.remote().on_storage(&t.id, request_id, hashes, slots, proofs) {
        t.ctx.errorf(format!("Remote side rejected our delivery: {e}"));
        t.ctx.term();
    }
}

fn get_code_by_hash(hash: &Hash) -> Vec<u8> {
    if *hash == keccak256(&[]) {
        return Vec::new();
    }
    for (i, h) in codehashes().iter().enumerate() {
        if h == hash {
            return vec![i as u8];
        }
    }
    Vec::new()
}

fn default_code_request_handler(t: &Arc<TestPeer>, id: u64, hashes: Vec<Hash>, _max: u64) {
    let bytecodes: Vec<Vec<u8>> = hashes.iter().map(get_code_by_hash).collect();
    if let Err(e) = t.remote().on_byte_codes(&t.id, id, bytecodes) {
        t.ctx.errorf(format!("Remote side rejected our delivery: {e}"));
        t.ctx.term();
    }
}

type StorageResponse = (Vec<Vec<Hash>>, Vec<Vec<Vec<u8>>>, Vec<Vec<u8>>);

fn create_storage_request_response(t: &TestPeer, accounts: &[Hash], origin: &[u8], limit: &[u8], max: u64) -> StorageResponse {
    let (mut hashes, mut slots, mut proofs) = (Vec::new(), Vec::new(), Vec::new());
    let mut size = 0u64;
    for account in accounts {
        // The first account might start from a different origin and end sooner
        let mut origin_hash = Hash::default();
        if !origin.is_empty() {
            origin_hash = bytes_to_hash(origin);
        }
        let mut limit_hash = MAX_HASH;
        if !limit.is_empty() {
            limit_hash = bytes_to_hash(limit);
        }
        let (mut keys, mut vals, mut abort) = (Vec::new(), Vec::new(), false);
        for entry in &t.storage_values[account] {
            if size >= max {
                abort = true;
                break;
            }
            if entry.k[..] < origin_hash.0[..] {
                continue;
            }
            keys.push(Hash::from_slice(&entry.k));
            vals.push(entry.v.clone());
            size += (32 + entry.v.len()) as u64;
            if entry.k[..] >= limit_hash.0[..] {
                break;
            }
        }
        hashes.push(keys.clone());
        slots.push(vals);

        // Generate the Merkle proofs for the first and last storage slot, but only if the
        // response was capped. If the entire storage trie included in the response, no need for
        // any proofs.
        if origin_hash != Hash::default() || abort {
            // If we're aborting, we need to prove the first and last item. This terminates the
            // response (and thus the loop)
            let proof = NodeSet::default();
            let st_trie = &t.storage_tries[account];

            // Here's a potential gotcha: when constructing the proof, we cannot use the
            // 'origin' slice directly, but must use the full 32-byte hash form.
            if let Err(e) = prove(st_trie, &origin_hash.0, &proof) {
                eprintln!("Could not prove inexistence of origin {origin_hash:x}: {e}");
            }
            if let Some(last) = keys.last() {
                if let Err(e) = prove(st_trie, &last.0, &proof) {
                    eprintln!("Could not prove last item: {e}");
                }
            }
            proofs.extend(proof.node_list());
            break;
        }
    }
    (hashes, slots, proofs)
}

/// Go `createStorageRequestResponseAlwaysProve`: tests a cornercase, where it always supplies
/// the proof for the last account, even if it is 'complete'.
fn create_storage_request_response_always_prove(t: &TestPeer, accounts: &[Hash], b_origin: &[u8], _b_limit: &[u8], max: u64) -> StorageResponse {
    let (mut hashes, mut slots, mut proofs) = (Vec::new(), Vec::new(), Vec::new());
    let mut size = 0u64;
    let max = max * 3 / 4;

    let mut origin = Hash::default();
    if !b_origin.is_empty() {
        origin = bytes_to_hash(b_origin);
    }
    let mut exit = false;
    for (i, account) in accounts.iter().enumerate() {
        let (mut keys, mut vals) = (Vec::new(), Vec::new());
        for entry in &t.storage_values[account] {
            if entry.k[..] < origin.0[..] {
                exit = true;
            }
            keys.push(Hash::from_slice(&entry.k));
            vals.push(entry.v.clone());
            size += (32 + entry.v.len()) as u64;
            if size > max {
                exit = true;
            }
        }
        if i == accounts.len() - 1 {
            exit = true;
        }
        hashes.push(keys.clone());
        slots.push(vals);

        if exit {
            // If we're aborting, we need to prove the first and last item. This terminates the
            // response (and thus the loop)
            let proof = NodeSet::default();
            let st_trie = &t.storage_tries[account];
            if let Err(e) = prove(st_trie, &origin.0, &proof) {
                eprintln!("Could not prove inexistence of origin {origin:x}: {e}");
            }
            if let Some(last) = keys.last() {
                if let Err(e) = prove(st_trie, &last.0, &proof) {
                    eprintln!("Could not prove last item: {e}");
                }
            }
            proofs.extend(proof.node_list());
            break;
        }
    }
    (hashes, slots, proofs)
}

fn bytes_to_hash(b: &[u8]) -> Hash {
    Hash::from_slice(b)
}

/// Go `emptyRequestAccountRangeFn`: rejects AccountRangeRequests.
fn empty_request_account_range_fn(t: &Arc<TestPeer>, request_id: u64, _origin: Hash, _limit: Hash, _cap: u64) {
    let _ = t.remote().on_accounts(&t.id, request_id, vec![], vec![], vec![]);
}

fn nonresponsive_account_handler(_t: &Arc<TestPeer>, _id: u64, _origin: Hash, _limit: Hash, _cap: u64) {}

fn empty_trie_request_handler(t: &Arc<TestPeer>, request_id: u64, _paths: Vec<TrieNodePathSet>) {
    let _ = t.remote().on_trie_nodes(&t.id, request_id, vec![]);
}

fn nonresponsive_trie_handler(_t: &Arc<TestPeer>, _id: u64, _paths: Vec<TrieNodePathSet>) {}

fn empty_storage_request_handler(t: &Arc<TestPeer>, request_id: u64, _accounts: Vec<Hash>, _origin: Vec<u8>, _limit: Vec<u8>, _max: u64) {
    let _ = t.remote().on_storage(&t.id, request_id, vec![], vec![], vec![]);
}

fn nonresponsive_storage_handler(_t: &Arc<TestPeer>, _id: u64, _accounts: Vec<Hash>, _origin: Vec<u8>, _limit: Vec<u8>, _max: u64) {}

fn proof_happy_storage_request_handler(t: &Arc<TestPeer>, request_id: u64, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, max: u64) {
    let (hashes, slots, proofs) = create_storage_request_response_always_prove(t, &accounts, &origin, &limit, max);
    if let Err(e) = t.remote().on_storage(&t.id, request_id, hashes, slots, proofs) {
        t.ctx.errorf(format!("Remote side rejected our delivery: {e}"));
        t.ctx.term();
    }
}

/// Go `corruptCodeRequestHandler`: sends back the hashes instead of the codes.
fn corrupt_code_request_handler(t: &Arc<TestPeer>, id: u64, hashes: Vec<Hash>, _max: u64) {
    let bytecodes: Vec<Vec<u8>> = hashes.iter().map(|h| h.0.to_vec()).collect();
    if t.remote().on_byte_codes(&t.id, id, bytecodes).is_err() {
        // Mimic the real-life handler, which drops a peer on errors
        let _ = t.remote().unregister(&t.id);
    }
}

fn capped_code_request_handler(t: &Arc<TestPeer>, id: u64, hashes: Vec<Hash>, _max: u64) {
    let bytecodes: Vec<Vec<u8>> = hashes[..1].iter().map(get_code_by_hash).collect();
    // Missing bytecode can be retrieved again, no error expected
    if let Err(e) = t.remote().on_byte_codes(&t.id, id, bytecodes) {
        t.ctx.errorf(format!("Remote side rejected our delivery: {e}"));
        t.ctx.term();
    }
}

/// Go `starvingStorageRequestHandler`: somewhat well-behaving storage handler, but it caps the
/// returned results to be very small.
fn starving_storage_request_handler(t: &Arc<TestPeer>, request_id: u64, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, _max: u64) {
    default_storage_request_handler(t, request_id, accounts, origin, limit, 500)
}

fn starving_account_request_handler(t: &Arc<TestPeer>, request_id: u64, origin: Hash, limit: Hash, _cap: u64) {
    default_account_request_handler(t, request_id, origin, limit, 500)
}

fn corrupt_account_request_handler(t: &Arc<TestPeer>, request_id: u64, origin: Hash, limit: Hash, cap: u64) {
    let (hashes, accounts, mut proofs) = create_account_request_response(t, origin, limit, cap);
    if !proofs.is_empty() {
        proofs.remove(0);
    }
    if t.remote().on_accounts(&t.id, request_id, hashes, accounts, proofs).is_err() {
        // Mimic the real-life handler, which drops a peer on errors
        let _ = t.remote().unregister(&t.id);
    }
}

/// Go `corruptStorageRequestHandler`: doesn't provide good proofs.
fn corrupt_storage_request_handler(t: &Arc<TestPeer>, request_id: u64, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, max: u64) {
    let (hashes, slots, mut proofs) = create_storage_request_response(t, &accounts, &origin, &limit, max);
    if !proofs.is_empty() {
        proofs.remove(0);
    }
    if t.remote().on_storage(&t.id, request_id, hashes, slots, proofs).is_err() {
        let _ = t.remote().unregister(&t.id);
    }
}

fn no_proof_storage_request_handler(t: &Arc<TestPeer>, request_id: u64, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, max: u64) {
    let (hashes, slots, _) = create_storage_request_response(t, &accounts, &origin, &limit, max);
    if t.remote().on_storage(&t.id, request_id, hashes, slots, vec![]).is_err() {
        let _ = t.remote().unregister(&t.id);
    }
}

// ------------------------------------------------------------------------------------------
// the source state

fn key32(i: u64) -> Vec<u8> {
    let mut key = vec![0u8; 32];
    key[..8].copy_from_slice(&i.to_le_bytes());
    key
}

fn codehashes() -> Vec<Hash> {
    (0u8..8).map(|i| keccak256(&[i])).collect()
}

/// Go `getCodeHash`: returns a pseudo-random code hash.
fn get_code_hash(i: u64) -> Vec<u8> {
    codehashes()[i as usize % 8].0.to_vec()
}

fn trim_left_zeroes(b: &[u8]) -> Vec<u8> {
    let n = b.iter().position(|x| *x != 0).unwrap_or(b.len());
    b[n..].to_vec()
}

fn account_rlp(nonce: u64, balance: u64, root: Hash, code_hash: Vec<u8>) -> Vec<u8> {
    quorum_rlp::encode(&Account { nonce, balance: U256::from(balance), root, code_hash })
}

fn sorted(mut entries: Vec<Kv>) -> Vec<Kv> {
    entries.sort_by(|a, b| a.k.cmp(&b.k));
    entries
}

fn new_trie(db: &Arc<quorum_trie::Database>) -> Trie {
    Trie::new(Hash::default(), db.clone()).unwrap()
}

fn mem_trie_db() -> Arc<quorum_trie::Database> {
    quorum_trie::Database::new(Arc::new(MemoryDb::new()))
}

struct Source {
    account_trie: SharedTrie,
    elems: Vec<Kv>,
    storage_tries: HashMap<Hash, SharedTrie>,
    storage_elems: HashMap<Hash, Vec<Kv>>,
}

impl Source {
    fn root(&self) -> Hash {
        self.account_trie.lock().unwrap().hash()
    }
}

/// Go `makeAccountTrieNoStorage`: spits out a trie, along with the leafs.
fn make_account_trie_no_storage(n: u64) -> Source {
    let db = mem_trie_db();
    let mut acc_trie = new_trie(&db);
    let mut entries = Vec::new();
    for i in 1..=n {
        let value = account_rlp(i, i, EMPTY_ROOT, get_code_hash(i));
        let key = key32(i);
        acc_trie.update(&key, &value);
        entries.push(Kv { k: key, v: value });
    }
    acc_trie.commit(None);
    Source { account_trie: Arc::new(Mutex::new(acc_trie)), elems: sorted(entries), storage_tries: HashMap::new(), storage_elems: HashMap::new() }
}

fn boundaries(concurrency: usize) -> Vec<Hash> {
    let mut out = Vec::new();
    let mut next = U256::ZERO;
    let c = U256::from(concurrency as u64);
    let step = U256::MAX / c + (U256::MAX % c + U256::from(1u64)) / c - U256::from(1u64);
    for i in 0..concurrency {
        let mut last = Hash(next.wrapping_add(step).to_be_bytes());
        if i == concurrency - 1 {
            last = MAX_HASH;
        }
        out.push(last);
        next = U256::from_be_bytes(last.0).wrapping_add(U256::from(1u64));
    }
    out
}

/// Go `makeBoundaryAccountTrie`: constructs an account trie. Instead of filling accounts
/// normally, this function will fill a few accounts which have boundary hash.
fn make_boundary_account_trie(n: u64) -> Source {
    let db = mem_trie_db();
    let mut tr = new_trie(&db);
    let mut entries = Vec::new();
    // Fill boundary accounts
    for (i, b) in boundaries(ACCOUNT_CONCURRENCY).iter().enumerate() {
        let value = account_rlp(0, i as u64, EMPTY_ROOT, get_code_hash(i as u64));
        tr.update(&b.0, &value);
        entries.push(Kv { k: b.0.to_vec(), v: value });
    }
    // Fill other accounts if required
    for i in 1..=n {
        let value = account_rlp(i, i, EMPTY_ROOT, get_code_hash(i));
        let key = key32(i);
        tr.update(&key, &value);
        entries.push(Kv { k: key, v: value });
    }
    tr.commit(None);
    Source { account_trie: Arc::new(Mutex::new(tr)), elems: sorted(entries), storage_tries: HashMap::new(), storage_elems: HashMap::new() }
}

/// Go `makeStorageTrieWithSeed`: fills a storage trie with n items, returning the trie and the
/// sorted entries. The seeds can be used to ensure that tries are unique.
fn make_storage_trie_with_seed(n: u64, seed: u64, db: &Arc<quorum_trie::Database>) -> (Trie, Vec<Kv>) {
    let mut tr = new_trie(db);
    let mut entries = Vec::new();
    for i in 1..=n {
        // store 'x' at slot 'x'
        let slot_value = key32(i + seed);
        let rlp_slot_value = quorum_rlp::encode(&trim_left_zeroes(&slot_value));

        let slot_key = key32(i);
        let key = keccak256(&slot_key);

        tr.update(&key.0, &rlp_slot_value);
        entries.push(Kv { k: key.0.to_vec(), v: rlp_slot_value });
    }
    tr.commit(None);
    (tr, sorted(entries))
}

/// Go `makeBoundaryStorageTrie`: constructs a storage trie. Instead of filling storage slots
/// normally, this function will fill a few slots which have boundary hash.
fn make_boundary_storage_trie(n: u64, db: &Arc<quorum_trie::Database>) -> (Trie, Vec<Kv>) {
    let mut tr = new_trie(db);
    let mut entries = Vec::new();
    // Fill boundary slots
    for key in boundaries(ACCOUNT_CONCURRENCY) {
        let val = vec![0xde, 0xad, 0xbe, 0xef];
        tr.update(&key.0, &val);
        entries.push(Kv { k: key.0.to_vec(), v: val });
    }
    // Fill other slots if required
    for i in 1..=n {
        let slot_key = key32(i);
        let key = keccak256(&slot_key);

        let slot_value = key32(i);
        let rlp_slot_value = quorum_rlp::encode(&trim_left_zeroes(&slot_value));

        tr.update(&key.0, &rlp_slot_value);
        entries.push(Kv { k: key.0.to_vec(), v: rlp_slot_value });
    }
    tr.commit(None);
    (tr, sorted(entries))
}

/// Go `makeAccountTrieWithStorageWithUniqueStorage`: creates an account trie where each
/// accounts has a unique storage set.
fn make_account_trie_with_unique_storage(accounts: u64, slots: u64, code: bool) -> Source {
    let db = mem_trie_db();
    let mut acc_trie = new_trie(&db);
    let mut entries = Vec::new();
    let (mut storage_tries, mut storage_entries) = (HashMap::new(), HashMap::new());
    // Create n accounts in the trie
    for i in 1..=accounts {
        let key = key32(i);
        let codehash = if code { get_code_hash(i) } else { keccak256(&[]).0.to_vec() };
        // Create a storage trie
        let (mut st_trie, st_entries) = make_storage_trie_with_seed(slots, i, &db);
        let st_root = st_trie.hash();
        st_trie.commit(None);
        let value = account_rlp(i, i, st_root, codehash);
        acc_trie.update(&key, &value);
        entries.push(Kv { k: key.clone(), v: value });

        storage_tries.insert(bytes_to_hash(&key), Arc::new(Mutex::new(st_trie)));
        storage_entries.insert(bytes_to_hash(&key), st_entries);
    }
    acc_trie.commit(None);
    Source { account_trie: Arc::new(Mutex::new(acc_trie)), elems: sorted(entries), storage_tries, storage_elems: storage_entries }
}

/// Go `makeAccountTrieWithStorage`: spits out a trie, along with the leafs.
fn make_account_trie_with_storage(accounts: u64, slots: u64, code: bool, boundary: bool) -> Source {
    let db = mem_trie_db();
    let mut acc_trie = new_trie(&db);
    let mut entries = Vec::new();
    let (mut storage_tries, mut storage_entries) = (HashMap::new(), HashMap::new());
    // Make a storage trie which we reuse for the whole lot
    let (mut st_trie, st_entries) = if boundary { make_boundary_storage_trie(slots, &db) } else { make_storage_trie_with_seed(slots, 0, &db) };
    let st_root = st_trie.hash();

    // Create n accounts in the trie
    st_trie.commit(None);
    let st_trie = Arc::new(Mutex::new(st_trie));
    for i in 1..=accounts {
        let key = key32(i);
        let codehash = if code { get_code_hash(i) } else { keccak256(&[]).0.to_vec() };
        let value = account_rlp(i, i, st_root, codehash);
        acc_trie.update(&key, &value);
        entries.push(Kv { k: key.clone(), v: value });
        // we reuse the same one for all accounts
        storage_tries.insert(bytes_to_hash(&key), st_trie.clone());
        storage_entries.insert(bytes_to_hash(&key), st_entries.clone());
    }
    acc_trie.commit(None);
    Source { account_trie: Arc::new(Mutex::new(acc_trie)), elems: sorted(entries), storage_tries, storage_elems: storage_entries }
}

/// Go `verifyTrie`: every account and storage slot of the synced state is reachable from the
/// root. Returns (accounts, slots).
fn verify_trie(kv: &Arc<MemoryDb>, root: Hash) -> (usize, usize) {
    let triedb = quorum_trie::Database::new(kv.clone() as Arc<dyn KeyValueStore>);
    let mut acc_trie = Trie::new(root, triedb.clone()).expect("the synced root is in the database");
    let (mut accounts, mut slots) = (0, 0);
    let mut acc_it = TrieIter::new(acc_trie.node_iterator(&[]));
    while acc_it.next() {
        let acc: Account = quorum_rlp::decode(&acc_it.value).expect("valid account");
        accounts += 1;
        if acc.root != EMPTY_ROOT {
            let mut store_trie = SecureTrie::new(acc.root, triedb.clone()).expect("the storage root is in the database");
            let mut store_it = TrieIter::new(store_trie.node_iterator(&[]));
            while store_it.next() {
                slots += 1;
            }
            assert!(store_it.err.is_none(), "storage iteration failed: {:?}", store_it.err);
        }
    }
    assert!(acc_it.err.is_none(), "account iteration failed: {:?}", acc_it.err);
    (accounts, slots)
}

// ------------------------------------------------------------------------------------------
// the harness

struct Harness {
    kv: Arc<MemoryDb>,
    syncer: Arc<Syncer>,
    peers: Vec<Arc<TestPeer>>,
    ctx: Arc<Ctx>,
}

impl Harness {
    /// Go `setupSyncer`.
    fn new(ctx: &Arc<Ctx>, peers: Vec<TestPeer>) -> Harness {
        let kv = Arc::new(MemoryDb::new());
        let db: Arc<dyn Database> = rawdb::new_database(kv.clone());
        Harness::with_db(ctx, kv, db, peers)
    }

    fn with_db(ctx: &Arc<Ctx>, kv: Arc<MemoryDb>, db: Arc<dyn Database>, peers: Vec<TestPeer>) -> Harness {
        let syncer = Syncer::new(db);
        let peers: Vec<Arc<TestPeer>> = peers.into_iter().map(Arc::new).collect();
        for p in &peers {
            syncer.register(Arc::new(Peer(p.clone()))).unwrap();
            *p.remote.lock().unwrap() = Some(syncer.clone());
        }
        Harness { kv, syncer, peers, ctx: ctx.clone() }
    }

    /// Runs the sync with a stall check (Go `checkStall`: a minute, then `term`).
    async fn sync(&self, root: Hash) -> Result<(), String> {
        let (syncer, cancel) = (self.syncer.clone(), self.ctx.cancel.clone());
        let handle = tokio::spawn(async move { syncer.sync(root, cancel).await });
        let r = match tokio::time::timeout(Duration::from_secs(60), handle).await {
            Ok(r) => r.expect("sync task").map_err(|e| e.to_string()),
            Err(_) => {
                self.ctx.term();
                Err("Sync stalled".to_string())
            }
        };
        r
    }

    fn assert_no_errors(&self) {
        let e = self.ctx.errors.lock().unwrap();
        assert!(e.is_empty(), "peer errors: {:?}", *e);
    }
}

fn mk_source(name: &str, ctx: &Arc<Ctx>, src: &Source) -> TestPeer {
    let mut p = TestPeer::new(name, ctx);
    p.account_trie = Some(src.account_trie.clone());
    p.account_values = src.elems.clone();
    p.storage_tries = src.storage_tries.clone();
    p.storage_values = src.storage_elems.clone();
    p
}

// ------------------------------------------------------------------------------------------
// the tests

/// Go `TestSyncBloatedProof`: a scenario where we provide only _one_ value, but also ship the
/// entire trie inside the proof. If the attack is successful, the remote side does not do any
/// follow-up requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_bloated_proof() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(100);

    let mut source = mk_source("source", &ctx, &src);
    let c2 = ctx.clone();
    source.account_request_handler = Arc::new(move |t: &Arc<TestPeer>, request_id, origin: Hash, limit: Hash, _cap| {
        let (mut keys, mut vals) = (Vec::new(), Vec::new());
        // The values
        for entry in &t.account_values {
            if entry.k[..] < origin.0[..] {
                continue;
            }
            if entry.k[..] > limit.0[..] {
                continue;
            }
            keys.push(Hash::from_slice(&entry.k));
            vals.push(entry.v.clone());
        }
        // The proofs
        let proof = NodeSet::default();
        let tr = t.account_trie.as_ref().unwrap();
        let _ = prove(tr, &origin.0, &proof);
        // The bloat: add proof of every single element
        for entry in &t.account_values {
            let _ = prove(tr, &entry.k, &proof);
        }
        // And remove one item from the elements
        if keys.len() > 2 {
            keys.remove(1);
            vals.remove(1);
        }
        if t.remote().on_accounts(&t.id, request_id, keys, vals, proof.node_list()).is_err() {
            // This is actually correct, signal to exit the test successfully
            c2.term();
        }
    });
    let h = Harness::new(&ctx, vec![source]);
    assert!(h.sync(src.root()).await.is_err(), "No error returned from incomplete/cancelled sync");
}

/// Go `TestSync`: a basic sync with one peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_basic() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(100);
    let h = Harness::new(&ctx, vec![mk_source("source", &ctx, &src)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncTinyTriePanic`: a basic sync with one peer, and a tiny trie. This caused a
/// panic within the prover.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_tiny_trie_panic() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(1);
    let h = Harness::new(&ctx, vec![mk_source("source", &ctx, &src)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestMultiSync`: a basic sync with multiple peers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_sync() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(100);
    let h = Harness::new(&ctx, vec![mk_source("sourceA", &ctx, &src), mk_source("sourceB", &ctx, &src)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncWithStorage`: basic sync using accounts + storage + code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_with_storage() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(3, 3000, true, false);
    let h = Harness::new(&ctx, vec![mk_source("sourceA", &ctx, &src)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    let (a, s) = verify_trie(&h.kv, src.root());
    assert_eq!((a, s), (3, 3 * 3000));
}

/// The peers of `TestMultiSyncManyUseless*`/`Unresponsive`: one good, three that do not serve
/// one kind of request.
fn useless_peers(ctx: &Arc<Ctx>, src: &Source, account: AccountHandler, storage: StorageHandler, trie: TrieHandler) -> Vec<TestPeer> {
    let mk = |name: &str, no_account: bool, no_storage: bool, no_trie_node: bool| {
        let mut p = mk_source(name, ctx, src);
        if !no_account {
            p.account_request_handler = account.clone();
        }
        if !no_storage {
            p.storage_request_handler = storage.clone();
        }
        if !no_trie_node {
            p.trie_request_handler = trie.clone();
        }
        p
    };
    vec![mk("full", true, true, true), mk("noAccounts", false, true, true), mk("noStorage", true, false, true), mk("noTrie", true, true, false)]
}

/// Go `TestMultiSyncManyUseless`: one good peer, and many which doesn't return anything
/// valuable at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_sync_many_useless() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(100, 3000, true, false);
    let peers = useless_peers(&ctx, &src, Arc::new(empty_request_account_range_fn), Arc::new(empty_storage_request_handler), Arc::new(empty_trie_request_handler));
    let h = Harness::new(&ctx, peers);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestMultiSyncManyUselessWithLowTimeout`: the timeout is very low, to increase the chance
/// of the timeout being triggered. This was previously a cause of panic, when a response
/// arrived simultaneously as a timeout was triggered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_sync_many_useless_with_low_timeout() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(100, 3000, true, false);
    let peers = useless_peers(&ctx, &src, Arc::new(empty_request_account_range_fn), Arc::new(empty_storage_request_handler), Arc::new(empty_trie_request_handler));
    let h = Harness::new(&ctx, peers);
    h.syncer.set_request_timeout(Duration::from_millis(1));
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestMultiSyncManyUnresponsive`: one good peer, and many which doesn't respond at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_sync_many_unresponsive() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(100, 3000, true, false);
    let peers = useless_peers(&ctx, &src, Arc::new(nonresponsive_account_handler), Arc::new(nonresponsive_storage_handler), Arc::new(nonresponsive_trie_handler));
    let h = Harness::new(&ctx, peers);
    h.syncer.set_request_timeout(Duration::from_millis(1));
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncBoundaryAccountTrie`: sync against a few normal peers, but the account trie has
/// a few boundary elements.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_boundary_account_trie() {
    let ctx = Ctx::new();
    let src = make_boundary_account_trie(3000);
    let h = Harness::new(&ctx, vec![mk_source("peer-a", &ctx, &src), mk_source("peer-b", &ctx, &src)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncNoStorageAndOneCappedPeer`: sync using accounts and no storage, where one peer
/// is consistently returning very small results.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_no_storage_and_one_capped_peer() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(3000);
    let mk = |name: &str, slow: bool| {
        let mut p = mk_source(name, &ctx, &src);
        if slow {
            p.account_request_handler = Arc::new(starving_account_request_handler);
        }
        p
    };
    let h = Harness::new(&ctx, vec![mk("nice-a", false), mk("nice-b", false), mk("nice-c", false), mk("capped", true)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncNoStorageAndOneCodeCorruptPeer`: one peer which doesn't deliver code requests
/// properly. One is capped, one is corrupt. If we don't use a capped one, there's a 50% chance
/// that the full set of codes requested are sent only to the non-corrupt peer, which delivers
/// everything in one go, and makes the test moot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_no_storage_and_one_code_corrupt_peer() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(3000);
    let mk = |name: &str, code_fn: CodeHandler| {
        let mut p = mk_source(name, &ctx, &src);
        p.code_request_handler = code_fn;
        p
    };
    let h = Harness::new(&ctx, vec![mk("capped", Arc::new(capped_code_request_handler)), mk("corrupt", Arc::new(corrupt_code_request_handler))]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncNoStorageAndOneAccountCorruptPeer`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_no_storage_and_one_account_corrupt_peer() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(3000);
    let mk = |name: &str, acc_fn: AccountHandler| {
        let mut p = mk_source(name, &ctx, &src);
        p.account_request_handler = acc_fn;
        p
    };
    let h = Harness::new(&ctx, vec![mk("capped", Arc::new(default_account_request_handler)), mk("corrupt", Arc::new(corrupt_account_request_handler))]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncNoStorageAndOneCodeCappedPeer`: one peer which delivers code hashes one by one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_no_storage_and_one_code_capped_peer() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(3000);
    // Count how many times it's invoked. Remember, there are only 8 unique hashes, so it
    // shouldn't be more than that
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let mut p = mk_source("capped", &ctx, &src);
    p.code_request_handler = Arc::new(move |t: &Arc<TestPeer>, id, hashes: Vec<Hash>, max| {
        c.fetch_add(1, Ordering::SeqCst);
        capped_code_request_handler(t, id, hashes, max)
    });
    let h = Harness::new(&ctx, vec![p]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    // There are only 8 unique hashes, and 3K accounts. However, the code deduplication is per
    // request batch. If it were a perfect global dedup, we would expect only 8 requests. If
    // there were no dedup, there would be 3k requests. We expect somewhere below 100 requests
    // for these 8 unique hashes.
    let n = counter.load(Ordering::SeqCst);
    assert!(n <= 100, "Error, expected < 100 invocations, got {n}");
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncBoundaryStorageTrie`: sync against a few normal peers, but the storage trie has
/// a few boundary elements.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_boundary_storage_trie() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(10, 1000, false, true);
    let h = Harness::new(&ctx, vec![mk_source("peer-a", &ctx, &src), mk_source("peer-b", &ctx, &src)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncWithStorageAndOneCappedPeer`: sync using accounts + storage, where one peer is
/// consistently returning very small results.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_with_storage_and_one_capped_peer() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(300, 1000, false, false);
    let mk = |name: &str, slow: bool| {
        let mut p = mk_source(name, &ctx, &src);
        if slow {
            p.storage_request_handler = Arc::new(starving_storage_request_handler);
        }
        p
    };
    let h = Harness::new(&ctx, vec![mk("nice-a", false), mk("slow", true)]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncWithStorageAndCorruptPeer`: sync using accounts + storage, where one peer is
/// sometimes sending bad proofs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_with_storage_and_corrupt_peer() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(100, 3000, true, false);
    let mk = |name: &str, handler: StorageHandler| {
        let mut p = mk_source(name, &ctx, &src);
        p.storage_request_handler = handler;
        p
    };
    let h = Harness::new(
        &ctx,
        vec![
            mk("nice-a", Arc::new(default_storage_request_handler)),
            mk("nice-b", Arc::new(default_storage_request_handler)),
            mk("nice-c", Arc::new(default_storage_request_handler)),
            mk("corrupt", Arc::new(corrupt_storage_request_handler)),
        ],
    );
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncWithStorageAndNonProvingPeer`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_with_storage_and_non_proving_peer() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(100, 3000, true, false);
    let mk = |name: &str, handler: StorageHandler| {
        let mut p = mk_source(name, &ctx, &src);
        p.storage_request_handler = handler;
        p
    };
    let h = Harness::new(
        &ctx,
        vec![
            mk("nice-a", Arc::new(default_storage_request_handler)),
            mk("nice-b", Arc::new(default_storage_request_handler)),
            mk("nice-c", Arc::new(default_storage_request_handler)),
            mk("corrupt", Arc::new(no_proof_storage_request_handler)),
        ],
    );
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncWithStorageMisbehavingProve`: basic sync using accounts + storage + code,
/// against a peer who insists on delivering full storage sets _and_ proofs. This triggered an
/// error, where the recipient erroneously clipped the boundary nodes, but did not mark the
/// account for healing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_with_storage_misbehaving_prove() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_unique_storage(10, 30, false);
    let mut p = mk_source("sourceA", &ctx, &src);
    p.storage_request_handler = Arc::new(proof_happy_storage_request_handler);
    let h = Harness::new(&ctx, vec![p]);
    h.sync(src.root()).await.expect("sync failed");
    h.assert_no_errors();
    verify_trie(&h.kv, src.root());
}

/// Go `TestSyncAccountPerformance`: how efficient the snap algo is at minimizing state healing.
/// The account concurrency 1 _should_ result in the range root to become correct, and there
/// should be no healing needed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_account_performance() {
    let ctx = Ctx::new();
    let src = make_account_trie_no_storage(100);
    let h = Harness::new(&ctx, vec![mk_source("source", &ctx, &src)]);
    h.syncer.set_account_concurrency(1);
    h.sync(src.root()).await.expect("sync failed");
    verify_trie(&h.kv, src.root());
    // The trie root will always be requested, since it is added when the snap sync cycle
    // starts. When popping the queue, we do not look it up again. Doing so would bring this
    // number down to zero in this artificial testcase, but only add extra IO for no reason in
    // practice.
    assert_eq!(h.peers[0].n_trienode_requests.load(Ordering::SeqCst), 1, "trie node heal requests wrong");
}

/// Go `TestSlotEstimation`.
#[test]
fn slot_estimation() {
    let h = |s: &str| Hash::from_slice(&hex::decode(s).unwrap());
    let cases: Vec<(Hash, usize, u64)> = vec![
        // Half the space
        (h("7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"), 100, 100),
        // 1 / 16th
        (h("0fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"), 100, 1500),
        // Bit more than 1 / 16th
        (h("1000000000000000000000000000000000000000000000000000000000000000"), 100, 1499),
        // Almost everything
        (h("f000000000000000000000000000000000000000000000000000000000000000"), 100, 6),
        // Almost nothing -- should lead to error
        (h("0000000000000000000000000000000000000000000000000000000000000001"), 1, 0),
        // Nothing -- should lead to error
        (Hash::default(), 100, 0),
    ];
    for (i, (last, count, want)) in cases.into_iter().enumerate() {
        let have = estimate_remaining_slots(count, last).unwrap_or(0);
        assert_eq!(have, want, "test {i}");
    }
}

// ------------------------------------------------------------------------------------------
// the persisted progress (rule 10: the database is readable both ways)

fn status_json(db: &Arc<dyn Database>) -> serde_json::Value {
    let raw = rawdb::read_snapshot_sync_status(&**db);
    assert!(!raw.is_empty(), "no sync status was persisted");
    serde_json::from_slice(&raw).expect("the status is JSON")
}

fn is_go_hash(v: &serde_json::Value) -> bool {
    v.as_str().map_or(false, |s| s.len() == 66 && s.starts_with("0x") && s[2..].bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
}

/// The status written by the syncer has the shape of Go's `json.Marshal(syncProgress)`: the
/// exported fields in declaration order, hashes as `0x` strings, byte counters as plain
/// numbers, `SubTasks` keyed by the account hash.
fn assert_go_shape(raw: &[u8]) {
    let text = std::str::from_utf8(raw).unwrap();
    let v: serde_json::Value = serde_json::from_str(text).unwrap();
    let obj = v.as_object().unwrap();
    let order = [
        "Tasks", "AccountSynced", "AccountBytes", "BytecodeSynced", "BytecodeBytes", "StorageSynced", "StorageBytes", "TrienodeHealSynced", "TrienodeHealBytes", "TrienodeHealDups",
        "TrienodeHealNops", "BytecodeHealSynced", "BytecodeHealBytes", "BytecodeHealDups", "BytecodeHealNops",
    ];
    let mut at = 0;
    for name in order {
        let pos = text.find(&format!("\"{name}\":")).unwrap_or_else(|| panic!("{name} is missing in {text}"));
        assert!(pos >= at, "{name} is out of order in {text}");
        at = pos;
        assert!(obj.contains_key(name));
        if name != "Tasks" {
            let n = &obj[name];
            assert!(n.is_u64(), "{name} is not a plain integer: {n}");
        }
    }
    assert_eq!(obj.len(), order.len(), "unexpected fields: {text}");
    for t in obj["Tasks"].as_array().unwrap() {
        let t = t.as_object().unwrap();
        assert_eq!(t.keys().cloned().collect::<Vec<_>>(), vec!["Last", "Next", "SubTasks"], "{text}"); // serde sorts the keys
        assert!(is_go_hash(&t["Next"]) && is_go_hash(&t["Last"]));
        let st = t["SubTasks"].as_object().expect("SubTasks is an object, never null");
        for (account, list) in st {
            assert!(is_go_hash(&serde_json::Value::String(account.clone())));
            for s in list.as_array().unwrap() {
                assert!(is_go_hash(&s["Next"]) && is_go_hash(&s["Last"]));
                assert_eq!(s.as_object().unwrap().len(), 2);
            }
        }
    }
    // the tasks of `Tasks` are written with Next before Last before SubTasks, like Go's struct
    if let Some(p) = text.find("\"Next\"") {
        assert!(text[p..].find("\"Last\"").unwrap() < text[p..].find("\"SubTasks\"").unwrap_or(usize::MAX));
    }
}

/// A sync that is cancelled in the middle of a large contract's storage leaves Go's JSON behind
/// (including the `SubTasks` of the chunked contract); a new syncer on the same database resumes
/// from it and completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_sync_persists_go_json_and_resumes() {
    let ctx = Ctx::new();
    // 3 contracts with 3000 slots: a response is capped by the request size, so the contracts
    // are chunked into subtasks
    let src = make_account_trie_with_storage(3, 3000, true, false);

    // The first run is cancelled while a chunked contract's storage is in progress: the
    // initial range request is answered (which splits the contract into subtasks), and the
    // first subtask request is never answered. Request numbering alone would depend on when
    // the answers are processed relative to the cancellation, so key on the subtask request
    // (it carries a 32-byte origin; whole-account range requests do not).
    let (c, cx) = (Arc::new(AtomicUsize::new(0)), ctx.clone());
    let mut p = mk_source("first", &ctx, &src);
    p.storage_request_handler = Arc::new(move |t: &Arc<TestPeer>, id, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, max| {
        if !origin.is_empty() {
            c.fetch_add(1, Ordering::SeqCst);
            cx.term();
            return; // never answers, the sync is cancelled
        }
        default_storage_request_handler(t, id, accounts, origin, limit, max)
    });
    let kv = Arc::new(MemoryDb::new());
    let db: Arc<dyn Database> = rawdb::new_database(kv.clone());
    let h = Harness::with_db(&ctx, kv.clone(), db.clone(), vec![p]);
    let r = h.sync(src.root()).await;
    assert_eq!(r.unwrap_err(), "sync cancelled");

    // Go's encoding/json shape, with a chunked contract in there
    let raw = rawdb::read_snapshot_sync_status(&*db);
    assert_go_shape(&raw);
    let status = status_json(&db);
    let tasks = status["Tasks"].as_array().unwrap();
    assert!(!tasks.is_empty());
    let chunked: usize = tasks.iter().map(|t| t["SubTasks"].as_object().unwrap().len()).sum();
    assert!(chunked > 0, "no large contract was in progress: {status}");
    assert!(status["AccountSynced"].as_u64().unwrap() > 0);
    assert!(status["StorageSynced"].as_u64().unwrap() > 0);

    // the second run with a well behaving peer resumes and completes
    let ctx2 = Ctx::new();
    let h2 = Harness::with_db(&ctx2, kv.clone(), db.clone(), vec![mk_source("second", &ctx2, &src)]);
    h2.sync(src.root()).await.expect("resumed sync failed");
    h2.assert_no_errors();
    let (a, s) = verify_trie(&kv, src.root());
    assert_eq!((a, s), (3, 3 * 3000));
    // the finished sync persists an empty task list
    let done = status_json(&db);
    assert!(done["Tasks"].as_array().unwrap().is_empty());
    assert_go_shape(&rawdb::read_snapshot_sync_status(&*db));
    // and a further sync of the same root has nothing to do
    let h3 = Harness::with_db(&Ctx::new(), kv.clone(), db.clone(), vec![]);
    h3.sync(src.root()).await.expect("completed sync repeats");
}

/// A status as Go writes it (`json.Marshal` of `syncProgress`, with float formatted byte
/// counters and a chunked contract) is read and resumed: the first 12 account tasks are done,
/// the 13th is half done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn go_written_status_is_resumed() {
    let ctx = Ctx::new();
    let src = make_account_trie_with_storage(3, 3000, true, false);
    let acc = |i: u64| key32(i);
    let chunks = boundaries(ACCOUNT_CONCURRENCY);
    let hex = |h: &Hash| format!("0x{}", hex::encode(h.0));
    let mut tasks = Vec::new();
    let mut next = U256::ZERO;
    for (i, last) in chunks.iter().enumerate() {
        if i >= 12 {
            let mut start = Hash(next.to_be_bytes());
            if i == 12 {
                // half done: the markers of the accounts before the first contract are in
                start = Hash(next.wrapping_add(U256::from(1u64) << 200).to_be_bytes());
            }
            tasks.push(format!("{{\"Next\":\"{}\",\"Last\":\"{}\",\"SubTasks\":{{}}}}", hex(&start), hex(last)));
        }
        next = U256::from_be_bytes(last.0).wrapping_add(U256::from(1u64));
    }
    let _ = acc;
    let json = format!(
        "{{\"Tasks\":[{}],\"AccountSynced\":1234,\"AccountBytes\":98765.5,\"BytecodeSynced\":4,\"BytecodeBytes\":1e3,\"StorageSynced\":0,\"StorageBytes\":0,\"TrienodeHealSynced\":0,\"TrienodeHealBytes\":0,\"TrienodeHealDups\":0,\"TrienodeHealNops\":0,\"BytecodeHealSynced\":0,\"BytecodeHealBytes\":0,\"BytecodeHealDups\":0,\"BytecodeHealNops\":0}}",
        tasks.join(",")
    );
    let kv = Arc::new(MemoryDb::new());
    let db: Arc<dyn Database> = rawdb::new_database(kv.clone());
    rawdb::write_snapshot_sync_status(&*db, json.as_bytes());

    let h = Harness::with_db(&ctx, kv.clone(), db.clone(), vec![mk_source("source", &ctx, &src)]);
    // the accounts of the source are in the 1st chunk: the resumed sync asks the 4 remaining
    // chunks (the heal phase brings in the rest of the state)
    h.sync(src.root()).await.expect("resumed sync failed");
    h.assert_no_errors();
    assert_eq!(h.peers[0].n_account_requests.load(Ordering::SeqCst), 4, "only the 4 unfinished chunks are requested");
    verify_trie(&kv, src.root());
    let status = status_json(&db);
    assert!(status["Tasks"].as_array().unwrap().is_empty());
    assert_eq!(status["AccountSynced"].as_u64().unwrap(), 1234 + 0, "the counters of the Go status carry on");
}
