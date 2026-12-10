//! Port of `trie/sync.go`: the state trie synchronisation scheduler.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use quorum_common::prque::Prque;
use quorum_common::Hash;
use quorum_ethdb::rawdb;
use quorum_ethdb::{KeyValueReader, KeyValueWriter};

use crate::encoding::{hex_to_compact, hex_to_keybytes, has_term};
use crate::node::{decode_node, Node};
use crate::sync_bloom::SyncBloom;
use crate::trie::{LeafError, EMPTY_ROOT, EMPTY_STATE};

/// Errors of [`Sync::process`] (Go `ErrNotRequested`, `ErrAlreadyProcessed`, decoding and
/// callback errors).
#[derive(Debug)]
pub enum SyncError {
    /// Go `ErrNotRequested`: returned by the trie sync when it's requested to process a node
    /// it did not request.
    NotRequested,
    /// Go `ErrAlreadyProcessed`: returned by the trie sync when it's requested to process a
    /// node it already processed previously.
    AlreadyProcessed,
    Decode(crate::node::DecodeError),
    Callback(LeafError),
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::NotRequested => f.write_str("not requested"),
            SyncError::AlreadyProcessed => f.write_str("already processed"),
            SyncError::Decode(e) => e.fmt(f),
            SyncError::Callback(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SyncError {}

/// The maximum number of pending trie nodes per depth. The role of this value is to limit the
/// number of trie nodes that get expanded in memory if the node was configured with a
/// significant number of peers.
const MAX_FETCHES_PER_DEPTH: i64 = 16384;

/// Callback invoked if a leaf node is reached on a synced branch (Go `LeafCallback` as stored
/// by the sync requests).
pub type SyncCallback = Arc<dyn Fn(&[Vec<u8>], &[u8], &[u8], Hash) -> Result<(), LeafError> + Send + Sync>;

/// Go `request`: represents a scheduled or already in-flight state retrieval request.
struct Request {
    /// Merkle path leading to this node for prioritization
    path: Vec<u8>,
    /// Hash of the node data content to retrieve
    hash: Hash,
    /// Data content of the node, cached until all subtrees complete
    data: Mutex<Option<Vec<u8>>>,
    /// Whether this is a code entry
    code: bool,
    /// Parent state nodes referencing this entry (notify all upon completion)
    parents: Mutex<Vec<Arc<Request>>>,
    /// Number of dependencies before allowed to commit this node
    deps: AtomicI64,
    /// Callback to invoke if a leaf node it reached on this branch
    callback: Option<SyncCallback>,
}

/// Go `SyncPath`: a path tuple identifying a particular trie node either in a single trie
/// (account) or a layered trie (account -> storage).
///
/// Content wise the tuple either has 1 element if it addresses a node in a single trie or 2
/// elements if it addresses a node in a stacked trie.
///
/// To support aiming arbitrary trie nodes, the path needs to support odd nibble lengths. To
/// avoid transferring expanded hex form over the network, the last part of the tuple (which
/// needs to index into the middle of a trie) is compact encoded. In case of a 2-tuple, the
/// first item is always 32 bytes so that is simple binary encoded.
///
/// Examples:
///   - Path 0x9  -> {0x19}
///   - Path 0x99 -> {0x0099}
///   - Path 0x01234567890123456789012345678901012345678901234567890123456789019  ->
///     {0x0123456789012345678901234567890101234567890123456789012345678901, 0x19}
///   - Path 0x012345678901234567890123456789010123456789012345678901234567890199 ->
///     {0x0123456789012345678901234567890101234567890123456789012345678901, 0x0099}
pub type SyncPath = Vec<Vec<u8>>;

/// Go `newSyncPath`: converts an expanded trie path from nibble form into a compact version
/// that can be sent over the network.
pub fn new_sync_path(path: &[u8]) -> SyncPath {
    // If the hash is from the account trie, append a single item, if it is from the a storage
    // trie, append a tuple. Note, the length 64 is clashing between account leaf and storage
    // root. It's fine though because having a trie node at 64 depth means a hash collision was
    // found and we're long dead.
    if path.len() < 64 {
        return vec![hex_to_compact(path)];
    }
    vec![hex_to_keybytes(&path[..64]), hex_to_compact(&path[64..])]
}

/// Go `SyncResult`: a response with requested data along with it's hash.
pub struct SyncResult {
    /// Hash of the originally unknown trie node
    pub hash: Hash,
    /// Data content of the retrieved node
    pub data: Vec<u8>,
}

/// Go `syncMemBatch`: an in-memory buffer of successfully downloaded but not yet persisted
/// data items.
#[derive(Default)]
struct SyncMemBatch {
    /// In-memory membatch of recently completed nodes
    nodes: HashMap<Hash, Vec<u8>>,
    /// In-memory membatch of recently completed codes
    codes: HashMap<Hash, Vec<u8>>,
}

/// Go `Sync` (named `TrieSync` here because `Sync` is a std marker trait): the main state trie synchronisation scheduler, which provides yet unknown trie
/// hashes to retrieve, accepts node data associated with said hashes and reconstructs the trie
/// step by step until all is done.
pub struct TrieSync {
    /// Persistent database to check for existing entries
    database: Arc<dyn KeyValueReader + Send + Sync>,
    /// Memory buffer to avoid frequent database writes
    membatch: SyncMemBatch,
    /// Pending requests pertaining to a trie node hash
    node_reqs: HashMap<Hash, Arc<Request>>,
    /// Pending requests pertaining to a code hash
    code_reqs: HashMap<Hash, Arc<Request>>,
    /// Priority queue with the pending requests
    queue: Prque<Hash>,
    /// Number of active fetches per trie node depth
    fetches: HashMap<i64, i64>,
    /// Bloom filter for fast state existence checks
    bloom: Option<Arc<SyncBloom>>,
    /// Rust-only hook, run by `process` right after the children of a node have been
    /// examined (so after every leaf callback of that node has run) and before the node's
    /// commit decision. Go's leaf callback closes over the `*Sync` and calls `AddSubTrie` /
    /// `AddCodeEntry` directly while `children` runs; a Rust callback cannot borrow the
    /// scheduler it is called from, so it records what it wants registered and this hook
    /// replays it through `add_sub_trie` / `add_code_entry`. The requested node is still in
    /// `node_reqs` at that point, exactly as in Go, so it can be named as the parent.
    pub after_children: Option<AfterChildren>,
}

/// Type of [`TrieSync::after_children`].
pub type AfterChildren = Arc<dyn Fn(&mut TrieSync) + Send + Sync>;

impl TrieSync {
    /// Go `NewSync`: creates a new trie data download scheduler.
    pub fn new(
        root: Hash,
        database: Arc<dyn KeyValueReader + Send + Sync>,
        callback: Option<SyncCallback>,
        bloom: Option<Arc<SyncBloom>>,
    ) -> TrieSync {
        let mut ts = TrieSync {
            database,
            membatch: SyncMemBatch::default(),
            node_reqs: HashMap::new(),
            code_reqs: HashMap::new(),
            queue: Prque::new(None),
            fetches: HashMap::new(),
            bloom,
            after_children: None,
        };
        ts.add_sub_trie(root, &[], Hash::ZERO, callback);
        ts
    }

    /// Go `AddSubTrie`: registers a new trie to the sync code, rooted at the designated parent.
    pub fn add_sub_trie(&mut self, root: Hash, path: &[u8], parent: Hash, callback: Option<SyncCallback>) {
        // Short circuit if the trie is empty or already known
        if root == EMPTY_ROOT {
            return;
        }
        if self.membatch.nodes.contains_key(&root) {
            return;
        }
        if self.bloom.as_ref().map_or(true, |b| b.contains(&root.0)) {
            // Bloom filter says this might be a duplicate, double check. If database says
            // yes, then at least the trie node is present and we hold the assumption that
            // it's NOT legacy contract code.
            let blob = rawdb::read_trie_node(&*self.database, &root);
            if !blob.is_empty() {
                return;
            }
            // False positive, bump fault meter (metrics are not ported)
        }
        // Assemble the new sub-trie sync request
        let req = Request {
            path: path.to_vec(),
            hash: root,
            data: Mutex::new(None),
            code: false,
            parents: Mutex::new(Vec::new()),
            deps: AtomicI64::new(0),
            callback,
        };
        // If this sub-trie has a designated parent, link them together
        if parent != Hash::ZERO {
            let Some(ancestor) = self.node_reqs.get(&parent) else {
                panic!("sub-trie ancestor not found: {}", hex::encode(parent.0));
            };
            ancestor.deps.fetch_add(1, Ordering::SeqCst);
            req.parents.lock().unwrap().push(ancestor.clone());
        }
        self.schedule(req);
    }

    /// Go `AddCodeEntry`: schedules the direct retrieval of a contract code that should not be
    /// interpreted as a trie node, but rather accepted and stored into the database as is.
    pub fn add_code_entry(&mut self, hash: Hash, path: &[u8], parent: Hash) {
        // Short circuit if the entry is empty or already known
        if hash == EMPTY_STATE {
            return;
        }
        if self.membatch.codes.contains_key(&hash) {
            return;
        }
        if self.bloom.as_ref().map_or(true, |b| b.contains(&hash.0)) {
            // Bloom filter says this might be a duplicate, double check. If database says yes,
            // the blob is present for sure. Note we only check the existence with new code
            // scheme, fast sync is expected to run with a fresh new node. Even there exists
            // the code with legacy format, fetch and store with new scheme anyway.
            if !rawdb::read_code_with_prefix(&*self.database, &hash).is_empty() {
                return;
            }
            // False positive, bump fault meter (metrics are not ported)
        }
        // Assemble the new sub-trie sync request
        let req = Request {
            path: path.to_vec(),
            hash,
            data: Mutex::new(None),
            code: true,
            parents: Mutex::new(Vec::new()),
            deps: AtomicI64::new(0),
            callback: None,
        };
        // If this sub-trie has a designated parent, link them together
        if parent != Hash::ZERO {
            // the parent of codereq can ONLY be nodereq
            let Some(ancestor) = self.node_reqs.get(&parent) else {
                panic!("raw-entry ancestor not found: {}", hex::encode(parent.0));
            };
            ancestor.deps.fetch_add(1, Ordering::SeqCst);
            req.parents.lock().unwrap().push(ancestor.clone());
        }
        self.schedule(req);
    }

    /// Go `Missing`: retrieves the known missing nodes from the trie for retrieval. To aid both
    /// eth/6x style fast sync and snap/1x style state sync, the paths of trie nodes are
    /// returned too, as well as separate hash list for codes.
    pub fn missing(&mut self, max: usize) -> (Vec<Hash>, Vec<SyncPath>, Vec<Hash>) {
        let mut node_hashes = Vec::new();
        let mut node_paths = Vec::new();
        let mut code_hashes = Vec::new();
        while !self.queue.is_empty() && (max == 0 || node_hashes.len() + code_hashes.len() < max) {
            // Retrieve the next item in line
            let (_, prio) = self.queue.peek();

            // If we have too many already-pending tasks for this depth, throttle
            let depth = prio >> 56;
            if self.fetches.get(&depth).copied().unwrap_or(0) > MAX_FETCHES_PER_DEPTH {
                break;
            }
            // Item is allowed to be scheduled, add it to the task list
            let (hash, _) = self.queue.pop();
            *self.fetches.entry(depth).or_insert(0) += 1;

            if let Some(req) = self.node_reqs.get(&hash) {
                node_hashes.push(hash);
                node_paths.push(new_sync_path(&req.path));
            } else {
                code_hashes.push(hash);
            }
        }
        (node_hashes, node_paths, code_hashes)
    }

    /// Go `Process`: injects the received data for requested item. Note it can happen that the
    /// single response commits two pending requests (e.g. there are two requests one for code
    /// and one for node but the hash is same). In this case the second response for the same
    /// hash will be treated as "non-requested" item or "already-processed" item but there is
    /// no downside.
    pub fn process(&mut self, result: SyncResult) -> Result<(), SyncError> {
        // If the item was not requested either for code or node, bail out
        if !self.node_reqs.contains_key(&result.hash) && !self.code_reqs.contains_key(&result.hash) {
            return Err(SyncError::NotRequested);
        }
        // There is an pending code request for this data, commit directly
        let mut filled = false;
        if let Some(req) = self.code_reqs.get(&result.hash).cloned() {
            if req.data.lock().unwrap().is_none() {
                filled = true;
                *req.data.lock().unwrap() = Some(result.data.clone());
                self.commit(&req);
            }
        }
        // There is an pending node request for this data, fill it.
        if let Some(req) = self.node_reqs.get(&result.hash).cloned() {
            if req.data.lock().unwrap().is_none() {
                filled = true;
                // Decode the node data content and update the request
                let node = decode_node(Some(&result.hash), &result.data).map_err(SyncError::Decode)?;
                *req.data.lock().unwrap() = Some(result.data);

                // Create and schedule a request for all the children nodes
                // (the hook also runs when a callback failed: Go keeps whatever the callback
                // registered before it returned the error)
                let requests = self.children(&req, &node);
                if let Some(hook) = self.after_children.clone() {
                    hook(self);
                }
                let requests = requests?;
                if requests.is_empty() && req.deps.load(Ordering::SeqCst) == 0 {
                    self.commit(&req);
                } else {
                    req.deps.fetch_add(requests.len() as i64, Ordering::SeqCst);
                    for child in requests {
                        self.schedule(child);
                    }
                }
            }
        }
        if !filled {
            return Err(SyncError::AlreadyProcessed);
        }
        Ok(())
    }

    /// Go `Commit`: flushes the data stored in the internal membatch out to persistent
    /// storage, returning any occurred error.
    pub fn commit_batch(&mut self, dbw: &dyn KeyValueWriter) -> Result<(), SyncError> {
        // Dump the membatch into a database dbw
        for (key, value) in &self.membatch.nodes {
            rawdb::write_trie_node(dbw, key, value);
            if let Some(b) = &self.bloom {
                b.add(&key.0);
            }
        }
        for (key, value) in &self.membatch.codes {
            rawdb::write_code(dbw, key, value);
            if let Some(b) = &self.bloom {
                b.add(&key.0);
            }
        }
        // Drop the membatch data and return
        self.membatch = SyncMemBatch::default();
        Ok(())
    }

    /// Go `Pending`: returns the number of state entries currently pending for download.
    pub fn pending(&self) -> usize {
        self.node_reqs.len() + self.code_reqs.len()
    }

    /// Go `schedule`: inserts a new state retrieval request into the fetch queue. If there is
    /// already a pending request for this node, the new request will be discarded and only a
    /// parent reference added to the old one.
    fn schedule(&mut self, req: Request) {
        let reqset = if req.code { &mut self.code_reqs } else { &mut self.node_reqs };
        // If we're already requesting this node, add a new reference and stop
        if let Some(old) = reqset.get(&req.hash) {
            let mut parents = req.parents.lock().unwrap();
            old.parents.lock().unwrap().append(&mut parents);
            return;
        }
        let (hash, path_len, prio) = {
            // Schedule the request for future retrieval. This queue is shared by both node
            // requests and code requests. It can happen that there is a trie node and code has
            // same hash. In this case two elements with same hash and same or different depth
            // will be pushed. But it's ok the worst case is the second response will be treated
            // as duplicated.
            let mut prio = (req.path.len() as i64) << 56; // depth >= 128 will never happen, storage leaves will be included in their parents
            for i in 0..14.min(req.path.len()) {
                prio |= (15 - req.path[i] as i64) << (52 - i * 4); // 15-nibble => lexicographic order
            }
            (req.hash, req.path.len(), prio)
        };
        let _ = path_len;
        reqset.insert(hash, Arc::new(req));
        self.queue.push(hash, prio);
    }

    /// Go `children`: retrieves all the missing children of a state trie entry for future
    /// retrieval scheduling.
    fn children(&mut self, req: &Arc<Request>, object: &Node) -> Result<Vec<Request>, SyncError> {
        // Gather all the children of the node, irrelevant whether known or not
        struct Child {
            path: Vec<u8>,
            node: Option<Node>,
        }
        let mut children: Vec<Child> = Vec::new();

        match object {
            Node::Short(node) => {
                let mut key: &[u8] = &node.key;
                if has_term(key) {
                    key = &key[..key.len() - 1];
                }
                let mut path = req.path.clone();
                path.extend_from_slice(key);
                children.push(Child { path, node: node.val.clone() });
            }
            Node::Full(node) => {
                for i in 0..17 {
                    if let Some(c) = node.get(i) {
                        let mut path = req.path.clone();
                        path.push(i as u8);
                        children.push(Child { path, node: Some(c.clone()) });
                    }
                }
            }
            other => panic!("unknown node: {:?}", other),
        }
        // Iterate over the children, and request all unknown ones
        let mut requests = Vec::with_capacity(children.len());
        for child in children {
            // Notify any external watcher of a new key/value node
            if let Some(cb) = &req.callback {
                if let Some(Node::Value(node)) = &child.node {
                    let mut paths: Vec<Vec<u8>> = Vec::new();
                    if child.path.len() == 2 * 32 {
                        paths.push(hex_to_keybytes(&child.path));
                    } else if child.path.len() == 4 * 32 {
                        paths.push(hex_to_keybytes(&child.path[..2 * 32]));
                        paths.push(hex_to_keybytes(&child.path[2 * 32..]));
                    }
                    cb(&paths, &child.path, node, req.hash).map_err(SyncError::Callback)?;
                }
            }
            // If the child references another node, resolve or schedule
            if let Some(Node::Hash(hash)) = &child.node {
                // Try to resolve the node from the local database
                if self.membatch.nodes.contains_key(hash) {
                    continue;
                }
                if self.bloom.as_ref().map_or(true, |b| b.contains(&hash.0)) {
                    // Bloom filter says this might be a duplicate, double check. If database
                    // says yes, then at least the trie node is present and we hold the
                    // assumption that it's NOT legacy contract code.
                    if !rawdb::read_trie_node(&*self.database, hash).is_empty() {
                        continue;
                    }
                    // False positive, bump fault meter (metrics are not ported)
                }
                // Locally unknown node, schedule for retrieval
                requests.push(Request {
                    path: child.path,
                    hash: *hash,
                    data: Mutex::new(None),
                    code: false,
                    parents: Mutex::new(vec![req.clone()]),
                    deps: AtomicI64::new(0),
                    callback: req.callback.clone(),
                });
            }
        }
        Ok(requests)
    }

    /// Go `commit`: finalizes a retrieval request and stores it into the membatch. If any of
    /// the referencing parent requests complete due to this commit, they are also committed
    /// themselves.
    fn commit(&mut self, req: &Arc<Request>) {
        // Write the node content to the membatch
        let data = req.data.lock().unwrap().clone().unwrap_or_default();
        if req.code {
            self.membatch.codes.insert(req.hash, data);
            self.code_reqs.remove(&req.hash);
        } else {
            self.membatch.nodes.insert(req.hash, data);
            self.node_reqs.remove(&req.hash);
        }
        *self.fetches.entry(req.path.len() as i64).or_insert(0) -= 1;
        // Check all parents for completion
        let parents: Vec<Arc<Request>> = req.parents.lock().unwrap().clone();
        for parent in parents {
            if parent.deps.fetch_sub(1, Ordering::SeqCst) - 1 == 0 {
                self.commit(&parent);
            }
        }
    }
}
