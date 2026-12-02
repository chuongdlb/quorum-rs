//! Go `p2p/enode/nodedb.go`: the node database, storing previously seen nodes and any collected
//! metadata about them for QoS purposes. Uses the same key schema as Go so that a database
//! written by GoQuorum can be read and vice versa.

use super::{Error, Node, ID};
use crate::enr::Record;
use crate::netutil::{to16, to4};
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{Closer, KeyValueReader, KeyValueStore, KeyValueWriter};
use std::net::IpAddr;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DB_VERSION_KEY: &str = "version"; // Version of the database to flush if changes
const DB_NODE_PREFIX: &str = "n:"; // Identifier to prefix node entries with
const DB_LOCAL_PREFIX: &str = "local:";
const DB_DISCOVER_ROOT: &str = "v4";
const DB_DISCV5_ROOT: &str = "v5";

// These fields are stored per ID and IP, the full key is "n:<ID>:v4:<IP>:findfail".
// Use nodeItemKey to create those keys.
const DB_NODE_FIND_FAILS: &str = "findfail";
const DB_NODE_PING: &str = "lastping";
const DB_NODE_PONG: &str = "lastpong";
const DB_NODE_SEQ: &str = "seq";

// Local information is keyed by ID only, the full key is "local:<ID>:seq".
// Use localItemKey to create those keys.
const DB_LOCAL_SEQ: &str = "seq";

/// Time after which an unseen node should be dropped.
pub const DB_NODE_EXPIRATION: Duration = Duration::from_secs(24 * 3600);
/// Time period for running the expiration task.
pub const DB_CLEANUP_CYCLE: Duration = Duration::from_secs(3600);
/// Go `dbVersion`.
pub const DB_VERSION: i64 = 9;

/// Go `time.Time{}` (year 1) as a `SystemTime`.
pub fn zero_time() -> SystemTime {
    UNIX_EPOCH - Duration::from_secs(62_135_596_800)
}

/// Go `time.Unix(sec, 0)`.
pub fn time_from_unix(sec: i64) -> SystemTime {
    if sec >= 0 {
        UNIX_EPOCH + Duration::from_secs(sec as u64)
    } else {
        UNIX_EPOCH - Duration::from_secs(sec.unsigned_abs())
    }
}

/// Go `Time.Unix()`.
pub fn unix_secs(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => {
            let d = e.duration();
            -(d.as_secs() as i64) - if d.subsec_nanos() > 0 { 1 } else { 0 }
        }
    }
}

/// Go `binary.PutVarint`.
pub fn put_varint(v: i64) -> Vec<u8> {
    let ux = ((v as u64) << 1) ^ ((v >> 63) as u64);
    put_uvarint(ux)
}

/// Go `binary.PutUvarint`.
pub fn put_uvarint(mut x: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    while x >= 0x80 {
        out.push(x as u8 | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
    out
}

/// Go `binary.Uvarint`: the value and the number of bytes read (0: buffer too small, <0:
/// overflow).
pub fn uvarint(buf: &[u8]) -> (u64, i32) {
    let mut x: u64 = 0;
    let mut s: u32 = 0;
    for (i, &b) in buf.iter().enumerate() {
        if i == 10 {
            return (0, -(i as i32 + 1));
        }
        if b < 0x80 {
            if i == 9 && b > 1 {
                return (0, -(i as i32 + 1));
            }
            return (x | (b as u64) << s, i as i32 + 1);
        }
        x |= ((b & 0x7f) as u64) << s;
        s += 7;
    }
    (0, 0)
}

/// Go `binary.Varint`.
pub fn varint(buf: &[u8]) -> (i64, i32) {
    let (ux, n) = uvarint(buf);
    let mut x = (ux >> 1) as i64;
    if ux & 1 != 0 {
        x = !x;
    }
    (x, n)
}

/// Go `enode.DB`: the node database.
pub struct DB {
    lvl: Arc<dyn KeyValueStore>,
    runner: Once,
    quit: Mutex<Option<Sender<()>>>,
    quit_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// Path of a persistent database (None for memory).
    path: Option<std::path::PathBuf>,
}

impl DB {
    /// Go `OpenDB`: creates a node database for storing and retrieving information about
    /// known peers in the network. If no path is given an in-memory, temporary database is
    /// constructed.
    pub fn open(path: &str) -> Result<DB, Error> {
        if path.is_empty() {
            return Ok(DB::new_memory());
        }
        DB::new_persistent(path)
    }

    /// Go `newMemoryDB`.
    pub fn new_memory() -> DB {
        DB::from_store(Arc::new(MemoryDb::new()), None)
    }

    /// Wraps an arbitrary key-value store (for tests and embedding).
    pub fn from_store(store: Arc<dyn KeyValueStore>, path: Option<std::path::PathBuf>) -> DB {
        let (tx, rx) = channel();
        DB { lvl: store, runner: Once::new(), quit: Mutex::new(Some(tx)), quit_rx: Mutex::new(Some(rx)), path }
    }

    /// Go `newPersistentDB`: creates/opens a leveldb backed persistent node database, also
    /// flushing its contents in case of a version mismatch.
    fn new_persistent(path: &str) -> Result<DB, Error> {
        let open = || {
            LevelDb::new_custom(path, "", |o| {
                o.open_files_cache_capacity = 5;
            })
            .map_err(|e| Error(e.to_string()))
        };
        let db = open()?;
        let current_ver = put_varint(DB_VERSION);
        match db.get(DB_VERSION_KEY.as_bytes()) {
            Err(e) if e.is_not_found() => {
                db.put(DB_VERSION_KEY.as_bytes(), &current_ver).map_err(|e| {
                    let _ = db.close();
                    Error(e.to_string())
                })?;
            }
            Ok(blob) => {
                if blob != current_ver {
                    let _ = db.close();
                    drop(db);
                    std::fs::remove_dir_all(path).map_err(|e| Error(e.to_string()))?;
                    return DB::new_persistent(path);
                }
            }
            Err(_) => {}
        }
        Ok(DB::from_store(Arc::new(db), Some(path.into())))
    }

    /// Path of the persistent database, if any.
    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    pub(crate) fn fetch_int64(&self, key: &[u8]) -> i64 {
        let blob = match self.lvl.get(key) {
            Ok(b) => b,
            Err(_) => return 0,
        };
        let (val, read) = varint(&blob);
        if read <= 0 {
            return 0;
        }
        val
    }

    pub(crate) fn store_int64(&self, key: &[u8], n: i64) -> Result<(), Error> {
        self.lvl.put(key, &put_varint(n)).map_err(|e| Error(e.to_string()))
    }

    fn fetch_uint64(&self, key: &[u8]) -> u64 {
        match self.lvl.get(key) {
            Ok(blob) => uvarint(&blob).0,
            Err(_) => 0,
        }
    }

    fn store_uint64(&self, key: &[u8], n: u64) -> Result<(), Error> {
        self.lvl.put(key, &put_uvarint(n)).map_err(|e| Error(e.to_string()))
    }

    /// Go `Node`: retrieves a node with a given id from the database.
    pub fn node(&self, id: &ID) -> Option<Node> {
        let blob = self.lvl.get(&node_key(id)).ok()?;
        Some(must_decode_node(&id.0, &blob))
    }

    /// Go `UpdateNode`: inserts - potentially overwriting - a node into the peer database.
    pub fn update_node(&self, node: &Node) -> Result<(), Error> {
        if node.seq() < self.node_seq(&node.id()) {
            return Ok(());
        }
        let blob = node.record_ref().encode().map_err(|e| Error(e.to_string()))?;
        self.lvl.put(&node_key(&node.id()), &blob).map_err(|e| Error(e.to_string()))?;
        self.store_uint64(&node_item_key(&node.id(), Some(&ZERO_IP), DB_NODE_SEQ), node.seq())
    }

    /// Go `NodeSeq`: returns the stored record sequence number of the given node.
    pub fn node_seq(&self, id: &ID) -> u64 {
        self.fetch_uint64(&node_item_key(id, Some(&ZERO_IP), DB_NODE_SEQ))
    }

    /// Go `Resolve`: returns the stored record of the node if it has a larger sequence number
    /// than `n`.
    pub fn resolve(&self, n: &Node) -> Option<Node> {
        if n.seq() > self.node_seq(&n.id()) {
            return Some(n.clone());
        }
        self.node(&n.id())
    }

    /// Go `DeleteNode`: deletes all information associated with a node.
    pub fn delete_node(&self, id: &ID) {
        delete_range(&*self.lvl, &node_key(id));
    }

    /// Go `ensureExpirer`: starts the expirer thread on first use.
    fn ensure_expirer(&self) {
        self.runner.call_once(|| {
            let rx = self.quit_rx.lock().unwrap().take();
            let lvl = self.lvl.clone();
            if let Some(rx) = rx {
                std::thread::spawn(move || expirer(lvl, rx));
            }
        });
    }

    /// Go `expireNodes`: iterates over the database and deletes all nodes that have not been
    /// seen (i.e. received a pong from) for some time.
    pub fn expire_nodes(&self) {
        expire_nodes(&*self.lvl);
    }

    /// Go `LastPingReceived`: retrieves the time of the last ping packet received from the
    /// remote node.
    pub fn last_ping_received(&self, id: &ID, ip: Option<IpAddr>) -> SystemTime {
        let ip = match ip {
            Some(ip) => ip,
            None => return zero_time(),
        };
        time_from_unix(self.fetch_int64(&node_item_key(id, Some(&ip), DB_NODE_PING)))
    }

    /// Go `UpdateLastPingReceived`.
    pub fn update_last_ping_received(&self, id: &ID, ip: Option<IpAddr>, instance: SystemTime) -> Result<(), Error> {
        let ip = ip.ok_or_else(|| Error("invalid IP".into()))?;
        self.store_int64(&node_item_key(id, Some(&ip), DB_NODE_PING), unix_secs(instance))
    }

    /// Go `LastPongReceived`: retrieves the time of the last successful pong from remote
    /// node.
    pub fn last_pong_received(&self, id: &ID, ip: Option<IpAddr>) -> SystemTime {
        let ip = match ip {
            Some(ip) => ip,
            None => return zero_time(),
        };
        // Launch expirer
        self.ensure_expirer();
        time_from_unix(self.fetch_int64(&node_item_key(id, Some(&ip), DB_NODE_PONG)))
    }

    /// Go `UpdateLastPongReceived`.
    pub fn update_last_pong_received(&self, id: &ID, ip: Option<IpAddr>, instance: SystemTime) -> Result<(), Error> {
        let ip = ip.ok_or_else(|| Error("invalid IP".into()))?;
        self.store_int64(&node_item_key(id, Some(&ip), DB_NODE_PONG), unix_secs(instance))
    }

    /// Go `FindFails`: retrieves the number of findnode failures since bonding.
    pub fn find_fails(&self, id: &ID, ip: Option<IpAddr>) -> i32 {
        match ip {
            None => 0,
            Some(ip) => self.fetch_int64(&node_item_key(id, Some(&ip), DB_NODE_FIND_FAILS)) as i32,
        }
    }

    /// Go `UpdateFindFails`.
    pub fn update_find_fails(&self, id: &ID, ip: Option<IpAddr>, fails: i32) -> Result<(), Error> {
        let ip = ip.ok_or_else(|| Error("invalid IP".into()))?;
        self.store_int64(&node_item_key(id, Some(&ip), DB_NODE_FIND_FAILS), fails as i64)
    }

    /// Go `FindFailsV5`.
    pub fn find_fails_v5(&self, id: &ID, ip: Option<IpAddr>) -> i32 {
        match ip {
            None => 0,
            Some(ip) => self.fetch_int64(&v5_key(id, &ip, DB_NODE_FIND_FAILS)) as i32,
        }
    }

    /// Go `UpdateFindFailsV5`.
    pub fn update_find_fails_v5(&self, id: &ID, ip: Option<IpAddr>, fails: i32) -> Result<(), Error> {
        let ip = ip.ok_or_else(|| Error("invalid IP".into()))?;
        self.store_int64(&v5_key(id, &ip, DB_NODE_FIND_FAILS), fails as i64)
    }

    /// Go `localSeq`: retrieves the local record sequence counter.
    pub fn local_seq(&self, id: &ID) -> u64 {
        self.fetch_uint64(&local_item_key(id, DB_LOCAL_SEQ))
    }

    /// Go `storeLocalSeq`.
    pub fn store_local_seq(&self, id: &ID, n: u64) {
        let _ = self.store_uint64(&local_item_key(id, DB_LOCAL_SEQ), n);
    }

    /// Go `QuerySeeds`: retrieves random nodes to be used as potential seed nodes for
    /// bootstrapping.
    pub fn query_seeds(&self, n: usize, max_age: Duration) -> Vec<Node> {
        let now = SystemTime::now();
        let mut nodes: Vec<Node> = Vec::with_capacity(n);
        let mut id = ID::default();
        let mut seeks = 0;
        'seek: while nodes.len() < n && seeks < n * 5 {
            seeks += 1;
            // Seek to a random entry. The first byte is incremented by a random amount each
            // time in order to increase the likelihood of hitting all existing nodes in very
            // small databases.
            let ctr = id.0[0];
            let _ = getrandom::fill(&mut id.0);
            id.0[0] = ctr.wrapping_add(id.0[0] % 16);
            let key = node_key(&id);
            let mut it = self.lvl.new_iterator(DB_NODE_PREFIX.as_bytes(), &key[DB_NODE_PREFIX.len()..]);
            let found = next_node(&mut *it);
            it.release();
            let nd = match found {
                None => {
                    id.0[0] = 0;
                    continue 'seek; // iterator exhausted
                }
                Some(n) => n,
            };
            let last_pong = self.last_pong_received(&nd.id(), nd.ip());
            if now.duration_since(last_pong).map_or(false, |d| d > max_age) || last_pong > now && false {
                continue 'seek;
            }
            for existing in &nodes {
                if existing.id() == nd.id() {
                    continue 'seek; // duplicate
                }
            }
            nodes.push(nd);
        }
        nodes
    }

    /// Go `Close`.
    pub fn close(&self) {
        // dropping the sender wakes the expirer so it terminates
        self.quit.lock().unwrap().take();
        let _ = self.lvl.close();
    }
}

fn expirer(lvl: Arc<dyn KeyValueStore>, rx: std::sync::mpsc::Receiver<()>) {
    loop {
        match rx.recv_timeout(DB_CLEANUP_CYCLE) {
            Err(RecvTimeoutError::Timeout) => expire_nodes(&*lvl),
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

static ZERO_IP: IpAddr = IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED);

pub(crate) fn node_key(id: &ID) -> Vec<u8> {
    let mut key = DB_NODE_PREFIX.as_bytes().to_vec();
    key.extend_from_slice(&id.0);
    key.push(b':');
    key.extend_from_slice(DB_DISCOVER_ROOT.as_bytes());
    key
}

/// Go `splitNodeKey`: returns the node ID of the key and the rest of the key.
pub(crate) fn split_node_key(key: &[u8]) -> (ID, Vec<u8>) {
    if !key.starts_with(DB_NODE_PREFIX.as_bytes()) {
        return (ID::default(), Vec::new());
    }
    let item = &key[DB_NODE_PREFIX.len()..];
    let mut id = ID::default();
    id.0.copy_from_slice(&item[..32]);
    (id, item[33..].to_vec())
}

/// Go `nodeItemKey`: returns the database key for a node metadata field.
pub(crate) fn node_item_key(id: &ID, ip: Option<&IpAddr>, field: &str) -> Vec<u8> {
    let ip16 = to16(ip.expect("invalid IP"));
    let mut out = node_key(id);
    out.push(b':');
    out.extend_from_slice(&ip16);
    out.push(b':');
    out.extend_from_slice(field.as_bytes());
    out
}

/// Go `splitNodeItemKey`: returns the components of a key created by `nodeItemKey`.
pub(crate) fn split_node_item_key(key: &[u8]) -> (ID, Option<IpAddr>, String) {
    let (id, rest) = split_node_key(key);
    if rest == DB_DISCOVER_ROOT.as_bytes() {
        return (id, None, String::new());
    }
    let rest = &rest[DB_DISCOVER_ROOT.len() + 1..];
    let ip16: [u8; 16] = rest[..16].try_into().unwrap();
    let ip = match to4(&IpAddr::from(ip16)) {
        Some(b) => IpAddr::from(b),
        None => IpAddr::from(ip16),
    };
    let field = String::from_utf8_lossy(&rest[16 + 1..]).into_owned();
    (id, Some(ip), field)
}

fn v5_key(id: &ID, ip: &IpAddr, field: &str) -> Vec<u8> {
    let mut out = DB_NODE_PREFIX.as_bytes().to_vec();
    out.push(b':');
    // Go: bytes.Join([]{"n:", id, "v5", ip16, field}, ":")
    out.truncate(0);
    out.extend_from_slice(DB_NODE_PREFIX.as_bytes());
    out.push(b':');
    out.extend_from_slice(&id.0);
    out.push(b':');
    out.extend_from_slice(DB_DISCV5_ROOT.as_bytes());
    out.push(b':');
    out.extend_from_slice(&to16(ip));
    out.push(b':');
    out.extend_from_slice(field.as_bytes());
    out
}

/// Go `localItemKey`: returns the key of a local node item.
fn local_item_key(id: &ID, field: &str) -> Vec<u8> {
    let mut key = DB_LOCAL_PREFIX.as_bytes().to_vec();
    key.extend_from_slice(&id.0);
    key.push(b':');
    key.extend_from_slice(field.as_bytes());
    key
}

/// Go `mustDecodeNode`.
fn must_decode_node(id: &[u8], data: &[u8]) -> Node {
    let r = Record::decode(data)
        .unwrap_or_else(|e| panic!("p2p/enode: can't decode node {} in DB: {}", hex::encode(id), e));
    let mut nid = ID::default();
    nid.0.copy_from_slice(&id[..32]);
    Node::from_parts(r, nid)
}

/// Go `deleteRange`.
fn delete_range(db: &dyn KeyValueStore, prefix: &[u8]) {
    let mut it = db.new_iterator(prefix, &[]);
    while it.next() {
        let k = it.key().to_vec();
        let _ = db.delete(&k);
    }
    it.release();
}

/// Go `expireNodes`.
fn expire_nodes(db: &dyn KeyValueStore) {
    let mut it = db.new_iterator(DB_NODE_PREFIX.as_bytes(), &[]);
    if !it.next() {
        return;
    }
    let threshold = unix_secs(SystemTime::now() - DB_NODE_EXPIRATION);
    let mut youngest_pong: i64 = 0;
    let mut at_end = false;
    while !at_end {
        let (id, ip, field) = split_node_item_key(it.key());
        if field == DB_NODE_PONG {
            let (time, _) = varint(it.value());
            if time > youngest_pong {
                youngest_pong = time;
            }
            if time < threshold {
                // Last pong receive timestamp is older than threshold, delete fields belonging to
                // this ID/IP combination.
                delete_range(db, &node_item_key(&id, ip.as_ref(), ""));
            }
        }
        at_end = !it.next();
        let next_id = if at_end { ID::default() } else { split_node_key(it.key()).0 };
        if at_end || next_id != id {
            // We've moved beyond the last entry of the current ID. All fields of the node
            // that are not pong-related have been deleted if the last pong is older than
            // threshold; delete the node itself if so.
            if youngest_pong > 0 && youngest_pong < threshold {
                delete_range(db, &node_key(&id));
            }
            youngest_pong = 0;
        }
    }
    it.release();
}

/// Go `nextNode`: reads the next node record from the iterator (the iterator is at its first
/// element or not started).
fn next_node(it: &mut dyn quorum_ethdb::DbIterator) -> Option<Node> {
    while it.next() {
        let (id, rest) = split_node_key(it.key());
        if rest != DB_DISCOVER_ROOT.as_bytes() {
            continue;
        }
        return Some(must_decode_node(&id.0, it.value()));
    }
    None
}
