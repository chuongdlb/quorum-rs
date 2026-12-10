//! Port of `eth/protocols/snap/sync.go`: the snap syncer, an Ethereum account and storage trie
//! syncer based on snapshots and the `snap` protocol. Its purpose is to download all the
//! accounts and storage slots from remote peers and reassemble chunks of the state trie, on top
//! of which a state sync (the heal phase) fixes any gaps / overlaps.
//!
//! Concurrency model. Go keeps one `Syncer` struct, mutates the lock protected part from the
//! peer threads (`OnAccounts`, ...) and the timers, and everything else only from the sync run
//! loop. Here the lock protected part is [`Shared`] (peers, idlers, running requests, root),
//! the run loop's part is [`Run`] (tasks, healer, counters). The run loop takes `run` before
//! `shared`; the peer callbacks only ever take `shared`. Tasks are referenced by id instead of
//! by pointer. A request that was reverted is `stale`; deliveries and failure notifications
//! travel to the run loop as [`Event`]s on a channel that exists for one sync cycle only.
//!
//! The persisted progress (`rawdb.WriteSnapshotSyncStatus`) is Go's `json.Marshal` of
//! `syncProgress`, byte for byte compatible in both directions: hashes as `0x` hex strings,
//! `common.StorageSize` (a float64) as a JSON number, `SubTasks` keyed by account hash.

use super::peer::Peer;
use super::protocol::{TrieNodePathSet, ByteList};
use super::range::{inc_hash, HashRange};
use quorum_common::ruint::aliases::U512;
use quorum_common::{keccak256, Hash, U256};
use quorum_ethdb::rawdb;
use quorum_ethdb::{Batch, Database, HookedBatch, KeyValueReader, KeyValueWriter, IDEAL_BATCH_SIZE};
use quorum_p2p::util::{BoxFuture, Signal};
use quorum_state::{new_state_sync, Account, StateSync, EMPTY_ROOT};
use quorum_trie::{verify_range_proof, LeafError, StackDb, StackTrie, SyncError, SyncPath, SyncResult};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::Notify;
use tokio::task::AbortHandle;

/// Go `maxRequestSize`: the maximum number of bytes to request from a remote peer.
pub const MAX_REQUEST_SIZE: u64 = 128 * 1024;

/// Go `maxStorageSetRequestCount`: the maximum number of contracts to request the storage of in
/// a single query.
pub const MAX_STORAGE_SET_REQUEST_COUNT: usize = (MAX_REQUEST_SIZE / 1024) as usize;

/// Go `maxCodeRequestCount`: the maximum number of bytecode blobs to request in a single query.
pub const MAX_CODE_REQUEST_COUNT: usize = (MAX_REQUEST_SIZE / (24 * 1024) * 4) as usize;

/// Go `maxTrieRequestCount`: the maximum number of trie node blobs to request in a single query.
pub const MAX_TRIE_REQUEST_COUNT: usize = 256;

/// Go `accountConcurrency`: the number of chunks to split the account trie into to allow
/// concurrent retrievals.
pub const ACCOUNT_CONCURRENCY: usize = 16;

/// Go `storageConcurrency`: the number of chunks to split the a large contract storage trie
/// into to allow concurrent retrievals.
pub const STORAGE_CONCURRENCY: usize = 16;

/// Go `requestTimeout`: the maximum time a peer is allowed to spend on serving a single network
/// request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Go `ErrCancelled`: returned from snap syncing if the operation was prematurely terminated.
pub const ERR_CANCELLED: &str = "sync cancelled";

/// The error of [`Syncer::sync`] (Go only ever returns `ErrCancelled`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(ERR_CANCELLED)
    }
}

impl std::error::Error for Cancelled {}

/// Go `SyncPeer`: abstracts out the methods required for a peer to be synced against with the
/// goal of allowing the construction of mock peers without the full blown networking.
pub trait SyncPeer: Send + Sync + 'static {
    /// Go `ID`: retrieves the peer's unique identifier.
    fn id(&self) -> &str;

    /// Go `RequestAccountRange`: fetches a batch of accounts rooted in a specific account trie,
    /// starting with the origin.
    fn request_account_range(&self, id: u64, root: Hash, origin: Hash, limit: Hash, bytes: u64) -> BoxFuture<'_, Result<(), String>>;

    /// Go `RequestStorageRanges`: fetches a batch of storage slots belonging to one or more
    /// accounts. If slots from only one account is requested, an origin marker may also be used.
    fn request_storage_ranges(&self, id: u64, root: Hash, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, bytes: u64) -> BoxFuture<'_, Result<(), String>>;

    /// Go `RequestByteCodes`: fetches a batch of bytecodes by hash.
    fn request_byte_codes(&self, id: u64, hashes: Vec<Hash>, bytes: u64) -> BoxFuture<'_, Result<(), String>>;

    /// Go `RequestTrieNodes`: fetches a batch of account or storage trie nodes rooted in a
    /// specific state trie.
    fn request_trie_nodes(&self, id: u64, root: Hash, paths: Vec<TrieNodePathSet>, bytes: u64) -> BoxFuture<'_, Result<(), String>>;
}

impl SyncPeer for Peer {
    fn id(&self) -> &str {
        Peer::id(self)
    }

    fn request_account_range(&self, id: u64, root: Hash, origin: Hash, limit: Hash, bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { Peer::request_account_range(self, id, root, origin, limit, bytes).await.map_err(|e| e.to_string()) })
    }

    fn request_storage_ranges(&self, id: u64, root: Hash, accounts: Vec<Hash>, origin: Vec<u8>, limit: Vec<u8>, bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { Peer::request_storage_ranges(self, id, root, accounts, origin, limit, bytes).await.map_err(|e| e.to_string()) })
    }

    fn request_byte_codes(&self, id: u64, hashes: Vec<Hash>, bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { Peer::request_byte_codes(self, id, hashes, bytes).await.map_err(|e| e.to_string()) })
    }

    fn request_trie_nodes(&self, id: u64, root: Hash, paths: Vec<TrieNodePathSet>, bytes: u64) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { Peer::request_trie_nodes(self, id, root, paths, bytes).await.map_err(|e| e.to_string()) })
    }
}

// ------------------------------------------------------------------------------------------
// requests and responses

/// The `time.Timer` of a request: armed, fired or stopped (Go `Stop` reports whether the timer
/// was stopped before it fired).
struct Timer {
    /// 0 armed, 1 fired, 2 stopped
    state: AtomicU8,
    abort: Mutex<Option<AbortHandle>>,
}

impl Timer {
    fn new() -> Timer {
        Timer { state: AtomicU8::new(0), abort: Mutex::new(None) }
    }

    /// Go `time.AfterFunc`.
    fn start(self: &Arc<Self>, after: Duration, f: impl FnOnce() + Send + 'static) {
        let me = self.clone();
        let h = tokio::spawn(async move {
            tokio::time::sleep(after).await;
            if me.state.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                f();
            }
        });
        *self.abort.lock().unwrap() = Some(h.abort_handle());
    }

    /// Go `Timer.Stop`: true if the call stops the timer, false if it already fired (or was
    /// stopped).
    fn stop(&self) -> bool {
        if self.state.compare_exchange(0, 2, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            if let Some(h) = self.abort.lock().unwrap().take() {
                h.abort();
            }
            return true;
        }
        false
    }
}

/// What every request has in common: the peer and request id, the timeout and the channels of
/// the sync cycle it belongs to.
struct ReqBase {
    /// Peer to which this request is assigned
    peer: String,
    /// Request ID of this request
    id: u64,
    /// Timer to track delivery timeout
    timeout: Arc<Timer>,
    /// Flag to signal the request was dropped
    stale: AtomicBool,
    cycle: Arc<Cycle>,
}

impl ReqBase {
    fn new(peer: String, id: u64, cycle: &Arc<Cycle>) -> ReqBase {
        ReqBase { peer, id, timeout: Arc::new(Timer::new()), stale: AtomicBool::new(false), cycle: cycle.clone() }
    }

    /// The `select { case ch <- x: case <-cancel: case <-stale: }` of Go.
    fn notify(&self, ev: Event) {
        if self.cycle.cancel.is_fired() || self.stale.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.cycle.tx.send(ev);
    }
}

/// The channels of one sync cycle. They are ephemeral so that nothing stale is delivered on a
/// persistent channel across syncs.
struct Cycle {
    tx: UnboundedSender<Event>,
    cancel: Signal,
}

/// Go `accountRequest`: tracks a pending account range request to ensure responses are to
/// actual requests and to validate any security constraints.
struct AccountReq {
    base: ReqBase,
    /// First account requested to allow continuation checks
    origin: Hash,
    /// Last account requested to allow non-overlapping chunking
    limit: Hash,
    /// Task which this request is filling
    task: u64,
}

/// Go `accountResponse`: an already Merkle-verified remote response to an account range
/// request.
struct AccountResponse {
    task: u64,
    /// Account hashes in the returned range
    hashes: Vec<Hash>,
    /// Expanded accounts in the returned range
    accounts: Vec<Account>,
    /// Whether the account range has a continuation
    cont: bool,
}

/// Go `bytecodeRequest`.
struct BytecodeReq {
    base: ReqBase,
    /// Bytecode hashes to validate responses
    hashes: Vec<Hash>,
    task: u64,
}

/// Go `bytecodeResponse`.
struct BytecodeResponse {
    task: u64,
    /// Hashes of the bytecode to avoid double hashing
    hashes: Vec<Hash>,
    /// Actual bytecodes to store into the database (None = missing)
    codes: Vec<Option<Vec<u8>>>,
}

/// Go `storageRequest`.
struct StorageReq {
    base: ReqBase,
    /// Account hashes to validate responses
    accounts: Vec<Hash>,
    /// Storage roots to validate responses
    roots: Vec<Hash>,
    /// First storage slot requested to allow continuation checks
    origin: Hash,
    /// Last storage slot requested to allow non-overlapping chunking
    #[allow(dead_code)]
    limit: Hash,
    /// Task which this response belongs to
    main_task: u64,
    /// Task which this response is filling
    sub_task: Option<u64>,
}

/// Go `storageResponse`.
struct StorageResponse {
    main_task: u64,
    sub_task: Option<u64>,
    /// Account hashes requested, may be only partially filled
    accounts: Vec<Hash>,
    /// Storage roots requested, may be only partially filled
    roots: Vec<Hash>,
    /// Storage slot hashes in the returned range
    hashes: Vec<Vec<Hash>>,
    /// Storage slot values in the returned range
    slots: Vec<Vec<Vec<u8>>>,
    /// Whether the last storage range has a continuation
    cont: bool,
}

/// Go `trienodeHealRequest`.
struct TrienodeHealReq {
    base: ReqBase,
    /// Trie node hashes to validate responses
    hashes: Vec<Hash>,
    /// Trie node paths requested for rescheduling
    paths: Vec<SyncPath>,
}

/// Go `trienodeHealResponse`.
struct TrienodeHealResponse {
    hashes: Vec<Hash>,
    paths: Vec<SyncPath>,
    nodes: Vec<Option<Vec<u8>>>,
}

/// Go `bytecodeHealRequest`.
struct BytecodeHealReq {
    base: ReqBase,
    hashes: Vec<Hash>,
}

/// Go `bytecodeHealResponse`.
struct BytecodeHealResponse {
    hashes: Vec<Hash>,
    codes: Vec<Option<Vec<u8>>>,
}

/// What the run loop waits for besides the cancellation and the `update` notification.
enum Event {
    PeerJoin,
    PeerDrop(String),
    AccountFail(Arc<AccountReq>),
    BytecodeFail(Arc<BytecodeReq>),
    StorageFail(Arc<StorageReq>),
    TrienodeHealFail(Arc<TrienodeHealReq>),
    BytecodeHealFail(Arc<BytecodeHealReq>),
    AccountResp(AccountResponse),
    BytecodeResp(BytecodeResponse),
    StorageResp(StorageResponse),
    TrienodeHealResp(TrienodeHealResponse),
    BytecodeHealResp(BytecodeHealResponse),
}

// ------------------------------------------------------------------------------------------
// tasks

type GenBatch = Arc<HookedBatch>;

/// Go `accountTask`: the sync task for a chunk of the account snapshot.
struct AccountTask {
    /// Runtime identity (the Go code uses the pointer)
    id: u64,

    // These fields get serialized to the database on shutdown
    /// Next account to sync in this interval
    next: Hash,
    /// Last account to sync in this interval
    last: Hash,
    /// Storage intervals needing fetching for large contracts
    sub_tasks: BTreeMap<Hash, Vec<StorageTask>>,

    // These fields are internals used during runtime
    /// Pending request (id) to fill this task
    req: Option<u64>,
    /// Validate response filling this task
    res: Option<AccountResponse>,
    /// Number of pending subtasks for this round
    pend: i64,

    /// Flags whether the filling accounts need code retrieval
    need_code: Vec<bool>,
    /// Flags whether the filling accounts need storage retrieval
    need_state: Vec<bool>,
    /// Flags whether the filling accounts's state was chunked and need healing
    need_heal: Vec<bool>,

    /// Code hashes that need retrieval
    code_tasks: HashSet<Hash>,
    /// Account hashes->roots that need full state retrieval
    state_tasks: HashMap<Hash, Hash>,

    /// Batch used by the node generator
    gen_batch: GenBatch,
    /// Node generator from storage slots
    gen_trie: StackTrie,

    /// Flag whether the task can be removed
    done: bool,
}

/// Go `storageTask`: the sync task for a chunk of the storage snapshot.
struct StorageTask {
    id: u64,
    /// Next account to sync in this interval
    next: Hash,
    /// Last account to sync in this interval
    last: Hash,

    /// Storage root hash for this instance
    root: Hash,
    /// Pending request (id) to fill this task
    req: Option<u64>,

    gen_batch: GenBatch,
    gen_trie: StackTrie,

    done: bool,
}

/// Go `healTask`: the sync task for healing the snap-synced chunk boundaries.
struct HealTask {
    /// State trie sync scheduler defining the tasks
    scheduler: StateSync,
    /// Set of trie node tasks currently queued for retrieval
    trie_tasks: HashMap<Hash, SyncPath>,
    /// Set of byte code tasks currently queued for retrieval
    code_tasks: HashSet<Hash>,
}

impl AccountTask {
    fn sub_task_mut(&mut self, id: u64) -> Option<&mut StorageTask> {
        self.sub_tasks.values_mut().flatten().find(|t| t.id == id)
    }
}

/// The counters of the persisted progress (Go `syncProgress` minus the tasks).
#[derive(Default, Clone, Copy)]
struct Counters {
    account_synced: u64,
    bytecode_synced: u64,
    bytecode_bytes: u64,
    storage_synced: u64,
    trienode_heal_synced: u64,
    trienode_heal_bytes: u64,
    trienode_heal_dups: u64,
    trienode_heal_nops: u64,
    bytecode_heal_synced: u64,
    bytecode_heal_bytes: u64,
    bytecode_heal_dups: u64,
    bytecode_heal_nops: u64,
}

/// The raw flat state counters of the heal phase (updated by the `onHealState` callback).
#[derive(Default)]
struct HealStats {
    account_healed: AtomicU64,
    account_healed_bytes: AtomicU64,
    storage_healed: AtomicU64,
    storage_healed_bytes: AtomicU64,
}

/// What Go protects with `Syncer.lock`: the peers, their idle markers, the running requests,
/// the root and the snapped flag.
#[derive(Default)]
struct Shared {
    /// Current state trie root being synced
    root: Hash,
    /// Flag to signal that snap phase is done
    snapped: bool,
    /// Currently active peers to download from
    peers: HashMap<String, Arc<dyn SyncPeer>>,

    /// Peers that failed to deliver state data
    stateless_peers: HashSet<String>,
    /// Peers that aren't serving account requests
    account_idlers: HashSet<String>,
    /// Peers that aren't serving bytecode requests
    bytecode_idlers: HashSet<String>,
    /// Peers that aren't serving storage requests
    storage_idlers: HashSet<String>,
    /// Peers that aren't serving trie node requests
    trienode_heal_idlers: HashSet<String>,
    /// Peers that aren't serving bytecode requests
    bytecode_heal_idlers: HashSet<String>,

    account_reqs: HashMap<u64, Arc<AccountReq>>,
    bytecode_reqs: HashMap<u64, Arc<BytecodeReq>>,
    storage_reqs: HashMap<u64, Arc<StorageReq>>,
    trienode_heal_reqs: HashMap<u64, Arc<TrienodeHealReq>>,
    bytecode_heal_reqs: HashMap<u64, Arc<BytecodeHealReq>>,
}

/// What only the run loop touches.
struct Run {
    /// Current account task set being synced
    tasks: Vec<AccountTask>,
    /// Current state healing task being executed
    healer: Option<HealTask>,
    counters: Counters,
    /// Time instance when snapshot sync started
    start_time: Option<Instant>,
    /// Time instance when status was last reported
    log_time: Instant,
    next_id: u64,
}

impl Run {
    fn next_task_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn task_index(&self, id: u64) -> Option<usize> {
        self.tasks.iter().position(|t| t.id == id)
    }

    fn healer(&mut self) -> &mut HealTask {
        self.healer.as_mut().expect("the healer is set while syncing")
    }
}

/// Go `Syncer`: an Ethereum account and storage trie syncer based on snapshots and the snap
/// protocol.
///
/// Every network request has a variety of failure events:
///   - The peer disconnects after task assignment, failing to send the request
///   - The peer disconnects after sending the request, before delivering on it
///   - The peer remains connected, but does not deliver a response in time
///   - The peer delivers a stale response after a previous timeout
///   - The peer delivers a refusal to serve the requested state
pub struct Syncer {
    /// Database to store the trie nodes into (and dedup)
    db: Arc<dyn Database>,
    shared: Mutex<Shared>,
    run: Mutex<Run>,
    /// Notification channel for possible sync progression (Go: a channel with capacity one)
    update: Notify,
    /// The event channel of the running sync cycle (Go `peerJoin`/`peerDrop` feeds)
    events: Mutex<Option<UnboundedSender<Event>>>,

    /// Number of account trie bytes persisted to disk (a `StorageSize`, bumped by the batches)
    account_bytes: Arc<AtomicU64>,
    /// Number of storage trie bytes persisted to disk
    storage_bytes: Arc<AtomicU64>,
    heal_stats: Arc<HealStats>,
    /// Shared batch writer used for persisting raw states
    state_writer: Arc<HookedBatch>,

    /// Go `requestTimeout` (a variable that the tests change)
    request_timeout_ms: AtomicU64,
    /// Go `accountConcurrency`
    account_concurrency: AtomicUsize,
}

impl Syncer {
    /// Go `NewSyncer`: creates a new snapshot syncer to download the Ethereum state over the
    /// snap protocol.
    pub fn new(db: Arc<dyn Database>) -> Arc<Syncer> {
        let state_writer = Arc::new(HookedBatch { batch: db.new_batch(), on_put: None, on_delete: None });
        Arc::new(Syncer {
            db,
            shared: Mutex::new(Shared::default()),
            run: Mutex::new(Run { tasks: Vec::new(), healer: None, counters: Counters::default(), start_time: None, log_time: Instant::now(), next_id: 0 }),
            update: Notify::new(),
            events: Mutex::new(None),
            account_bytes: Arc::new(AtomicU64::new(0)),
            storage_bytes: Arc::new(AtomicU64::new(0)),
            heal_stats: Arc::new(HealStats::default()),
            state_writer,
            request_timeout_ms: AtomicU64::new(REQUEST_TIMEOUT.as_millis() as u64),
            account_concurrency: AtomicUsize::new(ACCOUNT_CONCURRENCY),
        })
    }

    /// The database the syncer writes to.
    pub fn db(&self) -> &Arc<dyn Database> {
        &self.db
    }

    /// What the last (or running) sync has downloaded: accounts, bytecodes, storage slots and
    /// the healed trie nodes (the counters Go logs and persists).
    pub fn totals(&self) -> (u64, u64, u64, u64) {
        let run = self.run.lock().unwrap();
        (run.counters.account_synced, run.counters.bytecode_synced, run.counters.storage_synced, run.counters.trienode_heal_synced)
    }

    /// Changes `requestTimeout` (the Go tests set the variable).
    pub fn set_request_timeout(&self, d: Duration) {
        self.request_timeout_ms.store(d.as_millis() as u64, Ordering::SeqCst);
    }

    /// Changes `accountConcurrency` (the Go tests set the variable).
    pub fn set_account_concurrency(&self, n: usize) {
        self.account_concurrency.store(n, Ordering::SeqCst);
    }

    fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms.load(Ordering::SeqCst))
    }

    /// Go `Register`: injects a new data source into the syncer's peerset.
    pub fn register(&self, peer: Arc<dyn SyncPeer>) -> Result<(), String> {
        // Make sure the peer is not registered yet
        let id = peer.id().to_string();
        {
            let mut s = self.shared.lock().unwrap();
            if s.peers.contains_key(&id) {
                quorum_log::error!("Snap peer already registered", "id" => id.as_str());
                return Err("already registered".into());
            }
            s.peers.insert(id.clone(), peer);

            // Mark the peer as idle, even if no sync is running
            s.account_idlers.insert(id.clone());
            s.storage_idlers.insert(id.clone());
            s.bytecode_idlers.insert(id.clone());
            s.trienode_heal_idlers.insert(id.clone());
            s.bytecode_heal_idlers.insert(id);
        }
        // Notify any active syncs that a new peer can be assigned data
        self.send_event(Event::PeerJoin);
        Ok(())
    }

    /// Go `Unregister`: removes a data source from the syncer's peerset.
    pub fn unregister(&self, id: &str) -> Result<(), String> {
        // Remove all traces of the peer from the registry
        {
            let mut s = self.shared.lock().unwrap();
            if s.peers.remove(id).is_none() {
                quorum_log::error!("Snap peer not registered", "id" => id);
                return Err("not registered".into());
            }
            // Remove status markers, even if no sync is running
            s.stateless_peers.remove(id);

            s.account_idlers.remove(id);
            s.storage_idlers.remove(id);
            s.bytecode_idlers.remove(id);
            s.trienode_heal_idlers.remove(id);
            s.bytecode_heal_idlers.remove(id);
        }
        // Notify any active syncs that pending requests need to be reverted
        self.send_event(Event::PeerDrop(id.to_string()));
        Ok(())
    }

    fn send_event(&self, ev: Event) {
        if let Some(tx) = self.events.lock().unwrap().as_ref() {
            let _ = tx.send(ev);
        }
    }

    /// Go `Sync`: starts (or resumes a previous) sync cycle to iterate over an state trie with
    /// the given root and reconstruct the nodes based on the snapshot leaves. Previously
    /// downloaded segments will not be redownloaded of fixed, rather any errors will be healed
    /// after the leaves are fully accumulated.
    pub async fn sync(self: &Arc<Self>, root: Hash, cancel: Signal) -> Result<(), Cancelled> {
        // Move the trie root from any previous value, revert stateless markers for any peers
        // and initialize the syncer if it was not yet run
        {
            let mut s = self.shared.lock().unwrap();
            s.root = root;
            s.stateless_peers = HashSet::new();
        }
        {
            let mut run = self.run.lock().unwrap();
            run.healer = Some(HealTask {
                scheduler: self.new_heal_scheduler(root),
                trie_tasks: HashMap::new(),
                code_tasks: HashSet::new(),
            });
            if run.start_time.is_none() {
                run.start_time = Some(Instant::now());
            }
            // Retrieve the previous sync status from the database and abort if already synced
            self.load_sync_status(&mut run);
            if run.tasks.is_empty() && run.healer().scheduler.pending() == 0 {
                quorum_log::debug!("Snapshot sync already completed");
                return Ok(());
            }
        }
        quorum_log::debug!("Starting snapshot sync cycle", "root" => format!("{root:x}"));

        // Keep scheduling sync tasks. The channel is ephemeral: a data race must not
        // accidentally deliver something stale on a persistent channel across syncs.
        let (tx, rx) = unbounded_channel();
        *self.events.lock().unwrap() = Some(tx.clone());
        let cycle = Arc::new(Cycle { tx, cancel });

        let result = self.sync_loop(&cycle, rx).await;

        // Go's deferred calls, in their order of execution. Unsubscribe from the peer events:
        *self.events.lock().unwrap() = None;
        // Whether sync completed or not, disregard any future packets
        quorum_log::debug!("Terminating snapshot sync cycle", "root" => format!("{root:x}"));
        {
            let mut s = self.shared.lock().unwrap();
            s.account_reqs.clear();
            s.storage_reqs.clear();
            s.bytecode_reqs.clear();
            s.trienode_heal_reqs.clear();
            s.bytecode_heal_reqs.clear();
        }
        let mut run = self.run.lock().unwrap();
        self.report(&mut run, true);
        // Flush out the last committed raw states
        if self.state_writer.value_size() > 0 {
            let _ = self.state_writer.write();
            self.state_writer.reset();
        }
        // Persist any progress, independent of failure
        for i in 0..run.tasks.len() {
            let Run { tasks, counters, .. } = &mut *run;
            self.forward_account_task(&mut tasks[i], &mut counters.account_synced);
        }
        self.clean_account_tasks(&mut run);
        self.save_sync_status(&mut run);
        result
    }

    async fn sync_loop(self: &Arc<Self>, cycle: &Arc<Cycle>, mut rx: UnboundedReceiver<Event>) -> Result<(), Cancelled> {
        let cancel = cycle.cancel.clone();
        loop {
            {
                let mut run = self.run.lock().unwrap();
                // Remove all completed tasks and terminate sync if everything's done
                self.clean_storage_tasks(&mut run);
                self.clean_account_tasks(&mut run);
                if run.tasks.is_empty() && run.healer().scheduler.pending() == 0 {
                    return Ok(());
                }
                // Assign all the data retrieval tasks to any free peers
                self.assign_account_tasks(&mut run, cycle);
                self.assign_bytecode_tasks(&mut run, cycle);
                self.assign_storage_tasks(&mut run, cycle);

                if run.tasks.is_empty() {
                    // Sync phase done, run heal phase
                    self.assign_trienode_heal_tasks(&mut run, cycle);
                    self.assign_bytecode_heal_tasks(&mut run, cycle);
                }
            }
            // Wait for something to happen
            let ev = tokio::select! {
                // Something happened (new peer, delivery, timeout), recheck tasks
                _ = self.update.notified() => None,
                ev = rx.recv() => ev,
                _ = cancel.wait() => return Err(Cancelled),
            };
            if let Some(ev) = ev {
                let mut run = self.run.lock().unwrap();
                match ev {
                    // A new peer joined, try to schedule it new tasks
                    Event::PeerJoin => {}
                    Event::PeerDrop(id) => self.revert_requests(&mut run, &id),

                    Event::AccountFail(req) => self.revert_account_request(&mut run, &req),
                    Event::BytecodeFail(req) => self.revert_bytecode_request(&mut run, &req),
                    Event::StorageFail(req) => self.revert_storage_request(&mut run, &req),
                    Event::TrienodeHealFail(req) => self.revert_trienode_heal_request(&mut run, &req),
                    Event::BytecodeHealFail(req) => self.revert_bytecode_heal_request(&mut run, &req),

                    Event::AccountResp(res) => self.process_account_response(&mut run, res),
                    Event::BytecodeResp(res) => self.process_bytecode_response(&mut run, res),
                    Event::StorageResp(res) => self.process_storage_response(&mut run, res),
                    Event::TrienodeHealResp(res) => self.process_trienode_heal_response(&mut run, res),
                    Event::BytecodeHealResp(res) => self.process_bytecode_heal_response(&mut run, res),
                }
            }
            // Report stats if something meaningful happened
            let mut run = self.run.lock().unwrap();
            self.report(&mut run, false);
        }
    }

    /// The state sync scheduler of the heal phase (`state.NewStateSync(root, s.db, nil,
    /// s.onHealState)`).
    fn new_heal_scheduler(&self, root: Hash) -> StateSync {
        let db: Arc<dyn KeyValueReader + Send + Sync> = self.db.clone();
        let (writer, stats) = (self.state_writer.clone(), self.heal_stats.clone());
        let on_leaf = move |paths: &[Vec<u8>], value: &[u8]| -> Result<(), LeafError> {
            on_heal_state(&writer, &stats, paths, value);
            Ok(())
        };
        new_state_sync(root, db, None, Some(Arc::new(on_leaf)))
    }

    /// A batch whose insertions are counted in `counter` (Go `ethdb.HookedBatch`).
    fn hooked_batch(&self, counter: &Arc<AtomicU64>) -> GenBatch {
        let c = counter.clone();
        Arc::new(HookedBatch {
            batch: self.db.new_batch(),
            on_put: Some(Box::new(move |k: &[u8], v: &[u8]| {
                c.fetch_add((k.len() + v.len()) as u64, Ordering::SeqCst);
            })),
            on_delete: None,
        })
    }

    fn new_account_task(&self, run: &mut Run, next: Hash, last: Hash) -> AccountTask {
        let batch = self.hooked_batch(&self.account_bytes);
        AccountTask {
            id: run.next_task_id(),
            next,
            last,
            sub_tasks: BTreeMap::new(),
            req: None,
            res: None,
            pend: 0,
            need_code: Vec::new(),
            need_state: Vec::new(),
            need_heal: Vec::new(),
            code_tasks: HashSet::new(),
            state_tasks: HashMap::new(),
            gen_trie: StackTrie::new(Some(batch.clone() as StackDb)),
            gen_batch: batch,
            done: false,
        }
    }

    fn new_storage_task(&self, run: &mut Run, next: Hash, last: Hash, root: Hash) -> StorageTask {
        let batch = self.hooked_batch(&self.storage_bytes);
        StorageTask {
            id: run.next_task_id(),
            next,
            last,
            root,
            req: None,
            gen_trie: StackTrie::new(Some(batch.clone() as StackDb)),
            gen_batch: batch,
            done: false,
        }
    }

    /// Go `loadSyncStatus`: retrieves a previously aborted sync status from the database, or
    /// generates a fresh one if none is available.
    fn load_sync_status(&self, run: &mut Run) {
        // Go's ReadSnapshotSyncStatus ignores a missing entry
        let status = self.db.get(rawdb::SNAPSHOT_SYNC_STATUS_KEY).unwrap_or_default();
        if !status.is_empty() {
            match decode_progress(&status) {
                Err(e) => quorum_log::error!("Failed to decode snap sync status", "err" => e.as_str()),
                Ok(progress) => {
                    run.tasks.clear();
                    for t in progress.tasks {
                        quorum_log::debug!("Scheduled account sync task", "from" => format!("{:x}", t.next), "last" => format!("{:x}", t.last));
                        let mut task = self.new_account_task(run, t.next, t.last);
                        for (account, subtasks) in t.sub_tasks {
                            let list = subtasks.into_iter().map(|(next, last)| self.new_storage_task(run, next, last, Hash::default())).collect();
                            task.sub_tasks.insert(account, list);
                        }
                        run.tasks.push(task);
                    }
                    self.shared.lock().unwrap().snapped = run.tasks.is_empty();

                    run.counters = Counters {
                        account_synced: progress.account_synced,
                        bytecode_synced: progress.bytecode_synced,
                        bytecode_bytes: progress.bytecode_bytes,
                        storage_synced: progress.storage_synced,
                        trienode_heal_synced: progress.trienode_heal_synced,
                        trienode_heal_bytes: progress.trienode_heal_bytes,
                        bytecode_heal_synced: progress.bytecode_heal_synced,
                        bytecode_heal_bytes: progress.bytecode_heal_bytes,
                        ..Counters::default()
                    };
                    self.account_bytes.store(progress.account_bytes, Ordering::SeqCst);
                    self.storage_bytes.store(progress.storage_bytes, Ordering::SeqCst);
                    return;
                }
            }
        }
        // Either we've failed to decode the previus state, or there was none. Start a fresh
        // sync by chunking up the account range and scheduling them for retrieval.
        run.tasks.clear();
        run.counters = Counters::default();
        self.account_bytes.store(0, Ordering::SeqCst);
        self.storage_bytes.store(0, Ordering::SeqCst);

        let concurrency = self.account_concurrency.load(Ordering::SeqCst) as u64;
        let mut next = U256::ZERO;
        // step = 2^256 / concurrency - 1
        let step = (U256::MAX / U256::from(concurrency)) + U256::from((U256::MAX % U256::from(concurrency) + U256::from(1u64)) / U256::from(concurrency)) - U256::from(1u64);
        for i in 0..concurrency {
            let mut last = Hash((next.wrapping_add(step)).to_be_bytes());
            if i == concurrency - 1 {
                // Make sure we don't overflow if the step is not a proper divisor
                last = Hash([0xff; 32]);
            }
            let (from, to) = (Hash(next.to_be_bytes()), last);
            let task = self.new_account_task(run, from, to);
            run.tasks.push(task);
            quorum_log::debug!("Created account sync task", "from" => format!("{from:x}"), "last" => format!("{to:x}"));
            next = U256::from_be_bytes(last.0).wrapping_add(U256::from(1u64));
        }
    }

    /// Go `saveSyncStatus`: marshals the remaining sync tasks into the database.
    fn save_sync_status(&self, run: &mut Run) {
        // Serialize any partial progress to disk before spinning down
        for task in &run.tasks {
            if let Err(e) = task.gen_batch.write() {
                quorum_log::error!("Failed to persist account slots", "err" => e.to_string());
            }
            for subtask in task.sub_tasks.values().flatten() {
                if let Err(e) = subtask.gen_batch.write() {
                    quorum_log::error!("Failed to persist storage slots", "err" => e.to_string());
                }
            }
        }
        // Store the actual progress markers
        let status = encode_progress(run, self.account_bytes.load(Ordering::SeqCst), self.storage_bytes.load(Ordering::SeqCst));
        rawdb::write_snapshot_sync_status(&*self.db, status.as_bytes());
    }

    /// Go `cleanAccountTasks`: removes account range retrieval tasks that have already been
    /// completed.
    fn clean_account_tasks(&self, run: &mut Run) {
        // If the sync was already done before, don't even bother
        if run.tasks.is_empty() {
            return;
        }
        // Sync wasn't finished previously, check for any task that can be finalized
        run.tasks.retain(|t| !t.done);

        // If everything was just finalized just, generate the account trie and start heal
        if run.tasks.is_empty() {
            self.shared.lock().unwrap().snapped = true;

            // Push the final sync report
            self.report_sync_progress(run, true);
        }
    }

    /// Go `cleanStorageTasks`: iterates over all the account tasks and storage sub-tasks
    /// within, cleaning any that have been completed.
    fn clean_storage_tasks(&self, run: &mut Run) {
        let Run { tasks, counters, .. } = run;
        for task in tasks.iter_mut() {
            let accounts: Vec<Hash> = task.sub_tasks.keys().copied().collect();
            for account in accounts {
                // Remove storage range retrieval tasks that completed
                let subtasks = task.sub_tasks.get_mut(&account).unwrap();
                subtasks.retain(|t| !t.done);
                if !subtasks.is_empty() {
                    continue;
                }
                // If all storage chunks are done, mark the account as done too
                if let Some(res) = &task.res {
                    for (j, hash) in res.hashes.iter().enumerate() {
                        if *hash == account {
                            task.need_state[j] = false;
                        }
                    }
                }
                task.sub_tasks.remove(&account);
                task.pend -= 1;

                // If this was the last pending task, forward the account task
                if task.pend == 0 {
                    self.forward_account_task(task, &mut counters.account_synced);
                }
            }
        }
    }

    // --------------------------------------------------------------------------------------
    // assignment

    /// Go `assignAccountTasks`: attempts to match idle peers to pending account range
    /// retrievals.
    fn assign_account_tasks(self: &Arc<Self>, run: &mut Run, cycle: &Arc<Cycle>) {
        let mut guard = self.shared.lock().unwrap();
        let s = &mut *guard;

        // If there are no idle peers, short circuit assignment
        if s.account_idlers.is_empty() {
            return;
        }
        // Iterate over all the tasks and try to find a pending one
        for task in run.tasks.iter_mut() {
            // Skip any tasks already filling
            if task.req.is_some() || task.res.is_some() {
                continue;
            }
            // Task pending retrieval, try to find an idle peer. If no such peer exists, we
            // probably assigned tasks for all (or they are stateless). Abort the entire
            // assignment mechanism.
            let Some(idle) = pick_idle(&s.account_idlers, &s.stateless_peers) else { return };
            let peer = s.peers[&idle].clone();

            // Matched a pending task to an idle peer, allocate a unique request id
            let reqid = new_request_id(|id| s.account_reqs.contains_key(&id));

            // Generate the network query and send it to the peer
            let req = Arc::new(AccountReq { base: ReqBase::new(idle.clone(), reqid, cycle), origin: task.next, limit: task.last, task: task.id });
            let r = req.clone();
            let peer_id = idle.clone();
            req.base.timeout.start(self.request_timeout(), move || {
                quorum_log::debug!("Account range request timed out", "peer" => peer_id.as_str(), "reqid" => reqid);
                schedule_revert_account(&r);
            });
            s.account_reqs.insert(reqid, req.clone());
            s.account_idlers.remove(&idle);

            let root = s.root;
            tokio::spawn(async move {
                // Attempt to send the remote request and revert if it fails
                if let Err(e) = peer.request_account_range(reqid, root, req.origin, req.limit, MAX_REQUEST_SIZE).await {
                    quorum_log::debug!("Failed to request account range", "peer" => peer.id(), "err" => e.as_str());
                    schedule_revert_account(&req);
                }
            });

            // Inject the request into the task to block further assignments
            task.req = Some(reqid);
        }
    }

    /// Go `assignBytecodeTasks`: attempts to match idle peers to pending code retrievals.
    fn assign_bytecode_tasks(self: &Arc<Self>, run: &mut Run, cycle: &Arc<Cycle>) {
        let mut guard = self.shared.lock().unwrap();
        let s = &mut *guard;

        // If there are no idle peers, short circuit assignment
        if s.bytecode_idlers.is_empty() {
            return;
        }
        // Iterate over all the tasks and try to find a pending one
        for task in run.tasks.iter_mut() {
            // Skip any tasks not in the bytecode retrieval phase
            if task.res.is_none() {
                continue;
            }
            // Skip tasks that are already retrieving (or done with) all codes
            if task.code_tasks.is_empty() {
                continue;
            }
            let Some(idle) = pick_idle(&s.bytecode_idlers, &s.stateless_peers) else { return };
            let peer = s.peers[&idle].clone();

            let reqid = new_request_id(|id| s.bytecode_reqs.contains_key(&id));

            // Generate the network query and send it to the peer
            let hashes: Vec<Hash> = task.code_tasks.iter().take(MAX_CODE_REQUEST_COUNT).copied().collect();
            for h in &hashes {
                task.code_tasks.remove(h);
            }
            let req = Arc::new(BytecodeReq { base: ReqBase::new(idle.clone(), reqid, cycle), hashes: hashes.clone(), task: task.id });
            let r = req.clone();
            req.base.timeout.start(self.request_timeout(), move || {
                quorum_log::debug!("Bytecode request timed out", "reqid" => reqid);
                schedule_revert_bytecode(&r);
            });
            s.bytecode_reqs.insert(reqid, req.clone());
            s.bytecode_idlers.remove(&idle);

            tokio::spawn(async move {
                // Attempt to send the remote request and revert if it fails
                if let Err(e) = peer.request_byte_codes(reqid, hashes, MAX_REQUEST_SIZE).await {
                    quorum_log::debug!("Failed to request bytecodes", "err" => e.as_str());
                    schedule_revert_bytecode(&req);
                }
            });
        }
    }

    /// Go `assignStorageTasks`: attempts to match idle peers to pending storage range
    /// retrievals.
    fn assign_storage_tasks(self: &Arc<Self>, run: &mut Run, cycle: &Arc<Cycle>) {
        let mut guard = self.shared.lock().unwrap();
        let s = &mut *guard;

        // If there are no idle peers, short circuit assignment
        if s.storage_idlers.is_empty() {
            return;
        }
        // Iterate over all the tasks and try to find a pending one
        for task in run.tasks.iter_mut() {
            // Skip any tasks not in the storage retrieval phase
            if task.res.is_none() {
                continue;
            }
            // Skip tasks that are already retrieving (or done with) all small states
            if task.sub_tasks.is_empty() && task.state_tasks.is_empty() {
                continue;
            }
            let Some(idle) = pick_idle(&s.storage_idlers, &s.stateless_peers) else { return };
            let peer = s.peers[&idle].clone();

            let reqid = new_request_id(|id| s.storage_reqs.contains_key(&id));

            // Generate the network query and send it to the peer. If there are large contract
            // tasks pending, complete those before diving into even more new contracts.
            let mut accounts: Vec<Hash> = Vec::with_capacity(MAX_STORAGE_SET_REQUEST_COUNT);
            let mut roots: Vec<Hash> = Vec::with_capacity(MAX_STORAGE_SET_REQUEST_COUNT);
            let mut subtask: Option<(u64, Hash, Hash)> = None; // id, next, last
            'outer: for (account, subtasks) in task.sub_tasks.iter() {
                for st in subtasks {
                    // Skip any subtasks already filling
                    if st.req.is_some() {
                        continue;
                    }
                    // Found an incomplete storage chunk, schedule it
                    accounts.push(*account);
                    roots.push(st.root);
                    subtask = Some((st.id, st.next, st.last));
                    break 'outer; // Large contract chunks are downloaded individually
                }
            }
            if subtask.is_none() {
                // No large contract required retrieval, but small ones available
                let keys: Vec<Hash> = task.state_tasks.keys().copied().collect();
                for account in keys {
                    let root = task.state_tasks.remove(&account).unwrap();
                    accounts.push(account);
                    roots.push(root);

                    if accounts.len() >= MAX_STORAGE_SET_REQUEST_COUNT {
                        break;
                    }
                }
            }
            // If nothing was found, it means this task is actually already fully retrieving,
            // but large contracts are hard to detect. Skip to the next.
            if accounts.is_empty() {
                continue;
            }
            let (origin, limit) = match subtask {
                Some((_, next, last)) => (next, last),
                None => (Hash::default(), Hash::default()),
            };
            let req = Arc::new(StorageReq {
                base: ReqBase::new(idle.clone(), reqid, cycle),
                accounts: accounts.clone(),
                roots,
                origin,
                limit,
                main_task: task.id,
                sub_task: subtask.map(|t| t.0),
            });
            let r = req.clone();
            req.base.timeout.start(self.request_timeout(), move || {
                quorum_log::debug!("Storage request timed out", "reqid" => reqid);
                schedule_revert_storage(&r);
            });
            s.storage_reqs.insert(reqid, req.clone());
            s.storage_idlers.remove(&idle);

            let root = s.root;
            let (o, l) = if subtask.is_some() { (origin.0.to_vec(), limit.0.to_vec()) } else { (Vec::new(), Vec::new()) };
            tokio::spawn(async move {
                // Attempt to send the remote request and revert if it fails
                if let Err(e) = peer.request_storage_ranges(reqid, root, accounts, o, l, MAX_REQUEST_SIZE).await {
                    quorum_log::debug!("Failed to request storage", "err" => e.as_str());
                    schedule_revert_storage(&req);
                }
            });

            // Inject the request into the subtask to block further assignments
            if let Some((id, _, _)) = subtask {
                if let Some(st) = task.sub_task_mut(id) {
                    st.req = Some(reqid);
                }
            }
        }
    }

    /// Go `assignTrienodeHealTasks`: attempts to match idle peers to trie node requests to
    /// heal any trie errors caused by the snap sync's chunked retrieval model.
    fn assign_trienode_heal_tasks(self: &Arc<Self>, run: &mut Run, cycle: &Arc<Cycle>) {
        let mut guard = self.shared.lock().unwrap();
        let s = &mut *guard;

        // If there are no idle peers, short circuit assignment
        if s.trienode_heal_idlers.is_empty() {
            return;
        }
        let healer = run.healer();
        // Iterate over pending tasks and try to find a peer to retrieve with
        while !healer.trie_tasks.is_empty() || healer.scheduler.pending() > 0 {
            // If there are not enough trie tasks queued to fully assign, fill the queue from
            // the state sync scheduler. The trie synced schedules these together with
            // bytecodes, so we need to queue them combined.
            let have = healer.trie_tasks.len() + healer.code_tasks.len();
            let want = MAX_TRIE_REQUEST_COUNT + MAX_CODE_REQUEST_COUNT;
            if have < want {
                let (nodes, paths, codes) = healer.scheduler.missing(want - have);
                for (i, hash) in nodes.into_iter().enumerate() {
                    healer.trie_tasks.insert(hash, paths[i].clone());
                }
                for hash in codes {
                    healer.code_tasks.insert(hash);
                }
            }
            // If all the heal tasks are bytecodes or already downloading, bail
            if healer.trie_tasks.is_empty() {
                return;
            }
            let Some(idle) = pick_idle(&s.trienode_heal_idlers, &s.stateless_peers) else { return };
            let peer = s.peers[&idle].clone();

            let reqid = new_request_id(|id| s.trienode_heal_reqs.contains_key(&id));

            // Generate the network query and send it to the peer
            let keys: Vec<Hash> = healer.trie_tasks.keys().take(MAX_TRIE_REQUEST_COUNT).copied().collect();
            let mut hashes = Vec::with_capacity(keys.len());
            let mut paths = Vec::with_capacity(keys.len());
            let mut pathsets = Vec::with_capacity(keys.len());
            for hash in keys {
                let pathset = healer.trie_tasks.remove(&hash).unwrap();
                hashes.push(hash);
                paths.push(pathset.clone());
                pathsets.push(ByteList(pathset)); // TODO(karalabe): group requests by account hash
            }
            let req = Arc::new(TrienodeHealReq { base: ReqBase::new(idle.clone(), reqid, cycle), hashes, paths });
            let r = req.clone();
            req.base.timeout.start(self.request_timeout(), move || {
                quorum_log::debug!("Trienode heal request timed out", "reqid" => reqid);
                schedule_revert_trienode_heal(&r);
            });
            s.trienode_heal_reqs.insert(reqid, req.clone());
            s.trienode_heal_idlers.remove(&idle);

            let root = s.root;
            tokio::spawn(async move {
                // Attempt to send the remote request and revert if it fails
                if let Err(e) = peer.request_trie_nodes(reqid, root, pathsets, MAX_REQUEST_SIZE).await {
                    quorum_log::debug!("Failed to request trienode healers", "err" => e.as_str());
                    schedule_revert_trienode_heal(&req);
                }
            });
        }
    }

    /// Go `assignBytecodeHealTasks`: attempts to match idle peers to bytecode requests to
    /// heal any trie errors caused by the snap sync's chunked retrieval model.
    fn assign_bytecode_heal_tasks(self: &Arc<Self>, run: &mut Run, cycle: &Arc<Cycle>) {
        let mut guard = self.shared.lock().unwrap();
        let s = &mut *guard;

        // If there are no idle peers, short circuit assignment
        if s.bytecode_heal_idlers.is_empty() {
            return;
        }
        let healer = run.healer();
        // Iterate over pending tasks and try to find a peer to retrieve with
        while !healer.code_tasks.is_empty() || healer.scheduler.pending() > 0 {
            // If there are not enough trie tasks queued to fully assign, fill the queue from
            // the state sync scheduler. The trie synced schedules these together with trie
            // nodes, so we need to queue them combined.
            let have = healer.trie_tasks.len() + healer.code_tasks.len();
            let want = MAX_TRIE_REQUEST_COUNT + MAX_CODE_REQUEST_COUNT;
            if have < want {
                let (nodes, paths, codes) = healer.scheduler.missing(want - have);
                for (i, hash) in nodes.into_iter().enumerate() {
                    healer.trie_tasks.insert(hash, paths[i].clone());
                }
                for hash in codes {
                    healer.code_tasks.insert(hash);
                }
            }
            // If all the heal tasks are trienodes or already downloading, bail
            if healer.code_tasks.is_empty() {
                return;
            }
            let Some(idle) = pick_idle(&s.bytecode_heal_idlers, &s.stateless_peers) else { return };
            let peer = s.peers[&idle].clone();

            let reqid = new_request_id(|id| s.bytecode_heal_reqs.contains_key(&id));

            // Generate the network query and send it to the peer
            let hashes: Vec<Hash> = healer.code_tasks.iter().take(MAX_CODE_REQUEST_COUNT).copied().collect();
            for h in &hashes {
                healer.code_tasks.remove(h);
            }
            let req = Arc::new(BytecodeHealReq { base: ReqBase::new(idle.clone(), reqid, cycle), hashes: hashes.clone() });
            let r = req.clone();
            req.base.timeout.start(self.request_timeout(), move || {
                quorum_log::debug!("Bytecode heal request timed out", "reqid" => reqid);
                schedule_revert_bytecode_heal(&r);
            });
            s.bytecode_heal_reqs.insert(reqid, req.clone());
            s.bytecode_heal_idlers.remove(&idle);

            tokio::spawn(async move {
                // Attempt to send the remote request and revert if it fails
                if let Err(e) = peer.request_byte_codes(reqid, hashes, MAX_REQUEST_SIZE).await {
                    quorum_log::debug!("Failed to request bytecode healers", "err" => e.as_str());
                    schedule_revert_bytecode_heal(&req);
                }
            });
        }
    }

    // --------------------------------------------------------------------------------------
    // reverting

    /// Go `revertRequests`: locates all the currently pending requests from a particular peer
    /// and reverts them, rescheduling for others to fulfill.
    fn revert_requests(&self, run: &mut Run, peer: &str) {
        // Gather the requests first
        let (account_reqs, bytecode_reqs, storage_reqs, trienode_heal_reqs, bytecode_heal_reqs) = {
            let s = self.shared.lock().unwrap();
            (
                s.account_reqs.values().filter(|r| r.base.peer == peer).cloned().collect::<Vec<_>>(),
                s.bytecode_reqs.values().filter(|r| r.base.peer == peer).cloned().collect::<Vec<_>>(),
                s.storage_reqs.values().filter(|r| r.base.peer == peer).cloned().collect::<Vec<_>>(),
                s.trienode_heal_reqs.values().filter(|r| r.base.peer == peer).cloned().collect::<Vec<_>>(),
                s.bytecode_heal_reqs.values().filter(|r| r.base.peer == peer).cloned().collect::<Vec<_>>(),
            )
        };
        // Revert all the requests matching the peer
        for req in account_reqs {
            self.revert_account_request(run, &req);
        }
        for req in bytecode_reqs {
            self.revert_bytecode_request(run, &req);
        }
        for req in storage_reqs {
            self.revert_storage_request(run, &req);
        }
        for req in trienode_heal_reqs {
            self.revert_trienode_heal_request(run, &req);
        }
        for req in bytecode_heal_reqs {
            self.revert_bytecode_heal_request(run, &req);
        }
    }

    /// Go `revertAccountRequest`: cleans up an account range request and returns all failed
    /// retrieval tasks to the scheduler for reassignment.
    ///
    /// Note, this needs to run on the event runloop thread to reschedule to idle peers. On
    /// peer threads, use `schedule_revert_account`.
    fn revert_account_request(&self, run: &mut Run, req: &Arc<AccountReq>) {
        quorum_log::debug!("Reverting account request", "peer" => req.base.peer.as_str(), "reqid" => req.base.id);
        if req.base.stale.swap(true, Ordering::SeqCst) {
            quorum_log::trace!("Account request already reverted", "peer" => req.base.peer.as_str(), "reqid" => req.base.id);
            return;
        }
        // Remove the request from the tracked set
        self.shared.lock().unwrap().account_reqs.remove(&req.base.id);

        // If there's a timeout timer still running, abort it and mark the account task as
        // not-pending, ready for resheduling
        req.base.timeout.stop();
        if let Some(i) = run.task_index(req.task) {
            if run.tasks[i].req == Some(req.base.id) {
                run.tasks[i].req = None;
            }
        }
    }

    /// Go `revertBytecodeRequest`.
    fn revert_bytecode_request(&self, run: &mut Run, req: &Arc<BytecodeReq>) {
        quorum_log::debug!("Reverting bytecode request", "peer" => req.base.peer.as_str());
        if req.base.stale.swap(true, Ordering::SeqCst) {
            quorum_log::trace!("Bytecode request already reverted", "peer" => req.base.peer.as_str(), "reqid" => req.base.id);
            return;
        }
        self.shared.lock().unwrap().bytecode_reqs.remove(&req.base.id);

        // If there's a timeout timer still running, abort it and mark the code retrievals as
        // not-pending, ready for resheduling
        req.base.timeout.stop();
        if let Some(i) = run.task_index(req.task) {
            for hash in &req.hashes {
                run.tasks[i].code_tasks.insert(*hash);
            }
        }
    }

    /// Go `revertStorageRequest`.
    fn revert_storage_request(&self, run: &mut Run, req: &Arc<StorageReq>) {
        quorum_log::debug!("Reverting storage request", "peer" => req.base.peer.as_str());
        if req.base.stale.swap(true, Ordering::SeqCst) {
            quorum_log::trace!("Storage request already reverted", "peer" => req.base.peer.as_str(), "reqid" => req.base.id);
            return;
        }
        self.shared.lock().unwrap().storage_reqs.remove(&req.base.id);

        // If there's a timeout timer still running, abort it and mark the storage task as
        // not-pending, ready for resheduling
        req.base.timeout.stop();
        if let Some(i) = run.task_index(req.main_task) {
            let task = &mut run.tasks[i];
            if let Some(sub) = req.sub_task {
                if let Some(st) = task.sub_task_mut(sub) {
                    st.req = None;
                }
            } else {
                for (n, account) in req.accounts.iter().enumerate() {
                    task.state_tasks.insert(*account, req.roots[n]);
                }
            }
        }
    }

    /// Go `revertTrienodeHealRequest`.
    fn revert_trienode_heal_request(&self, run: &mut Run, req: &Arc<TrienodeHealReq>) {
        quorum_log::debug!("Reverting trienode heal request", "peer" => req.base.peer.as_str());
        if req.base.stale.swap(true, Ordering::SeqCst) {
            quorum_log::trace!("Trienode heal request already reverted", "peer" => req.base.peer.as_str(), "reqid" => req.base.id);
            return;
        }
        self.shared.lock().unwrap().trienode_heal_reqs.remove(&req.base.id);

        // If there's a timeout timer still running, abort it and mark the trie node
        // retrievals as not-pending, ready for resheduling
        req.base.timeout.stop();
        for (i, hash) in req.hashes.iter().enumerate() {
            run.healer().trie_tasks.insert(*hash, req.paths[i].clone());
        }
    }

    /// Go `revertBytecodeHealRequest`.
    fn revert_bytecode_heal_request(&self, run: &mut Run, req: &Arc<BytecodeHealReq>) {
        quorum_log::debug!("Reverting bytecode heal request", "peer" => req.base.peer.as_str());
        if req.base.stale.swap(true, Ordering::SeqCst) {
            quorum_log::trace!("Bytecode heal request already reverted", "peer" => req.base.peer.as_str(), "reqid" => req.base.id);
            return;
        }
        self.shared.lock().unwrap().bytecode_heal_reqs.remove(&req.base.id);

        // If there's a timeout timer still running, abort it and mark the code retrievals as
        // not-pending, ready for resheduling
        req.base.timeout.stop();
        for hash in &req.hashes {
            run.healer().code_tasks.insert(*hash);
        }
    }
}

fn schedule_revert_account(req: &Arc<AccountReq>) {
    req.base.notify(Event::AccountFail(req.clone()));
}

fn schedule_revert_bytecode(req: &Arc<BytecodeReq>) {
    req.base.notify(Event::BytecodeFail(req.clone()));
}

fn schedule_revert_storage(req: &Arc<StorageReq>) {
    req.base.notify(Event::StorageFail(req.clone()));
}

fn schedule_revert_trienode_heal(req: &Arc<TrienodeHealReq>) {
    req.base.notify(Event::TrienodeHealFail(req.clone()));
}

fn schedule_revert_bytecode_heal(req: &Arc<BytecodeHealReq>) {
    req.base.notify(Event::BytecodeHealFail(req.clone()));
}

/// An idle peer that did not reject a query in this sync cycle (if the peer rejected a query,
/// don't bother asking again for anything, it's either out of sync or already pruned).
fn pick_idle(idlers: &HashSet<String>, stateless: &HashSet<String>) -> Option<String> {
    idlers.iter().find(|id| !stateless.contains(*id)).cloned()
}

/// `uint64(rand.Int63())`, not zero and not in use.
fn new_request_id(in_use: impl Fn(u64) -> bool) -> u64 {
    loop {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).expect("random request id");
        let id = u64::from_be_bytes(b) >> 1;
        if id == 0 || in_use(id) {
            continue;
        }
        return id;
    }
}


// ------------------------------------------------------------------------------------------
// response processing

impl Syncer {
    /// Go `processAccountResponse`: integrates an already validated account range response
    /// into the account tasks.
    fn process_account_response(&self, run: &mut Run, mut res: AccountResponse) {
        let Some(ti) = run.task_index(res.task) else { return };
        let Run { tasks, counters, .. } = run;
        let task = &mut tasks[ti];

        // Switch the task from pending to filling
        task.req = None;

        // Ensure that the response doesn't overflow into the subsequent task
        let last = U256::from_be_bytes(task.last.0);
        for i in 0..res.hashes.len() {
            // Mark the range complete if the last is already included. Keep iteration to
            // delete the extra states if exists.
            let h = U256::from_be_bytes(res.hashes[i].0);
            if h == last {
                res.cont = false;
                continue;
            }
            if h > last {
                // Chunk overflown, cut off excess
                res.hashes.truncate(i);
                res.accounts.truncate(i);
                res.cont = false; // Mark range completed
                break;
            }
        }
        // Iterate over all the accounts and assemble which ones need further sub-filling
        // before the entire account range can be persisted.
        let n = res.accounts.len();
        task.need_code = vec![false; n];
        task.need_state = vec![false; n];
        task.need_heal = vec![false; n];

        task.code_tasks = HashSet::new();
        task.state_tasks = HashMap::new();

        let mut resumed: HashSet<Hash> = HashSet::new();

        task.pend = 0;
        let empty_code = keccak256(&[]);
        for (i, account) in res.accounts.iter().enumerate() {
            // Check if the account is a contract with an unknown code
            if account.code_hash != empty_code.0 {
                let code_hash = Hash::from_slice(&account.code_hash);
                if rawdb::read_code_with_prefix(&*self.db, &code_hash).is_empty() {
                    task.code_tasks.insert(code_hash);
                    task.need_code[i] = true;
                    task.pend += 1;
                }
            }
            // Check if the account is a contract with an unknown storage trie
            if account.root != EMPTY_ROOT {
                let known = matches!(self.db.get(&account.root.0), Ok(v) if !v.is_empty());
                if !known {
                    // If there was a previous large state retrieval in progress, don't restart
                    // it from scratch. This happens if a sync cycle is interrupted and resumed
                    // later. However, *do* update the previous root hash.
                    if let Some(subtasks) = task.sub_tasks.get_mut(&res.hashes[i]) {
                        quorum_log::debug!("Resuming large storage retrieval", "account" => format!("{:x}", res.hashes[i]), "root" => format!("{:x}", account.root));
                        for subtask in subtasks.iter_mut() {
                            subtask.root = account.root;
                        }
                        task.need_heal[i] = true;
                        resumed.insert(res.hashes[i]);
                    } else {
                        task.state_tasks.insert(res.hashes[i], account.root);
                    }
                    task.need_state[i] = true;
                    task.pend += 1;
                }
            }
        }
        // Delete any subtasks that have been aborted but not resumed. This may undo some
        // progress if a new peer gives us less accounts than an old one, but for now we have
        // to live with that.
        let aborted: Vec<Hash> = task.sub_tasks.keys().filter(|h| !resumed.contains(*h)).copied().collect();
        for hash in aborted {
            quorum_log::debug!("Aborting suspended storage retrieval", "account" => format!("{hash:x}"));
            task.sub_tasks.remove(&hash);
        }
        task.res = Some(res);

        // If the account range contained no contracts, or all have been fully filled
        // beforehand, short circuit storage filling and forward to the next task
        if task.pend == 0 {
            self.forward_account_task(task, &mut counters.account_synced);
        }
        // Some accounts are incomplete, leave as is for the storage and contract task
        // assigners to pick up and fill.
    }

    /// Go `processBytecodeResponse`: integrates an already validated bytecode response into
    /// the account tasks.
    fn process_bytecode_response(&self, run: &mut Run, res: BytecodeResponse) {
        let Some(ti) = run.task_index(res.task) else { return };
        let Run { tasks, counters, .. } = run;
        let task = &mut tasks[ti];

        let batch = self.db.new_batch();
        let mut codes = 0u64;
        for (i, hash) in res.hashes.iter().enumerate() {
            let Some(code) = &res.codes[i] else {
                // If the bytecode was not delivered, reschedule it
                task.code_tasks.insert(*hash);
                continue;
            };
            // Code was delivered, mark it not needed any more
            if let Some(tres) = &task.res {
                for (j, account) in tres.accounts.iter().enumerate() {
                    if task.need_code[j] && account.code_hash == hash.0 {
                        task.need_code[j] = false;
                        task.pend -= 1;
                    }
                }
            }
            // Push the bytecode into a database batch
            codes += 1;
            rawdb::write_code(&*batch, hash, code);
        }
        let bytes = batch.value_size() as u64;
        if let Err(e) = batch.write() {
            quorum_log::crit!("Failed to persist bytecodes", "err" => e.to_string());
        }
        counters.bytecode_synced += codes;
        counters.bytecode_bytes += bytes;

        quorum_log::debug!("Persisted set of bytecodes", "count" => codes, "bytes" => bytes);

        // If this delivery completed the last pending task, forward the account task to the
        // next chunk
        if task.pend == 0 {
            self.forward_account_task(task, &mut counters.account_synced);
        }
        // Some accounts are still incomplete, leave as is for the storage and contract task
        // assigners to pick up and fill.
    }

    /// Go `processStorageResponse`: integrates an already validated storage response into the
    /// account tasks.
    fn process_storage_response(&self, run: &mut Run, mut res: StorageResponse) {
        let Some(ti) = run.task_index(res.main_task) else { return };
        let Run { tasks, counters, next_id, .. } = run;
        let task = &mut tasks[ti];

        // Switch the subtask from pending to idle
        if let Some(sub) = res.sub_task {
            if let Some(st) = task.sub_task_mut(sub) {
                st.req = None;
            }
        }
        let batch = self.hooked_batch(&self.storage_bytes);
        let mut slots = 0usize;
        let old_storage_bytes = self.storage_bytes.load(Ordering::SeqCst);

        // Iterate over all the accounts and reconstruct their storage tries from the delivered
        // slots
        for i in 0..res.accounts.len() {
            let account = res.accounts[i];
            // If the account was not delivered, reschedule it
            if i >= res.hashes.len() {
                task.state_tasks.insert(account, res.roots[i]);
                continue;
            }
            // State was delivered, if complete mark as not needed any more, otherwise mark the
            // account as needing healing
            let task_hashes: Vec<Hash> = task.res.as_ref().map(|r| r.hashes.clone()).unwrap_or_default();
            for (j, hash) in task_hashes.iter().enumerate() {
                if account != *hash {
                    continue;
                }
                let acc_root = task.res.as_ref().unwrap().accounts[j].root;

                // If the packet contains multiple contract storage slots, all but the last are
                // surely complete. The last contract may be chunked, so check it's
                // continuation flag.
                if res.sub_task.is_none() && task.need_state[j] && (i + 1 < res.hashes.len() || !res.cont) {
                    task.need_state[j] = false;
                    task.pend -= 1;
                }
                // If the last contract was chunked, mark it as needing healing to avoid
                // writing it out to disk prematurely.
                if res.sub_task.is_none() && !task.need_heal[j] && i + 1 == res.hashes.len() && res.cont {
                    task.need_heal[j] = true;
                }
                // If the last contract was chunked, we need to switch to large contract
                // handling mode
                if res.sub_task.is_none() && i + 1 == res.hashes.len() && res.cont && !task.sub_tasks.contains_key(&account) {
                    // If we haven't yet started a large-contract retrieval, create the
                    // subtasks for it within the main account task
                    let keys = &res.hashes[i];
                    let mut chunks = STORAGE_CONCURRENCY as u64;
                    let last_key = keys.last().copied().unwrap_or_default();

                    // If the number of slots remaining is low, decrease the number of chunks.
                    // Somewhere on the order of 10-15K slots fit into a packet of 500KB. A
                    // key/slot pair is maximum 64 bytes, so pessimistically
                    // maxRequestSize/64 = 8K.
                    //
                    // Chunk so that at least 2 packets are needed to fill a task.
                    match estimate_remaining_slots(keys.len(), last_key) {
                        Ok(estimate) => {
                            let n = estimate / (2 * (MAX_REQUEST_SIZE / 64));
                            if n + 1 < chunks {
                                chunks = n + 1;
                            }
                            quorum_log::debug!("Chunked large contract", "initiators" => keys.len(), "tail" => format!("{last_key:x}"), "remaining" => estimate, "chunks" => chunks);
                        }
                        Err(_) => {
                            quorum_log::debug!("Chunked large contract", "initiators" => keys.len(), "tail" => format!("{last_key:x}"), "chunks" => chunks);
                        }
                    }
                    let mut r = HashRange::new(last_key, chunks);

                    let mut tasks_new = Vec::new();
                    // Our first task is the one that was just filled by this response.
                    let mut mk = |next: Hash, last: Hash| {
                        *next_id += 1;
                        let gb = self.hooked_batch(&self.storage_bytes);
                        StorageTask {
                        id: *next_id,
                        next,
                        last,
                        root: acc_root,
                        req: None,
                        gen_trie: StackTrie::new(Some(gb.clone() as StackDb)),
                        gen_batch: gb,
                        done: false,
                        }
                    };
                    tasks_new.push(mk(Hash::default(), r.end()));
                    while r.next() {
                        tasks_new.push(mk(r.start(), r.end()));
                    }
                    for t in &tasks_new {
                        quorum_log::debug!("Created storage sync task", "account" => format!("{account:x}"), "root" => format!("{acc_root:x}"), "from" => format!("{:x}", t.next), "last" => format!("{:x}", t.last));
                    }
                    // Since we've just created the sub-tasks, this response is surely for the
                    // first one (zero origin)
                    res.sub_task = Some(tasks_new[0].id);
                    task.sub_tasks.insert(account, tasks_new);
                }
                // If we're in large contract delivery mode, forward the subtask
                if let Some(sub) = res.sub_task {
                    let st = task.sub_task_mut(sub).expect("the subtask exists");
                    // Ensure the response doesn't overflow into the subsequent task
                    let last = U256::from_be_bytes(st.last.0);
                    // Find the first overflowing key. While at it, mark res as complete if we
                    // find the range to include or pass the 'last'
                    let mut index = res.hashes[i].len();
                    for (k, h) in res.hashes[i].iter().enumerate() {
                        let v = U256::from_be_bytes(h.0);
                        if v >= last {
                            res.cont = false;
                        }
                        if v > last {
                            index = k;
                            break;
                        }
                    }
                    // cut off excess
                    res.hashes[i].truncate(index);
                    res.slots[i].truncate(index);

                    // Forward the relevant storage chunk (even if created just now)
                    if res.cont {
                        if let Some(h) = res.hashes[i].last() {
                            st.next = inc_hash(*h);
                        }
                    } else {
                        st.done = true;
                    }
                }
            }
            // Iterate over all the complete contracts, reconstruct the trie nodes and push
            // them to disk. If the contract is chunked, the trie nodes will be reconstructed
            // later.
            slots += res.hashes[i].len();

            if i + 1 < res.hashes.len() || res.sub_task.is_none() {
                let mut tr = StackTrie::new(Some(batch.clone() as StackDb));
                for j in 0..res.hashes[i].len() {
                    tr.update(&res.hashes[i][j].0, &res.slots[i][j]);
                }
                let _ = tr.commit();
            }
            // Persist the received storage segements. These flat state maybe outdated during
            // the sync, but it can be fixed later during the snapshot generation.
            for j in 0..res.hashes[i].len() {
                rawdb::write_storage_snapshot(&*batch, &account, &res.hashes[i][j], &res.slots[i][j]);

                // If we're storing large contracts, generate the trie nodes on the fly to not
                // trash the gluing points
                if i + 1 == res.hashes.len() {
                    if let Some(sub) = res.sub_task {
                        task.sub_task_mut(sub).unwrap().gen_trie.update(&res.hashes[i][j].0, &res.slots[i][j]);
                    }
                }
            }
        }
        // Large contracts could have generated new trie nodes, flush them to disk
        if let Some(sub) = res.sub_task {
            let st = task.sub_task_mut(sub).unwrap();
            let mut heal_clear = false;
            if st.done {
                match st.gen_trie.commit() {
                    Err(e) => quorum_log::error!("Failed to commit stack slots", "err" => e.to_string()),
                    Ok(root) if root == st.root => heal_clear = true,
                    Ok(_) => {}
                }
            }
            if st.gen_batch.value_size() > IDEAL_BATCH_SIZE || st.done {
                if let Err(e) = st.gen_batch.write() {
                    quorum_log::error!("Failed to persist stack slots", "err" => e.to_string());
                }
                st.gen_batch.reset();
            }
            if heal_clear {
                // If the chunk's root is an overflown but full delivery, clear the heal request
                if let (Some(tres), Some(last_account)) = (&task.res, res.accounts.last()) {
                    for (i, account) in tres.hashes.iter().enumerate() {
                        if account == last_account {
                            task.need_heal[i] = false;
                        }
                    }
                }
            }
        }
        // Flush anything written just now and update the stats
        if let Err(e) = batch.write() {
            quorum_log::crit!("Failed to persist storage slots", "err" => e.to_string());
        }
        counters.storage_synced += slots as u64;

        quorum_log::debug!("Persisted set of storage slots", "accounts" => res.hashes.len(), "slots" => slots, "bytes" => self.storage_bytes.load(Ordering::SeqCst) - old_storage_bytes);

        // If this delivery completed the last pending task, forward the account task to the
        // next chunk
        if task.pend == 0 {
            self.forward_account_task(task, &mut counters.account_synced);
        }
        // Some accounts are still incomplete, leave as is for the storage and contract task
        // assigners to pick up and fill.
    }

    /// Go `processTrienodeHealResponse`: integrates an already validated trienode response into
    /// the healer tasks.
    fn process_trienode_heal_response(&self, run: &mut Run, res: TrienodeHealResponse) {
        let Run { healer, counters, .. } = run;
        let healer = healer.as_mut().expect("the healer is set while syncing");
        for (i, hash) in res.hashes.iter().enumerate() {
            let Some(node) = &res.nodes[i] else {
                // If the trie node was not delivered, reschedule it
                healer.trie_tasks.insert(*hash, res.paths[i].clone());
                continue;
            };
            // Push the trie node into the state syncer
            counters.trienode_heal_synced += 1;
            counters.trienode_heal_bytes += node.len() as u64;

            match healer.scheduler.process(SyncResult { hash: *hash, data: node.clone() }) {
                Ok(()) => {}
                Err(SyncError::AlreadyProcessed) => counters.trienode_heal_dups += 1,
                Err(SyncError::NotRequested) => counters.trienode_heal_nops += 1,
                Err(e) => quorum_log::error!("Invalid trienode processed", "hash" => format!("{hash:x}"), "err" => e.to_string()),
            }
        }
        let batch = self.db.new_batch();
        if let Err(e) = healer.scheduler.commit_batch(&*batch) {
            quorum_log::error!("Failed to commit healing data", "err" => e.to_string());
        }
        let size = batch.value_size();
        if let Err(e) = batch.write() {
            quorum_log::crit!("Failed to persist healing data", "err" => e.to_string());
        }
        quorum_log::debug!("Persisted set of healing data", "type" => "trienodes", "bytes" => size);
    }

    /// Go `processBytecodeHealResponse`: integrates an already validated bytecode response into
    /// the healer tasks.
    fn process_bytecode_heal_response(&self, run: &mut Run, res: BytecodeHealResponse) {
        let Run { healer, counters, .. } = run;
        let healer = healer.as_mut().expect("the healer is set while syncing");
        for (i, hash) in res.hashes.iter().enumerate() {
            let Some(node) = &res.codes[i] else {
                // If the trie node was not delivered, reschedule it
                healer.code_tasks.insert(*hash);
                continue;
            };
            // Push the trie node into the state syncer
            counters.bytecode_heal_synced += 1;
            counters.bytecode_heal_bytes += node.len() as u64;

            match healer.scheduler.process(SyncResult { hash: *hash, data: node.clone() }) {
                Ok(()) => {}
                Err(SyncError::AlreadyProcessed) => counters.bytecode_heal_dups += 1,
                Err(SyncError::NotRequested) => counters.bytecode_heal_nops += 1,
                Err(e) => quorum_log::error!("Invalid bytecode processed", "hash" => format!("{hash:x}"), "err" => e.to_string()),
            }
        }
        let batch = self.db.new_batch();
        if let Err(e) = healer.scheduler.commit_batch(&*batch) {
            quorum_log::error!("Failed to commit healing data", "err" => e.to_string());
        }
        let size = batch.value_size();
        if let Err(e) = batch.write() {
            quorum_log::crit!("Failed to persist healing data", "err" => e.to_string());
        }
        quorum_log::debug!("Persisted set of healing data", "type" => "bytecode", "bytes" => size);
    }

    /// Go `forwardAccountTask`: takes a filled account task and persists anything available
    /// into the database, after which it forwards the next account marker so that the task's
    /// next chunk may be filled.
    fn forward_account_task(&self, task: &mut AccountTask, account_synced: &mut u64) {
        // Remove any pending delivery
        let Some(res) = task.res.take() else { return }; // nothing to forward

        // Persist the received account segements. These flat state maybe outdated during the
        // sync, but it can be fixed later during the snapshot generation.
        let old_account_bytes = self.account_bytes.load(Ordering::SeqCst);

        let batch = self.hooked_batch(&self.account_bytes);
        for (i, hash) in res.hashes.iter().enumerate() {
            if task.need_code[i] || task.need_state[i] {
                break;
            }
            let a = &res.accounts[i];
            let slim = quorum_snapshot::slim_account_rlp(a.nonce, a.balance, &a.root, &a.code_hash);
            rawdb::write_account_snapshot(&*batch, hash, &slim);

            // If the task is complete, drop it into the stack trie to generate account trie
            // nodes for it
            if !task.need_heal[i] {
                let full = quorum_snapshot::full_account_rlp(&slim).expect("slim account of a decoded account"); // TODO(karalabe): Slim parsing can be omitted
                task.gen_trie.update(&hash.0, &full);
            }
        }
        // Flush anything written just now and update the stats
        if let Err(e) = batch.write() {
            quorum_log::crit!("Failed to persist accounts", "err" => e.to_string());
        }
        *account_synced += res.accounts.len() as u64;

        // Task filling persisted, push it the chunk marker forward to the first account still
        // missing data.
        for (i, hash) in res.hashes.iter().enumerate() {
            if task.need_code[i] || task.need_state[i] {
                return;
            }
            task.next = inc_hash(*hash);
        }
        // All accounts marked as complete, track if the entire task is done
        task.done = !res.cont;

        // Stack trie could have generated trie nodes, push them to disk (we need to flush
        // after finalizing task.done. It's fine even if we crash and lose this write as it
        // will only cause more data to be downloaded during heal.
        if task.done {
            if let Err(e) = task.gen_trie.commit() {
                quorum_log::error!("Failed to commit stack account", "err" => e.to_string());
            }
        }
        if task.gen_batch.value_size() > IDEAL_BATCH_SIZE || task.done {
            if let Err(e) = task.gen_batch.write() {
                quorum_log::error!("Failed to persist stack account", "err" => e.to_string());
            }
            task.gen_batch.reset();
        }
        quorum_log::debug!("Persisted range of accounts", "accounts" => res.accounts.len(), "bytes" => self.account_bytes.load(Ordering::SeqCst) - old_account_bytes);
    }
}

// ------------------------------------------------------------------------------------------
// peer callbacks

impl Syncer {
    /// Marks the peer idle (when still registered) and wakes the run loop; then looks up and
    /// removes the request. `None` when the request is unknown or its timeout already fired.
    fn take_request<T>(
        &self,
        peer_id: &str,
        id: u64,
        what: &str,
        idlers: impl Fn(&mut Shared) -> &mut HashSet<String>,
        reqs: impl Fn(&mut Shared) -> &mut HashMap<u64, Arc<T>>,
        base: impl Fn(&T) -> &ReqBase,
        guard: &mut std::sync::MutexGuard<'_, Shared>,
    ) -> Option<Arc<T>> {
        // Whether or not the response is valid, we can mark the peer as idle and notify the
        // scheduler to assign a new task. If the response is invalid, we'll drop the peer in
        // a bit.
        if guard.peers.contains_key(peer_id) {
            idlers(guard).insert(peer_id.to_string());
        }
        self.update.notify_one();
        // Ensure the response is for a valid request
        let Some(req) = reqs(guard).remove(&id) else {
            // Request stale, perhaps the peer timed out but came through in the end
            quorum_log::warn!("Unexpected packet", "reqid" => id, "type" => what);
            return None;
        };
        // Clean up the request timeout timer, we'll see how to proceed further based on the
        // actual delivered content
        if !base(&req).timeout.stop() {
            // The timeout is already triggered, and this request will be reverted+rescheduled
            return None;
        }
        Some(req)
    }

    /// Go `OnAccounts`: a callback method to invoke when a range of accounts are received from
    /// a remote peer.
    pub fn on_accounts(&self, peer_id: &str, id: u64, hashes: Vec<Hash>, accounts: Vec<Vec<u8>>, proof: Vec<Vec<u8>>) -> Result<(), String> {
        let mut size = hashes.len() * 32;
        size += accounts.iter().map(|a| a.len()).sum::<usize>();
        size += proof.iter().map(|n| n.len()).sum::<usize>();
        quorum_log::trace!("Delivering range of accounts", "peer" => peer_id, "reqid" => id, "hashes" => hashes.len(), "accounts" => accounts.len(), "proofs" => proof.len(), "bytes" => size);

        let mut guard = self.shared.lock().unwrap();
        let Some(req) = self.take_request(peer_id, id, "account range", |s| &mut s.account_idlers, |s| &mut s.account_reqs, |r: &AccountReq| &r.base, &mut guard) else {
            return Ok(());
        };
        // Response is valid, but check if peer is signalling that it does not have the
        // requested data. For account range queries that means the state being retrieved was
        // either already pruned remotely, or the peer is not yet synced to our head.
        if hashes.is_empty() && accounts.is_empty() && proof.is_empty() {
            quorum_log::debug!("Peer rejected account range request", "peer" => peer_id, "root" => format!("{:x}", guard.root));
            guard.stateless_peers.insert(peer_id.to_string());
            drop(guard);

            // Signal this request as failed, and ready for rescheduling
            schedule_revert_account(&req);
            return Ok(());
        }
        let root = guard.root;
        drop(guard);

        // Reconstruct a partial trie from the response and verify it
        let keys: Vec<Vec<u8>> = hashes.iter().map(|k| k.0.to_vec()).collect();
        let proofdb = node_set(&proof);

        let end: &[u8] = keys.last().map(|k| k.as_slice()).unwrap_or(&[]);
        let cont = match verify_range_proof(root, &req.origin.0, end, &keys, &accounts, Some(&proofdb)) {
            Ok(c) => c,
            Err(e) => {
                quorum_log::warn!("Account range failed proof", "peer" => peer_id, "reqid" => id, "err" => e.to_string());
                // Signal this request as failed, and ready for rescheduling
                schedule_revert_account(&req);
                return Err(e.to_string());
            }
        };
        let mut accs = Vec::with_capacity(accounts.len());
        for account in &accounts {
            match quorum_rlp::decode::<Account>(account) {
                Ok(a) => accs.push(a),
                Err(e) => {
                    schedule_revert_account(&req);
                    return Err(format!("invalid account: {e}"));
                }
            }
        }
        req.base.notify(Event::AccountResp(AccountResponse { task: req.task, hashes, accounts: accs, cont }));
        Ok(())
    }

    /// Go `OnByteCodes`: a callback method to invoke when a batch of contract bytes codes are
    /// received from a remote peer.
    pub fn on_byte_codes(&self, peer_id: &str, id: u64, bytecodes: Vec<Vec<u8>>) -> Result<(), String> {
        let syncing = !self.shared.lock().unwrap().snapped;
        if syncing {
            self.on_sync_byte_codes(peer_id, id, bytecodes)
        } else {
            self.on_heal_byte_codes(peer_id, id, bytecodes)
        }
    }

    /// Go `onByteCodes`: a callback method to invoke when a batch of contract bytes codes are
    /// received from a remote peer in the syncing phase.
    fn on_sync_byte_codes(&self, peer_id: &str, id: u64, bytecodes: Vec<Vec<u8>>) -> Result<(), String> {
        let size: usize = bytecodes.iter().map(|c| c.len()).sum();
        quorum_log::trace!("Delivering set of bytecodes", "peer" => peer_id, "reqid" => id, "bytecodes" => bytecodes.len(), "bytes" => size);

        let mut guard = self.shared.lock().unwrap();
        let Some(req) = self.take_request(peer_id, id, "bytecode", |s| &mut s.bytecode_idlers, |s| &mut s.bytecode_reqs, |r: &BytecodeReq| &r.base, &mut guard) else {
            return Ok(());
        };
        // Response is valid, but check if peer is signalling that it does not have the
        // requested data. For bytecode range queries that means the peer is not yet synced.
        if bytecodes.is_empty() {
            quorum_log::debug!("Peer rejected bytecode request", "peer" => peer_id);
            guard.stateless_peers.insert(peer_id.to_string());
            drop(guard);

            // Signal this request as failed, and ready for rescheduling
            schedule_revert_bytecode(&req);
            return Ok(());
        }
        drop(guard);

        // Cross reference the requested bytecodes with the response to find gaps that the
        // serving node is missing
        match cross_reference(&req.hashes, bytecodes) {
            Err(count) => {
                quorum_log::warn!("Unexpected bytecodes", "peer" => peer_id, "count" => count);
                // Signal this request as failed, and ready for rescheduling
                schedule_revert_bytecode(&req);
                Err("unexpected bytecode".into())
            }
            Ok(codes) => {
                // Response validated, send it to the scheduler for filling
                req.base.notify(Event::BytecodeResp(BytecodeResponse { task: req.task, hashes: req.hashes.clone(), codes }));
                Ok(())
            }
        }
    }

    /// Go `OnStorage`: a callback method to invoke when ranges of storage slots are received
    /// from a remote peer.
    pub fn on_storage(&self, peer_id: &str, id: u64, hashes: Vec<Vec<Hash>>, slots: Vec<Vec<Vec<u8>>>, proof: Vec<Vec<u8>>) -> Result<(), String> {
        // Gather some trace stats to aid in debugging issues
        let hash_count: usize = hashes.iter().map(|h| h.len()).sum();
        let slot_count: usize = slots.iter().map(|s| s.len()).sum();
        let size = hash_count * 32 + slots.iter().flatten().map(|s| s.len()).sum::<usize>() + proof.iter().map(|n| n.len()).sum::<usize>();
        quorum_log::trace!("Delivering ranges of storage slots", "peer" => peer_id, "reqid" => id, "accounts" => hashes.len(), "hashes" => hash_count, "slots" => slot_count, "proofs" => proof.len(), "size" => size);

        let mut guard = self.shared.lock().unwrap();
        let Some(req) = self.take_request(peer_id, id, "storage ranges", |s| &mut s.storage_idlers, |s| &mut s.storage_reqs, |r: &StorageReq| &r.base, &mut guard) else {
            return Ok(());
        };
        // Reject the response if the hash sets and slot sets don't match, or if the peer sent
        // more data than requested.
        if hashes.len() != slots.len() {
            drop(guard);
            schedule_revert_storage(&req); // reschedule request
            quorum_log::warn!("Hash and slot set size mismatch", "peer" => peer_id, "hashset" => hashes.len(), "slotset" => slots.len());
            return Err("hash and slot set size mismatch".into());
        }
        if hashes.len() > req.accounts.len() {
            drop(guard);
            schedule_revert_storage(&req); // reschedule request
            quorum_log::warn!("Hash set larger than requested", "peer" => peer_id, "hashset" => hashes.len(), "requested" => req.accounts.len());
            return Err("hash set larger than requested".into());
        }
        // Response is valid, but check if peer is signalling that it does not have the
        // requested data. For storage range queries that means the state being retrieved was
        // either already pruned remotely, or the peer is not yet synced to our head.
        if hashes.is_empty() {
            quorum_log::debug!("Peer rejected storage request", "peer" => peer_id);
            guard.stateless_peers.insert(peer_id.to_string());
            drop(guard);
            schedule_revert_storage(&req); // reschedule request
            return Ok(());
        }
        drop(guard);

        // Reconstruct the partial tries from the response and verify them
        let mut cont = false;
        for i in 0..hashes.len() {
            // Convert the keys and proofs into an internal format
            let keys: Vec<Vec<u8>> = hashes[i].iter().map(|k| k.0.to_vec()).collect();
            let nodes: &[Vec<u8>] = if i == hashes.len() - 1 { &proof } else { &[] };
            if nodes.is_empty() {
                // No proof has been attached, the response must cover the entire key space and
                // hash to the origin root.
                if let Err(e) = verify_range_proof(req.roots[i], &[], &[], &keys, &slots[i], None) {
                    schedule_revert_storage(&req); // reschedule request
                    quorum_log::warn!("Storage slots failed proof", "peer" => peer_id, "err" => e.to_string());
                    return Err(e.to_string());
                }
            } else {
                // A proof was attached, the response is only partial, check that the returned
                // data is indeed part of the storage trie
                let proofdb = node_set(nodes);
                let end: &[u8] = keys.last().map(|k| k.as_slice()).unwrap_or(&[]);
                match verify_range_proof(req.roots[i], &req.origin.0, end, &keys, &slots[i], Some(&proofdb)) {
                    Ok(c) => cont = c,
                    Err(e) => {
                        schedule_revert_storage(&req); // reschedule request
                        quorum_log::warn!("Storage range failed proof", "peer" => peer_id, "err" => e.to_string());
                        return Err(e.to_string());
                    }
                }
            }
        }
        // Partial tries reconstructed, send them to the scheduler for storage filling
        req.base.notify(Event::StorageResp(StorageResponse {
            main_task: req.main_task,
            sub_task: req.sub_task,
            accounts: req.accounts.clone(),
            roots: req.roots.clone(),
            hashes,
            slots,
            cont,
        }));
        Ok(())
    }

    /// Go `OnTrieNodes`: a callback method to invoke when a batch of trie nodes are received
    /// from a remote peer.
    pub fn on_trie_nodes(&self, peer_id: &str, id: u64, trienodes: Vec<Vec<u8>>) -> Result<(), String> {
        let size: usize = trienodes.iter().map(|n| n.len()).sum();
        quorum_log::trace!("Delivering set of healing trienodes", "peer" => peer_id, "reqid" => id, "trienodes" => trienodes.len(), "bytes" => size);

        let mut guard = self.shared.lock().unwrap();
        let Some(req) = self.take_request(peer_id, id, "trienode heal", |s| &mut s.trienode_heal_idlers, |s| &mut s.trienode_heal_reqs, |r: &TrienodeHealReq| &r.base, &mut guard) else {
            return Ok(());
        };
        // Response is valid, but check if peer is signalling that it does not have the
        // requested data. For bytecode range queries that means the peer is not yet synced.
        if trienodes.is_empty() {
            quorum_log::debug!("Peer rejected trienode heal request", "peer" => peer_id);
            guard.stateless_peers.insert(peer_id.to_string());
            drop(guard);

            // Signal this request as failed, and ready for rescheduling
            schedule_revert_trienode_heal(&req);
            return Ok(());
        }
        drop(guard);

        // Cross reference the requested trienodes with the response to find gaps that the
        // serving node is missing
        match cross_reference(&req.hashes, trienodes) {
            Err(count) => {
                quorum_log::warn!("Unexpected healing trienodes", "peer" => peer_id, "count" => count);
                // Signal this request as failed, and ready for rescheduling
                schedule_revert_trienode_heal(&req);
                Err("unexpected healing trienode".into())
            }
            Ok(nodes) => {
                // Response validated, send it to the scheduler for filling
                req.base.notify(Event::TrienodeHealResp(TrienodeHealResponse { hashes: req.hashes.clone(), paths: req.paths.clone(), nodes }));
                Ok(())
            }
        }
    }

    /// Go `onHealByteCodes`: a callback method to invoke when a batch of contract bytes codes
    /// are received from a remote peer in the healing phase.
    fn on_heal_byte_codes(&self, peer_id: &str, id: u64, bytecodes: Vec<Vec<u8>>) -> Result<(), String> {
        let size: usize = bytecodes.iter().map(|c| c.len()).sum();
        quorum_log::trace!("Delivering set of healing bytecodes", "peer" => peer_id, "reqid" => id, "bytecodes" => bytecodes.len(), "bytes" => size);

        let mut guard = self.shared.lock().unwrap();
        let Some(req) = self.take_request(peer_id, id, "bytecode heal", |s| &mut s.bytecode_heal_idlers, |s| &mut s.bytecode_heal_reqs, |r: &BytecodeHealReq| &r.base, &mut guard) else {
            return Ok(());
        };
        // Response is valid, but check if peer is signalling that it does not have the
        // requested data. For bytecode range queries that means the peer is not yet synced.
        if bytecodes.is_empty() {
            quorum_log::debug!("Peer rejected bytecode heal request", "peer" => peer_id);
            guard.stateless_peers.insert(peer_id.to_string());
            drop(guard);

            // Signal this request as failed, and ready for rescheduling
            schedule_revert_bytecode_heal(&req);
            return Ok(());
        }
        drop(guard);

        // Cross reference the requested bytecodes with the response to find gaps that the
        // serving node is missing
        match cross_reference(&req.hashes, bytecodes) {
            Err(count) => {
                quorum_log::warn!("Unexpected healing bytecodes", "peer" => peer_id, "count" => count);
                // Signal this request as failed, and ready for rescheduling
                schedule_revert_bytecode_heal(&req);
                Err("unexpected healing bytecode".into())
            }
            Ok(codes) => {
                // Response validated, send it to the scheduler for filling
                req.base.notify(Event::BytecodeHealResp(BytecodeHealResponse { hashes: req.hashes.clone(), codes }));
                Ok(())
            }
        }
    }
}

/// Go `light.NodeList.NodeSet`: the proof nodes keyed by their hash.
fn node_set(nodes: &[Vec<u8>]) -> quorum_ethdb::memorydb::MemoryDb {
    let db = quorum_ethdb::memorydb::MemoryDb::new();
    for n in nodes {
        let _ = db.put(&keccak256(n).0, n);
    }
    db
}

/// Cross references the requested hashes with the delivered blobs to find the gaps that the
/// serving node is missing (misses are `None`). `Err(count)` is the number of delivered blobs
/// from the first unrequested one (or one out of order) on.
fn cross_reference(hashes: &[Hash], blobs: Vec<Vec<u8>>) -> Result<Vec<Option<Vec<u8>>>, usize> {
    let total = blobs.len();
    let mut out: Vec<Option<Vec<u8>>> = vec![None; hashes.len()];
    let mut j = 0;
    for (i, blob) in blobs.into_iter().enumerate() {
        // Find the next hash that we've been served, leaving misses with nils
        let hash = keccak256(&blob);
        while j < hashes.len() && hash != hashes[j] {
            j += 1;
        }
        if j < hashes.len() {
            out[j] = Some(blob);
            j += 1;
            continue;
        }
        // We've either ran out of hashes, or got unrequested data
        return Err(total - i);
    }
    Ok(out)
}

/// Go `onHealState`: a callback method to invoke when a flat state (account or storage slot)
/// is downloded during the healing stage. The flat states can be persisted blindly and can be
/// fixed later in the generation stage.
fn on_heal_state(writer: &HookedBatch, stats: &HealStats, paths: &[Vec<u8>], value: &[u8]) {
    if paths.len() == 1 {
        let Ok(account) = quorum_rlp::decode::<Account>(value) else { return };
        let blob = quorum_snapshot::slim_account_rlp(account.nonce, account.balance, &account.root, &account.code_hash);
        rawdb::write_account_snapshot(writer, &Hash::from_slice(&paths[0]), &blob);
        stats.account_healed.fetch_add(1, Ordering::SeqCst);
        stats.account_healed_bytes.fetch_add((1 + 32 + blob.len()) as u64, Ordering::SeqCst);
    }
    if paths.len() == 2 {
        rawdb::write_storage_snapshot(writer, &Hash::from_slice(&paths[0]), &Hash::from_slice(&paths[1]), value);
        stats.storage_healed.fetch_add(1, Ordering::SeqCst);
        stats.storage_healed_bytes.fetch_add((1 + 2 * 32 + value.len()) as u64, Ordering::SeqCst);
    }
    if writer.value_size() > IDEAL_BATCH_SIZE {
        let _ = writer.write(); // It's fine to ignore the error here
        writer.reset();
    }
}

/// Go `estimateRemainingSlots`: tries to determine roughly how many slots are left in a
/// contract storage, based on the number of keys and the last hash. This method assumes that
/// the hashes are lexicographically ordered and evenly distributed.
pub fn estimate_remaining_slots(hashes: usize, last: Hash) -> Result<u64, String> {
    if last == Hash::default() {
        return Err("last hash empty".into());
    }
    let mut space = U512::from(U256::MAX) * U512::from(hashes as u64);
    space /= U512::from(U256::from_be_bytes(last.0));
    if space > U512::from(u64::MAX) {
        // Gigantic address space probably due to too few or malicious slots
        return Err("too few slots for estimation".into());
    }
    Ok(space.to::<u64>().wrapping_sub(hashes as u64))
}

// ------------------------------------------------------------------------------------------
// reports

impl Syncer {
    /// Go `report`: calculates various status reports and provides it to the user.
    fn report(&self, run: &mut Run, force: bool) {
        if !run.tasks.is_empty() {
            self.report_sync_progress(run, force);
            return;
        }
        self.report_heal_progress(run, force);
    }

    /// Go `reportSyncProgress`.
    fn report_sync_progress(&self, run: &mut Run, force: bool) {
        // Don't report all the events, just occasionally
        if !force && run.log_time.elapsed() < Duration::from_secs(8) {
            return;
        }
        // Don't report anything until we have a meaningful progress
        let (account_bytes, storage_bytes) = (self.account_bytes.load(Ordering::SeqCst), self.storage_bytes.load(Ordering::SeqCst));
        let synced = account_bytes + run.counters.bytecode_bytes + storage_bytes;
        if synced == 0 {
            return;
        }
        let mut account_gaps = U256::ZERO;
        for task in &run.tasks {
            account_gaps = account_gaps.wrapping_add(U256::from_be_bytes(task.last.0).wrapping_sub(U256::from_be_bytes(task.next.0)));
        }
        // hashSpace - gaps; the full hash space (2^256) does not fit, an empty fill means the
        // gaps are the whole space
        let hash_space: U512 = U512::from(1u8) << 256usize;
        let account_fills: U512 = hash_space - U512::from(account_gaps);
        if account_fills.is_zero() {
            return;
        }
        run.log_time = Instant::now();
        let est_bytes = (U512::from(synced) * hash_space / account_fills).saturating_to::<u64>() as f64;

        let elapsed = run.start_time.map(|t| t.elapsed()).unwrap_or_default();
        let est_time = if synced > 0 { Duration::from_secs_f64(elapsed.as_secs_f64() / synced as f64 * est_bytes) } else { Duration::ZERO };

        // Create a mega progress report
        let sz = |n: u64| quorum_common::format::StorageSize(n as f64).terminal_string();
        quorum_log::info!(
            "State sync in progress",
            "synced" => format!("{:.2}%", synced as f64 * 100.0 / est_bytes),
            "state" => synced,
            "accounts" => format!("{}@{}", run.counters.account_synced, sz(account_bytes)),
            "slots" => format!("{}@{}", run.counters.storage_synced, sz(storage_bytes)),
            "codes" => format!("{}@{}", run.counters.bytecode_synced, sz(run.counters.bytecode_bytes)),
            "eta" => format!("{:?}", est_time.saturating_sub(elapsed))
        );
    }

    /// Go `reportHealProgress`.
    fn report_heal_progress(&self, run: &mut Run, force: bool) {
        // Don't report all the events, just occasionally
        if !force && run.log_time.elapsed() < Duration::from_secs(8) {
            return;
        }
        run.log_time = Instant::now();

        // Create a mega progress report
        let sz = |n: u64| quorum_common::format::StorageSize(n as f64).terminal_string();
        let c = run.counters;
        let hs = &self.heal_stats;
        let pending = run.healer.as_ref().map_or(0, |h| h.scheduler.pending());
        quorum_log::info!(
            "State heal in progress",
            "accounts" => format!("{}@{}", hs.account_healed.load(Ordering::SeqCst), sz(hs.account_healed_bytes.load(Ordering::SeqCst))),
            "slots" => format!("{}@{}", hs.storage_healed.load(Ordering::SeqCst), sz(hs.storage_healed_bytes.load(Ordering::SeqCst))),
            "codes" => format!("{}@{}", c.bytecode_heal_synced, sz(c.bytecode_heal_bytes)),
            "nodes" => format!("{}@{}", c.trienode_heal_synced, sz(c.trienode_heal_bytes)),
            "pending" => pending
        );
    }
}

// ------------------------------------------------------------------------------------------
// the persisted progress (Go `syncProgress`, encoded with encoding/json)

/// The decoded `syncProgress`.
struct Progress {
    /// (next, last, subtasks[account] = [(next, last)])
    tasks: Vec<ProgressTask>,
    account_synced: u64,
    account_bytes: u64,
    bytecode_synced: u64,
    bytecode_bytes: u64,
    storage_synced: u64,
    storage_bytes: u64,
    trienode_heal_synced: u64,
    trienode_heal_bytes: u64,
    bytecode_heal_synced: u64,
    bytecode_heal_bytes: u64,
}

struct ProgressTask {
    next: Hash,
    last: Hash,
    sub_tasks: BTreeMap<Hash, Vec<(Hash, Hash)>>,
}

fn hash_to_json(h: &Hash) -> String {
    format!("\"0x{}\"", hex::encode(h.0))
}

fn hash_from_json(v: &serde_json::Value) -> Result<Hash, String> {
    let s = v.as_str().ok_or("hash is not a string")?;
    let s = s.strip_prefix("0x").ok_or("hex string without 0x prefix")?;
    let b = hex::decode(s).map_err(|e| e.to_string())?;
    if b.len() != 32 {
        return Err(format!("hex string has length {}, want 64 for Hash", s.len()));
    }
    Ok(Hash::from_slice(&b))
}

/// Go `json.Marshal(&syncProgress{...})`: the struct fields in declaration order, the hashes as
/// `0x` hex strings, the `SubTasks` map keyed (and sorted) by account hash. The `StorageSize`
/// counters are whole numbers, which `encoding/json` writes without a fraction.
fn encode_progress(run: &Run, account_bytes: u64, storage_bytes: u64) -> String {
    let mut out = String::from("{\"Tasks\":");
    if run.tasks.is_empty() {
        out.push_str("[]");
    } else {
        out.push('[');
        for (i, task) in run.tasks.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!("{{\"Next\":{},\"Last\":{},\"SubTasks\":{{", hash_to_json(&task.next), hash_to_json(&task.last)));
            for (n, (account, subtasks)) in task.sub_tasks.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                out.push_str(&hash_to_json(account));
                out.push_str(":[");
                for (k, st) in subtasks.iter().enumerate() {
                    if k > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("{{\"Next\":{},\"Last\":{}}}", hash_to_json(&st.next), hash_to_json(&st.last)));
                }
                out.push(']');
            }
            out.push_str("}}");
        }
        out.push(']');
    }
    let c = &run.counters;
    out.push_str(&format!(
        ",\"AccountSynced\":{},\"AccountBytes\":{},\"BytecodeSynced\":{},\"BytecodeBytes\":{},\"StorageSynced\":{},\"StorageBytes\":{},\"TrienodeHealSynced\":{},\"TrienodeHealBytes\":{},\"TrienodeHealDups\":{},\"TrienodeHealNops\":{},\"BytecodeHealSynced\":{},\"BytecodeHealBytes\":{},\"BytecodeHealDups\":{},\"BytecodeHealNops\":{}}}",
        c.account_synced, account_bytes, c.bytecode_synced, c.bytecode_bytes, c.storage_synced, storage_bytes, c.trienode_heal_synced, c.trienode_heal_bytes, 0, 0, c.bytecode_heal_synced, c.bytecode_heal_bytes, 0, 0
    ));
    out
}

/// Go `json.Unmarshal(status, &syncProgress)` (missing fields stay zero, numbers may be written
/// as floats).
fn decode_progress(status: &[u8]) -> Result<Progress, String> {
    let v: serde_json::Value = serde_json::from_slice(status).map_err(|e| e.to_string())?;
    let obj = v.as_object().ok_or("progress is not an object")?;
    let num = |name: &str| -> u64 {
        match obj.get(name) {
            Some(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)).unwrap_or(0),
            None => 0,
        }
    };
    let mut tasks = Vec::new();
    if let Some(list) = obj.get("Tasks").and_then(|t| t.as_array()) {
        for t in list {
            let t = t.as_object().ok_or("task is not an object")?;
            let next = hash_from_json(t.get("Next").ok_or("task without Next")?)?;
            let last = hash_from_json(t.get("Last").ok_or("task without Last")?)?;
            let mut sub_tasks = BTreeMap::new();
            if let Some(m) = t.get("SubTasks").and_then(|s| s.as_object()) {
                for (key, list) in m {
                    let account = hash_from_json(&serde_json::Value::String(key.clone()))?;
                    let mut subs = Vec::new();
                    for st in list.as_array().ok_or("subtasks is not a list")? {
                        let st = st.as_object().ok_or("subtask is not an object")?;
                        subs.push((hash_from_json(st.get("Next").ok_or("subtask without Next")?)?, hash_from_json(st.get("Last").ok_or("subtask without Last")?)?));
                    }
                    sub_tasks.insert(account, subs);
                }
            }
            tasks.push(ProgressTask { next, last, sub_tasks });
        }
    }
    Ok(Progress {
        tasks,
        account_synced: num("AccountSynced"),
        account_bytes: num("AccountBytes"),
        bytecode_synced: num("BytecodeSynced"),
        bytecode_bytes: num("BytecodeBytes"),
        storage_synced: num("StorageSynced"),
        storage_bytes: num("StorageBytes"),
        trienode_heal_synced: num("TrienodeHealSynced"),
        trienode_heal_bytes: num("TrienodeHealBytes"),
        bytecode_heal_synced: num("BytecodeHealSynced"),
        bytecode_heal_bytes: num("BytecodeHealBytes"),
    })
}
