//! Port of `trie/database.go`: the intermediate write layer between the trie data structures
//! and the disk database.
//!
//! Differences from Go that do not change observable behaviour:
//! * the dirty cache stores the RLP of every collapsed node instead of a node tree (the
//!   `size` accounting still uses the same node size estimate Go uses, `cachedNodeSize` is
//!   Go's struct size);
//! * the clean cache is a port of `fastcache` (`crate::fastcache`) including its journal file
//!   format, so a Go-written clean-cache journal loads here and vice versa;
//! * the `trie/memcache/*` metrics are registered (`crate::memcache_metrics`); info/debug logging is omitted.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use quorum_common::Hash;
use quorum_ethdb::rawdb;
use quorum_ethdb::{Batch, KeyValueStore, KeyValueWriter, IDEAL_BATCH_SIZE};
use quorum_rlp::{count_values, split, split_list, split_string, Kind};

use crate::dirties::{Dirties, NIL};
use crate::fastcache::FastCache;
use crate::memcache_metrics::memcache;
use crate::node::{must_decode_node, Node};

/// Go `common.StorageSize` (float64).
pub type StorageSize = f64;

const HASH_LENGTH: usize = 32;

/// Go `cachedNodeSize`: the raw size of a `cachedNode` struct without any node data included
/// (node iface 16 + size 2 (+2 pad) + parents 4 + children map ptr 8 + 2 hashes 64).
pub const CACHED_NODE_SIZE: usize = 96;

/// Go `cachedNodeChildrenSize`: raw size of an initialized but empty external reference map.
pub const CACHED_NODE_CHILDREN_SIZE: usize = 48;

/// Go `rawdb.IsCodeKey` helpers live in ethdb; the trie only needs hash keyed maps.
#[derive(Default, Clone, Copy)]
pub(crate) struct PrefixHasher(u64);

impl Hasher for PrefixHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        if bytes.len() >= 8 {
            let mut b = [0u8; 8];
            b.copy_from_slice(&bytes[..8]);
            self.0 = u64::from_le_bytes(b);
        } else {
            for &x in bytes {
                self.0 = self.0.rotate_left(8) ^ x as u64;
            }
        }
    }
    fn write_usize(&mut self, _: usize) {}
    fn write_u8(&mut self, _: u8) {}
}

pub(crate) type HashBuild = BuildHasherDefault<PrefixHasher>;
type HashMapH<V> = HashMap<Hash, V, HashBuild>;

/// Go `Config`: all necessary options for the database.
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// Memory allowance (MB) to use for caching trie nodes in memory
    pub cache: usize,
    /// Journal of clean cache to survive node restarts
    pub journal: String,
    /// Flag whether the preimage of trie key is recorded
    pub preimages: bool,
}

/// Go `cachedNode`: all the information we know about a single cached trie node in the memory
/// database write layer.
pub(crate) struct CachedNode {
    /// RLP of the collapsed trie node
    pub(crate) blob: Box<[u8]>,
    /// Byte size of the useful cached data (Go `uint16`, estimated)
    size: u16,
    /// Number of live nodes referencing this one
    parents: u32,
    /// External children referenced by this node
    children: Option<Box<HashMapH<u16>>>,
    /// Previous node in the flush-list (slot number, `NIL` for none)
    flush_prev: u32,
    /// Next node in the flush-list
    flush_next: u32,
}

/// The children of a node collected without a heap allocation in the usual case (a full node
/// has at most 16 hash references; embedded nodes and external children spill to the heap).
pub(crate) struct Kids {
    inline: [Hash; 16],
    n: usize,
    spill: Vec<Hash>,
}

impl Kids {
    fn new() -> Kids {
        Kids { inline: [Hash::ZERO; 16], n: 0, spill: Vec::new() }
    }
    fn push(&mut self, h: Hash) {
        if self.n < 16 {
            self.inline[self.n] = h;
            self.n += 1;
        } else {
            self.spill.push(h);
        }
    }
    fn iter(&self) -> impl Iterator<Item = Hash> + '_ {
        self.inline[..self.n].iter().copied().chain(self.spill.iter().copied())
    }
}

impl CachedNode {
    /// Go `cachedNode.forChilds` (collected into a [`Kids`]).
    fn children_kids(&self) -> Kids {
        let mut out = Kids::new();
        if let Some(c) = &self.children {
            for k in c.keys() {
                out.push(*k);
            }
        }
        if !self.blob.is_empty() {
            gather_children(&self.blob, &mut |h| out.push(h));
        }
        out
    }

    /// Go `cachedNode.forChilds`: invokes the callback for all the tracked children of this node,
    /// both the implicit ones from inside the node as well as the explicit ones from outside.
    fn children_list(&self) -> Vec<Hash> {
        let mut out: Vec<Hash> = Vec::new();
        if let Some(c) = &self.children {
            out.extend(c.keys().copied());
        }
        if !self.blob.is_empty() {
            gather_children(&self.blob, &mut |h| out.push(h));
        }
        out
    }
}

/// Go `forGatherChildren` operating on the RLP of a collapsed node: invokes the callback for
/// all the hash references of the node (including references inside embedded nodes), in
/// the order Go traverses the collapsed node.
pub(crate) fn gather_children(rlp: &[u8], f: &mut dyn FnMut(Hash)) {
    let Ok((elems, _)) = split_list(rlp) else { return };
    let Ok(n) = count_values(elems) else { return };
    if n == 2 {
        let Ok((key, rest)) = split_string(elems) else { return };
        // short node: a leaf (terminator flag set in the compact key) has a value, not a reference
        if !key.is_empty() && (key[0] >> 4) >= 2 {
            return;
        }
        gather_ref(rest, f);
    } else if n == 17 {
        let mut r = elems;
        for _ in 0..16 {
            gather_ref(r, f);
            r = &r[ref_len(r)..];
        }
    }
}

fn ref_len(b: &[u8]) -> usize {
    match split(b) {
        Ok((_, _, rest)) => b.len() - rest.len(),
        Err(_) => b.len(),
    }
}

fn gather_ref(b: &[u8], f: &mut dyn FnMut(Hash)) {
    match split(b) {
        Ok((Kind::String, content, _)) if content.len() == 32 => {
            let mut h = [0u8; 32];
            h.copy_from_slice(content);
            f(Hash(h));
        }
        Ok((Kind::List, _, rest)) => {
            let enc = &b[..b.len() - rest.len()];
            gather_children(enc, f);
        }
        _ => {}
    }
}

impl Inner {
    /// Gives memory of the dirty node table back after most of its nodes were flushed (Go maps
    /// never shrink, but a Go process also does not keep a table of a million empty slots).
    fn shrink(&mut self) {
        self.dirties.shrink();
    }
}

/// Mutable state of the database, protected by `Database::inner` (Go `db.lock`).
pub(crate) struct Inner {
    /// Data and references relationships of dirty trie nodes (zero hash is the meta root)
    pub(crate) dirties: Dirties,
    /// Oldest tracked node, flush-list head (slot number)
    oldest: u32,
    /// Newest tracked node, flush-list tail
    newest: u32,
    /// Preimages of nodes from the secure trie
    preimages: Option<HashMap<Hash, Vec<u8>>>,

    gctime: Duration,
    gcnodes: u64,
    gcsize: StorageSize,

    flushtime: Duration,
    flushnodes: u64,
    flushsize: StorageSize,

    /// Storage size of the dirty node cache (exc. metadata)
    dirties_size: StorageSize,
    /// Storage size of the external children tracking
    children_size: StorageSize,
    /// Storage size of the preimages cache
    preimages_size: StorageSize,
}

/// Go `Database`.
///
/// Note, the trie Database is **not** thread safe in its mutations, but it **is**
/// thread safe in providing individual, independent node access.
pub struct Database {
    /// Persistent storage for matured trie nodes
    diskdb: Arc<dyn KeyValueStore>,
    /// GC friendly memory cache of clean node RLPs
    cleans: Option<FastCache>,
    pub(crate) inner: RwLock<Inner>,
}

/// Error returned by [`Database::node`] when the node is neither cached nor on disk
/// (Go `errors.New("not found")`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotFoundError;

impl std::fmt::Display for NotFoundError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not found")
    }
}

impl std::error::Error for NotFoundError {}

impl Database {
    /// Go `NewDatabase`: no read cache is created, so all data retrievals will hit the underlying
    /// disk database.
    pub fn new(diskdb: Arc<dyn KeyValueStore>) -> Arc<Database> {
        Database::with_config(diskdb, None)
    }

    /// Go `NewDatabaseWithConfig`.
    pub fn with_config(diskdb: Arc<dyn KeyValueStore>, config: Option<&Config>) -> Arc<Database> {
        // Go registers the `trie/memcache/*` metrics when the package is initialised
        let _ = memcache();
        let mut cleans = None;
        if let Some(c) = config {
            if c.cache > 0 {
                cleans = Some(if c.journal.is_empty() {
                    FastCache::new(c.cache * 1024 * 1024)
                } else {
                    FastCache::load_from_file_or_new(&c.journal, c.cache * 1024 * 1024)
                });
            }
        }
        let mut dirties = Dirties::new();
        dirties.insert(
            Hash::ZERO,
            CachedNode {
                blob: Box::new([]),
                size: 0,
                parents: 0,
                children: Some(Box::new(HashMapH::default())),
                flush_prev: NIL,
                flush_next: NIL,
            },
        );
        let preimages = if config.map_or(true, |c| c.preimages) { Some(HashMap::new()) } else { None };
        Arc::new(Database {
            diskdb,
            cleans,
            inner: RwLock::new(Inner {
                dirties,
                oldest: NIL,
                newest: NIL,
                preimages,
                gctime: Duration::ZERO,
                gcnodes: 0,
                gcsize: 0.0,
                flushtime: Duration::ZERO,
                flushnodes: 0,
                flushsize: 0.0,
                dirties_size: 0.0,
                children_size: 0.0,
                preimages_size: 0.0,
            }),
        })
    }

    /// Go `DiskDB`: the persistent storage backing the trie database.
    pub fn disk_db(&self) -> &Arc<dyn KeyValueStore> {
        &self.diskdb
    }

    /// Go `Database.insert`: inserts a collapsed trie node (given by its RLP) into the memory
    /// database. The size must be the (estimated) node size used for memory tracking.
    pub(crate) fn insert(&self, hash: Hash, size: usize, blob: Vec<u8>) {
        let mut g = self.inner.write().unwrap();
        // If the node's already cached, skip
        if g.dirties.contains_key(&hash) {
            return;
        }
        memcache().dirty_write.mark(size as i64);
        // Create the cached entry for this node
        let entry = CachedNode {
            blob: blob.into_boxed_slice(),
            size: size as u16,
            parents: 0,
            children: None,
            flush_prev: g.newest,
            flush_next: NIL,
        };
        gather_children(&entry.blob, &mut |child| {
            if let Some(c) = g.dirties.get_mut(&child) {
                c.parents = c.parents.wrapping_add(1);
            }
        });
        let esize = entry.size;
        let idx = g.dirties.insert_new(hash, entry);
        // Update the flush-list endpoints
        if g.oldest == NIL {
            g.oldest = idx;
            g.newest = idx;
        } else {
            let newest = g.newest;
            g.dirties.at_mut(newest).flush_next = idx;
            g.newest = idx;
        }
        g.dirties_size += (HASH_LENGTH + esize as usize) as f64;
    }

    /// Go `insertPreimage` (takes the lock itself).
    pub(crate) fn insert_preimages<'a>(&self, items: impl Iterator<Item = (Hash, &'a [u8])>) {
        let mut guard = self.inner.write().unwrap();
        let inner = &mut *guard;
        // Short circuit if preimage collection is disabled
        let Some(pre) = inner.preimages.as_mut() else { return };
        for (hash, preimage) in items {
            // Track the preimage if a yet unknown one
            if pre.contains_key(&hash) {
                continue;
            }
            pre.insert(hash, preimage.to_vec());
            inner.preimages_size += (HASH_LENGTH + preimage.len()) as f64;
        }
    }

    /// Whether preimage collection is enabled.
    pub(crate) fn has_preimages(&self) -> bool {
        self.inner.read().unwrap().preimages.is_some()
    }

    /// Go `Database.node`: retrieves a cached trie node from memory, or from disk. Returns `None`
    /// if none can be found.
    pub(crate) fn resolve(&self, hash: &Hash) -> Option<Node> {
        let m = memcache();
        // Retrieve the node from the clean cache if available
        if let Some(c) = &self.cleans {
            if let Some(enc) = c.get(&hash.0) {
                if !enc.is_empty() {
                    m.clean_hit.mark(1);
                    m.clean_read.mark(enc.len() as i64);
                    return Some(must_decode_node(Some(hash), &enc));
                }
            }
        }
        // Retrieve the node from the dirty cache if available
        {
            let g = self.inner.read().unwrap();
            if let Some(dirty) = g.dirties.get(hash) {
                m.dirty_hit.mark(1);
                m.dirty_read.mark(dirty.size as i64);
                return Some(must_decode_node(Some(hash), &dirty.blob));
            }
        }
        m.dirty_miss.mark(1);
        // Content unavailable in memory, attempt to retrieve from disk
        let enc = match self.diskdb.get(&hash.0) {
            Ok(enc) => enc,
            Err(_) => return None,
        };
        // Go checks `enc == nil`; an existing empty value decodes (and panics) in must_decode_node.
        if let Some(c) = &self.cleans {
            c.set(&hash.0, &enc);
            m.clean_miss.mark(1);
            m.clean_write.mark(enc.len() as i64);
        }
        Some(must_decode_node(Some(hash), &enc))
    }

    /// Go `Database.Node`: retrieves an encoded cached trie node from memory. If it cannot be
    /// found cached, the method queries the persistent database for the content.
    pub fn node(&self, hash: &Hash) -> Result<Vec<u8>, NotFoundError> {
        // It doesn't make sense to retrieve the metaroot
        if *hash == Hash::ZERO {
            return Err(NotFoundError);
        }
        let m = memcache();
        // Retrieve the node from the clean cache if available
        if let Some(c) = &self.cleans {
            if let Some(enc) = c.get(&hash.0) {
                if !enc.is_empty() {
                    m.clean_hit.mark(1);
                    m.clean_read.mark(enc.len() as i64);
                    return Ok(enc);
                }
            }
        }
        // Retrieve the node from the dirty cache if available
        {
            let g = self.inner.read().unwrap();
            if let Some(dirty) = g.dirties.get(hash) {
                m.dirty_hit.mark(1);
                m.dirty_read.mark(dirty.size as i64);
                return Ok(dirty.blob.to_vec());
            }
        }
        m.dirty_miss.mark(1);
        // Content unavailable in memory, attempt to retrieve from disk
        let enc = rawdb::read_trie_node(&*self.diskdb, hash);
        if !enc.is_empty() {
            if let Some(c) = &self.cleans {
                c.set(&hash.0, &enc);
                m.clean_miss.mark(1);
                m.clean_write.mark(enc.len() as i64);
            }
            return Ok(enc);
        }
        Err(NotFoundError)
    }

    /// Go `Database.preimage`: retrieves a cached trie node pre-image from memory. If it cannot
    /// be found cached, the method queries the persistent database for the content.
    pub fn preimage(&self, hash: &Hash) -> Option<Vec<u8>> {
        {
            let g = self.inner.read().unwrap();
            // Short circuit if preimage collection is disabled
            let pre = g.preimages.as_ref()?;
            if let Some(p) = pre.get(hash) {
                return Some(p.clone());
            }
        }
        let p = rawdb::read_preimage(&*self.diskdb, hash);
        if p.is_empty() {
            None
        } else {
            Some(p)
        }
    }

    /// Go `Database.Nodes`: the hashes of all the nodes cached within the memory database.
    /// This method is extremely expensive and should only be used to validate internal states
    /// in test code.
    pub fn nodes(&self) -> Vec<Hash> {
        let g = self.inner.read().unwrap();
        g.dirties.keys().filter(|h| **h != Hash::ZERO).copied().collect()
    }

    /// Go `Database.Reference`: adds a new reference from a parent node to a child node. This
    /// function is used to add reference between internal trie node and external node (e.g.
    /// storage trie root), all internal trie nodes are referenced together by database itself.
    pub fn reference(&self, child: Hash, parent: Hash) {
        let mut g = self.inner.write().unwrap();
        let g = &mut *g;
        // If the node does not exist, it's a node pulled from disk, skip
        if !g.dirties.contains_key(&child) {
            return;
        }
        // If the reference already exists, only duplicate for roots
        let pnode = g.dirties.get_mut(&parent).expect("reference: parent node missing");
        if pnode.children.is_none() {
            pnode.children = Some(Box::new(HashMapH::default()));
            g.children_size += CACHED_NODE_CHILDREN_SIZE as f64;
        } else if pnode.children.as_ref().unwrap().contains_key(&child) && parent != Hash::ZERO {
            return;
        }
        let cnode = g.dirties.get_mut(&child).unwrap();
        cnode.parents = cnode.parents.wrapping_add(1);
        let pnode = g.dirties.get_mut(&parent).unwrap();
        let cnt = pnode.children.as_mut().unwrap().entry(child).or_insert(0);
        *cnt = cnt.wrapping_add(1);
        let first = *cnt == 1;
        if first {
            g.children_size += (HASH_LENGTH + 2) as f64; // uint16 counter
        }
    }

    /// Go `Database.Dereference`: removes an existing reference from a root node.
    pub fn dereference(&self, root: Hash) {
        // Sanity check to ensure that the meta-root is not removed
        if root == Hash::ZERO {
            eprintln!("ERROR Attempted to dereference the trie cache meta root");
            return;
        }
        let mut g = self.inner.write().unwrap();
        let (nodes, storage, start) = (g.dirties.len(), g.dirties_size, Instant::now());
        Self::dereference_inner(&mut g, root, Hash::ZERO, None);

        g.gcnodes += (nodes - g.dirties.len()) as u64;
        g.gcsize += storage - g.dirties_size;
        g.gctime += start.elapsed();

        let m = memcache();
        m.gc_time.update(start.elapsed());
        m.gc_size.mark((storage - g.dirties_size) as i64);
        m.gc_nodes.mark((nodes - g.dirties.len()) as i64);
    }

    /// Go `dereference`: private locked version of Dereference.
    ///
    /// `parent_idx` is the slot of `parent` when the caller already has it (the recursion does).
    fn dereference_inner(g: &mut Inner, child: Hash, parent: Hash, parent_idx: Option<u32>) {
        // Dereference the parent-child
        {
            let node = match parent_idx {
                Some(i) => g.dirties.at_mut(i),
                None => g.dirties.get_mut(&parent).expect("dereference: parent node missing"),
            };
            if let Some(children) = node.children.as_mut() {
                if let Some(c) = children.get_mut(&child) {
                    if *c > 0 {
                        *c -= 1;
                        if *c == 0 {
                            children.remove(&child);
                            g.children_size -= (HASH_LENGTH + 2) as f64; // uint16 counter
                        }
                    }
                }
            }
        }
        // If the child does not exist, it's a previously committed node.
        let Some(cidx) = g.dirties.idx(&child) else { return };
        let node = g.dirties.at_mut(cidx);
        // If there are no more references to the child, delete it and cascade
        if node.parents > 0 {
            // This is a special cornercase where a node loaded from disk (i.e. not in the
            // memcache any more) gets reinjected as a new node (short node split into full,
            // then reverted into short), causing a cached node to have no parents. That is
            // no problem in itself, but don't make maxint parents out of it.
            node.parents -= 1;
        }
        if node.parents == 0 {
            Self::unlink(g, cidx);
            // Dereference all children and delete the node
            let kids = g.dirties.at(cidx).children_kids();
            for hash in kids.iter() {
                Self::dereference_inner(g, hash, child, Some(cidx));
            }
            let node = g.dirties.remove_at(cidx);
            g.dirties_size -= (HASH_LENGTH + node.size as usize) as f64;
            if node.children.is_some() {
                g.children_size -= CACHED_NODE_CHILDREN_SIZE as f64;
            }
        }
    }

    /// Removes a node from the flush-list (the corresponding code of Go `dereference` and
    /// `cleaner.Put`).
    fn unlink(g: &mut Inner, idx: u32) {
        let (flush_prev, flush_next) = {
            let n = g.dirties.at(idx);
            (n.flush_prev, n.flush_next)
        };
        if idx == g.oldest {
            g.oldest = flush_next;
            if flush_next != NIL {
                g.dirties.at_mut(flush_next).flush_prev = NIL;
            }
        } else if idx == g.newest {
            g.newest = flush_prev;
            if flush_prev != NIL {
                g.dirties.at_mut(flush_prev).flush_next = NIL;
            }
        } else {
            g.dirties.at_mut(flush_prev).flush_next = flush_next;
            g.dirties.at_mut(flush_next).flush_prev = flush_prev;
        }
    }

    /// Go `Database.Cap`: iteratively flushes old but still referenced trie nodes until the
    /// total memory usage goes below the given threshold.
    ///
    /// Note, this method is a non-synchronized mutator. It is unsafe to call this concurrently
    /// with other mutators.
    pub fn cap(&self, limit: StorageSize) -> Result<(), quorum_ethdb::Error> {
        // Create a database batch to flush persistent data out. It is important that outside code
        // doesn't see an inconsistent state (referenced data removed from memory cache during
        // commit but not yet in persistent storage). This is ensured by only uncaching existing
        // data when the database write finalizes.
        let (nodes, storage, start) = {
            let g = self.inner.read().unwrap();
            (g.dirties.len(), g.dirties_size, Instant::now())
        };
        let batch = self.diskdb.new_batch();

        // db.dirtiesSize only contains the useful data in the cache, but when reporting the total
        // memory consumption, the maintenance metadata is also needed to be counted.
        let (mut size, flush_preimages) = {
            let g = self.inner.read().unwrap();
            let mut size = g.dirties_size + ((g.dirties.len() - 1) * CACHED_NODE_SIZE) as f64;
            size += g.children_size - (g.dirties[&Hash::ZERO].children.as_ref().map_or(0, |c| c.len()) * (HASH_LENGTH + 2)) as f64;
            (size, g.preimages_size > (4 * 1024 * 1024) as f64)
        };

        // If the preimage cache got large enough, push to disk. If it's still small leave for
        // later to deduplicate writes.
        if flush_preimages {
            let g = self.inner.read().unwrap();
            match &g.preimages {
                None => eprintln!("ERROR Attempted to write preimages whilst disabled"),
                Some(p) => {
                    rawdb::write_preimages(&*batch, p);
                    if batch.value_size() > IDEAL_BATCH_SIZE {
                        batch.write()?;
                        batch.reset();
                    }
                }
            }
        }
        // Keep committing nodes from the flush-list until we're below allowance
        let mut oldest;
        {
            let g = self.inner.read().unwrap();
            oldest = g.oldest;
            while size > limit && oldest != NIL {
                // Fetch the oldest referenced node and push into the batch
                let node = g.dirties.at(oldest);
                rawdb::write_trie_node(&*batch, &g.dirties.hash_at(oldest), &node.blob);

                // If we exceeded the ideal batch size, commit and reset
                if batch.value_size() >= IDEAL_BATCH_SIZE {
                    if let Err(e) = batch.write() {
                        eprintln!("ERROR Failed to write flush list to disk err={}", e);
                        return Err(e);
                    }
                    batch.reset();
                }
                // Iterate to the next flush item, or abort if the size cap was achieved. Size is
                // the total size, including the useful cached data (hash -> blob), the cache item
                // metadata, as well as external children mappings.
                size -= (HASH_LENGTH + node.size as usize + CACHED_NODE_SIZE) as f64;
                if let Some(ch) = &node.children {
                    size -= (CACHED_NODE_CHILDREN_SIZE + ch.len() * (HASH_LENGTH + 2)) as f64;
                }
                oldest = node.flush_next;
            }
        }
        // Flush out any remainder data from the last batch
        if let Err(e) = batch.write() {
            eprintln!("ERROR Failed to write flush list to disk err={}", e);
            return Err(e);
        }
        // Write successful, clear out the flushed data
        let mut g = self.inner.write().unwrap();
        let g = &mut *g;

        if flush_preimages {
            match &mut g.preimages {
                None => eprintln!("ERROR Attempted to reset preimage cache whilst disabled"),
                Some(p) => {
                    *p = HashMap::new();
                    g.preimages_size = 0.0;
                }
            }
        }
        while g.oldest != oldest {
            let node = g.dirties.remove_at(g.oldest);
            g.oldest = node.flush_next;

            g.dirties_size -= (HASH_LENGTH + node.size as usize) as f64;
            if let Some(ch) = &node.children {
                g.children_size -= (CACHED_NODE_CHILDREN_SIZE + ch.len() * (HASH_LENGTH + 2)) as f64;
            }
        }
        if g.oldest != NIL {
            let o = g.oldest;
            g.dirties.at_mut(o).flush_prev = NIL;
        }
        g.flushnodes += (nodes - g.dirties.len()) as u64;
        g.flushsize += storage - g.dirties_size;
        g.flushtime += start.elapsed();

        let m = memcache();
        m.flush_time.update(start.elapsed());
        m.flush_size.mark((storage - g.dirties_size) as i64);
        m.flush_nodes.mark((nodes - g.dirties.len()) as i64);
        g.shrink();
        Ok(())
    }

    /// Go `Database.Commit`: iterates over all the children of a particular node, writes them
    /// out to disk, forcefully tearing down all references in both directions. As a side effect,
    /// all pre-images accumulated up to this point are also written.
    ///
    /// Note, this method is a non-synchronized mutator. It is unsafe to call this concurrently
    /// with other mutators.
    pub fn commit(
        &self,
        node: Hash,
        _report: bool,
        mut callback: Option<&mut dyn FnMut(Hash)>,
    ) -> Result<(), quorum_ethdb::Error> {
        // Create a database batch to flush persistent data out. It is important that outside code
        // doesn't see an inconsistent state (referenced data removed from memory cache during
        // commit but not yet in persistent storage). This is ensured by only uncaching existing
        // data when the database write finalizes.
        let (nodes, storage, start) = {
            let g = self.inner.read().unwrap();
            (g.dirties.len(), g.dirties_size, Instant::now())
        };
        let batch = self.diskdb.new_batch();

        // Move all of the accumulated preimages into a write batch
        {
            let g = self.inner.read().unwrap();
            if let Some(p) = &g.preimages {
                rawdb::write_preimages(&*batch, p);
                if batch.value_size() > IDEAL_BATCH_SIZE {
                    batch.write()?;
                    batch.reset();
                }
                // Since we're going to replay trie node writes into the clean cache, flush out
                // any batched pre-images before continuing.
                batch.write()?;
                batch.reset();
            }
        }
        // Move the trie itself into the batch, flushing if enough data is accumulated
        if let Err(e) = self.commit_inner(node, &*batch, &mut callback) {
            eprintln!("ERROR Failed to commit trie from trie database err={}", e);
            return Err(e);
        }
        // Trie mostly committed to disk, flush any batch leftovers
        if let Err(e) = batch.write() {
            eprintln!("ERROR Failed to write trie to disk err={}", e);
            return Err(e);
        }
        // Uncache any leftovers in the last batch
        let mut g = self.inner.write().unwrap();
        self.replay_cleaner(&mut g, &*batch);
        batch.reset();

        g.shrink();
        // Reset the storage counters and bumped metrics
        if g.preimages.is_some() {
            g.preimages = Some(HashMap::new());
            g.preimages_size = 0.0;
        }
        let m = memcache();
        m.commit_time.update(start.elapsed());
        m.commit_size.mark((storage - g.dirties_size) as i64);
        m.commit_nodes.mark((nodes - g.dirties.len()) as i64);
        // Reset the garbage collection statistics
        g.gcnodes = 0;
        g.gcsize = 0.0;
        g.gctime = Duration::ZERO;
        g.flushnodes = 0;
        g.flushsize = 0.0;
        g.flushtime = Duration::ZERO;
        Ok(())
    }

    /// Replays the batch into the cleaner working on the already locked state.
    fn replay_cleaner(&self, g: &mut Inner, batch: &dyn Batch) {
        let c = Cleaner { inner: RefCell::new(g), cleans: self.cleans.as_ref() };
        let _ = batch.replay(&c);
    }

    /// Go `Database.commit`: the private recursive version of Commit.
    fn commit_inner(
        &self,
        hash: Hash,
        batch: &dyn Batch,
        callback: &mut Option<&mut dyn FnMut(Hash)>,
    ) -> Result<(), quorum_ethdb::Error> {
        // If the node does not exist, it's a previously committed node
        let kids = {
            let g = self.inner.read().unwrap();
            match g.dirties.get(&hash) {
                None => return Ok(()),
                Some(n) => n.children_list(),
            }
        };
        for child in kids {
            self.commit_inner(child, batch, callback)?;
        }
        // If we've reached an optimal batch size, commit and start over
        {
            let g = self.inner.read().unwrap();
            let Some(n) = g.dirties.get(&hash) else { return Ok(()) };
            rawdb::write_trie_node(batch, &hash, &n.blob);
        }
        if let Some(cb) = callback.as_mut() {
            cb(hash);
        }
        if batch.value_size() >= IDEAL_BATCH_SIZE {
            batch.write()?;
            let mut g = self.inner.write().unwrap();
            self.replay_cleaner(&mut g, batch);
            batch.reset();
        }
        Ok(())
    }

    /// Go `Database.Size`: the current storage size of the memory cache in front of the
    /// persistent database layer, and the size of the preimages cache.
    pub fn size(&self) -> (StorageSize, StorageSize) {
        let g = self.inner.read().unwrap();
        // db.dirtiesSize only contains the useful data in the cache, but when reporting the
        // total memory consumption, the maintenance metadata is also needed to be counted.
        let metadata_size = ((g.dirties.len() - 1) * CACHED_NODE_SIZE) as f64;
        let metaroot_refs = (g.dirties[&Hash::ZERO].children.as_ref().map_or(0, |c| c.len()) * (HASH_LENGTH + 2)) as f64;
        (g.dirties_size + g.children_size + metadata_size - metaroot_refs, g.preimages_size)
    }

    /// Go `Database.SaveCache`: saves the clean state cache to the given directory.
    pub fn save_cache(&self, dir: &str) -> Result<(), String> {
        self.save_cache_threads(dir, std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1))
    }

    /// Go `Database.saveCache`.
    fn save_cache_threads(&self, dir: &str, threads: usize) -> Result<(), String> {
        match &self.cleans {
            None => Ok(()),
            Some(c) => c.save_to_file_concurrent(dir, threads),
        }
    }

    /// Go `Database.SaveCachePeriodically`: saves the clean cache to the given directory with the
    /// specified interval until `stop` fires (a message or a dropped sender). Blocks the calling
    /// thread, like the Go function blocks its goroutine.
    pub fn save_cache_periodically(&self, dir: &str, interval: Duration, stop: &std::sync::mpsc::Receiver<()>) {
        loop {
            match stop.recv_timeout(interval) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let _ = self.save_cache_threads(dir, 1);
                }
                _ => return,
            }
        }
    }

    // ---- test support -------------------------------------------------------------------

    /// Removes a node from the dirty cache (tests only: Go tests poke `db.dirties` directly).
    #[cfg(test)]
    pub(crate) fn test_delete_dirty(&self, hash: &Hash) {
        self.inner.write().unwrap().dirties.remove(hash);
    }

    /// Removes and returns a node of the dirty cache (tests only: Go tests take `db.dirties[h]`
    /// and later re-insert it).
    #[cfg(test)]
    pub(crate) fn test_take_dirty(&self, hash: &Hash) -> Option<CachedNode> {
        self.inner.write().unwrap().dirties.remove(hash)
    }

    #[cfg(test)]
    pub(crate) fn test_put_dirty(&self, hash: Hash, node: CachedNode) {
        self.inner.write().unwrap().dirties.insert(hash, node);
    }

}

/// Go `cleaner`: a database batch replayer that takes a batch of write operations and cleans up
/// the trie database from anything written to disk. It works on the locked state.
struct Cleaner<'a> {
    inner: RefCell<&'a mut Inner>,
    cleans: Option<&'a FastCache>,
}

impl KeyValueWriter for Cleaner<'_> {
    /// Go `cleaner.Put`: reacts to database writes and implements dirty data uncaching. This is
    /// the post-processing step of a commit operation where the already persisted trie is
    /// removed from the dirty cache and moved into the clean cache. The reason behind the
    /// two-phase commit is to ensure data availability while moving from memory to disk.
    fn put(&self, key: &[u8], rlp: &[u8]) -> quorum_ethdb::Result<()> {
        let hash = Hash::from_slice(key);
        let mut guard = self.inner.borrow_mut();
        let g: &mut Inner = &mut guard;
        // If the node does not exist, we're done on this path
        let Some(idx) = g.dirties.idx(&hash) else { return Ok(()) };
        // Node still exists, remove it from the flush-list
        Database::unlink(g, idx);
        // Remove the node from the dirty cache
        let node = g.dirties.remove_at(idx);
        g.dirties_size -= (HASH_LENGTH + node.size as usize) as f64;
        if let Some(ch) = &node.children {
            // (sic) Go subtracts the children bytes from dirtiesSize here, not childrenSize.
            g.dirties_size -= (CACHED_NODE_CHILDREN_SIZE + ch.len() * (HASH_LENGTH + 2)) as f64;
        }
        // Move the flushed node into the clean cache to prevent insta-reloads
        if let Some(c) = self.cleans {
            c.set(&hash.0, rlp);
            memcache().clean_write.mark(rlp.len() as i64);
        }
        Ok(())
    }

    fn delete(&self, _key: &[u8]) -> quorum_ethdb::Result<()> {
        panic!("not implemented")
    }
}
