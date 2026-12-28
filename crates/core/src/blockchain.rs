//! Port of `core/blockchain.go` and `core/blockchain_insert.go`.
//!
//! Package core implements the Ethereum consensus protocol.
//!
//! Differences from Go (all behaviour-neutral):
//!
//! * goroutines that only wait on a timer or a feed (`update`, `maintainTxIndex`, the trie cache
//!   journaller) are plain threads that block on the quit signal / their feed; the per-block
//!   follow-up prefetch is a short-lived thread, as in Go;
//! * `*BlockChain` is an `Arc<BlockChain>` (the validator, prefetcher and processor refer back to
//!   it through a `Weak`);
//! * metrics are not reported (the `metrics` crate is not wired into core);
//! * the trie-level state prefetcher (`StartPrefetcher`/`StopPrefetcher`) does not exist in the
//!   state port, so those two calls are omitted.

use crate::block_validator::BlockValidator;
use crate::blocks::is_bad_hash;
use crate::config::QuorumChainConfig;
use crate::error::Error;
use crate::evm::ChainContext;
use crate::events::{ChainEvent, ChainHeadEvent, ChainSideEvent, RemovedLogsEvent};
use crate::feed::{Feed, Subscription};
use crate::headerchain::{HeaderChain, WriteStatus};
use crate::lru::Lru;
use crate::mps::{self, PrivateStateManager, PrivateStateRepository};
use crate::privatecache::new_private_cache_provider;
use crate::private_state_manager::new_private_state_manager;
use crate::state_prefetcher::StatePrefetcher;
use crate::state_processor::StateProcessor;
use crate::tx_cacher;
use crate::types::{Prefetcher, Processor, Validator};
use quorum_common::format::{pretty_age_string, PrettyDuration, StorageSize};
use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, ChainReader, Engine, Signal};
use quorum_ethdb::rawdb::{self, LegacyTxLookupEntry};
use quorum_ethdb::{Database, IDEAL_BATCH_SIZE};
use quorum_params::ChainConfig;
use quorum_snapshot as snapshot;
use quorum_state::{StateDatabase, StateDb};
use quorum_trie::Config as TrieConfig;
use quorum_types::{make_signer, tx_difference, Block, Body, Header, Log, PrivateStateIdentifier, Receipt};
use quorum_vm::Config as VmConfig;
use std::cell::RefCell;
use std::collections::BinaryHeap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const BODY_CACHE_LIMIT: usize = 256;
pub const BLOCK_CACHE_LIMIT: usize = 256;
pub const RECEIPTS_CACHE_LIMIT: usize = 32;
pub const TX_LOOKUP_CACHE_LIMIT: usize = 1024;
pub const MAX_FUTURE_BLOCKS: usize = 256;
pub const MAX_TIME_FUTURE_BLOCKS: u64 = 30;
pub const TRIES_IN_MEMORY: u64 = 128;

/// BlockChainVersion ensures that an incompatible database forces a resync from scratch.
///
/// Changelog:
///
/// - Version 4
///   The following incompatible database changes were added:
///   * the `BlockNumber`, `TxHash`, `TxIndex`, `BlockHash` and `Index` fields of log are deleted
///   * the `Bloom` field of receipt is deleted
///   * the `BlockIndex` and `TxIndex` fields of txlookup are deleted
/// - Version 5
///  The following incompatible database changes were added:
///    * the `TxHash`, `GasCost`, and `ContractAddress` fields are no longer stored for a receipt
///    * the `TxHash`, `GasCost`, and `ContractAddress` fields are computed by looking up the
///      receipts' corresponding block
/// - Version 6
///  The following incompatible database changes were added:
///    * Transaction lookup information stores the corresponding block number instead of block hash
/// - Version 7
///  The following incompatible database changes were added:
///    * Use freezer as the ancient database to maintain all ancient data
/// - Version 8
///  The following incompatible database changes were added:
///    * New scheme for contract code in order to separate the codes and trie nodes
pub const BLOCK_CHAIN_VERSION: u64 = 8;

/// statsReportLimit is the time limit during import and export after which we always print out
/// progress. This avoids the user wondering what's going on.
const STATS_REPORT_LIMIT: Duration = Duration::from_secs(8);

fn err_insertion_interrupted() -> Error {
    Error::Other("insertion is interrupted".into())
}

fn is_insertion_interrupted(e: &Error) -> bool {
    matches!(e, Error::Other(s) if s == "insertion is interrupted")
}

/// CacheConfig contains the configuration values for the trie caching/pruning that's resident in
/// a blockchain.
#[derive(Clone, Debug)]
pub struct CacheConfig {
    /// Memory allowance (MB) to use for caching trie nodes in memory
    pub trie_clean_limit: usize,
    /// Disk journal for saving clean cache entries.
    pub trie_clean_journal: String,
    /// Time interval to dump clean cache to disk periodically
    pub trie_clean_rejournal: Duration,
    /// Whether to disable heuristic state prefetching for followup blocks
    pub trie_clean_no_prefetch: bool,
    /// Memory limit (MB) at which to start flushing dirty trie nodes to disk
    pub trie_dirty_limit: usize,
    /// Whether to disable trie write caching and GC altogether (archive node)
    pub trie_dirty_disabled: bool,
    /// Time limit after which to flush the current in-memory trie to disk
    pub trie_time_limit: Duration,
    /// Memory allowance (MB) to use for caching snapshot entries in memory
    pub snapshot_limit: usize,
    /// Whether to store preimage of trie key to the disk
    pub preimages: bool,
    /// Whether to persist the head block state to disk when a canonical block is imported
    /// (fix for KNOWN-ISSUES.md issue 1).
    ///
    /// Go only writes the head markers on import and leaves the head state in the in-memory trie
    /// cache until a periodic flush or a clean shutdown, so a node that only follows the chain
    /// from peers and is restarted finds its head state missing and rewinds all markers to the
    /// last flushed state, re-importing the chain from there. The node enables this so every
    /// imported canonical head is restartable. Default is false, which keeps the Go-equivalent
    /// crash/repair behaviour (and the repair tests) unchanged.
    pub persist_head_state: bool,

    /// Wait for snapshot construction on startup. TODO(karalabe): This is a dirty hack for
    /// testing, nuke it
    pub snapshot_wait: bool,
}

impl Default for CacheConfig {
    /// defaultCacheConfig are the default caching values if none are specified by the user (also
    /// used during testing).
    fn default() -> CacheConfig {
        CacheConfig {
            trie_clean_limit: 256,
            trie_clean_journal: String::new(),
            trie_clean_rejournal: Duration::ZERO,
            trie_clean_no_prefetch: false,
            trie_dirty_limit: 256,
            trie_dirty_disabled: false,
            trie_time_limit: Duration::from_secs(5 * 60),
            snapshot_limit: 256,
            preimages: false,
            snapshot_wait: true,
            persist_head_state: false,
        }
    }
}

/// The qlight `PrivateStateRootHashValidator`: validates the private state root hash of a block
/// being written.
pub trait PrivateStateRootHashValidator: Send + Sync {
    fn validate_private_state_root(&self, block_hash: &Hash, block_public_root: &Hash) -> Result<(), String>;
}

/// `sync.WaitGroup`
#[derive(Default)]
pub struct WaitGroup {
    n: Mutex<usize>,
    cv: Condvar,
}

impl WaitGroup {
    pub fn add(&self, d: usize) {
        *self.n.lock().unwrap() += d;
    }

    pub fn done(&self) {
        let mut g = self.n.lock().unwrap();
        *g -= 1;
        if *g == 0 {
            self.cv.notify_all();
        }
    }

    pub fn wait(&self) {
        let mut g = self.n.lock().unwrap();
        while *g != 0 {
            g = self.cv.wait(g).unwrap();
        }
    }
}

/// `wg.Add(1); defer wg.Done()`
struct WgGuard<'a>(&'a WaitGroup);

impl<'a> WgGuard<'a> {
    fn new(wg: &'a WaitGroup) -> WgGuard<'a> {
        wg.add(1);
        WgGuard(wg)
    }
}

impl Drop for WgGuard<'_> {
    fn drop(&mut self) {
        self.0.done();
    }
}

/// `event.SubscriptionScope`
#[derive(Default)]
pub(crate) struct Scope {
    inner: Mutex<(bool, Vec<Box<dyn Fn() + Send + Sync>>)>,
}

impl Scope {
    pub(crate) fn track<T: Clone + Send + 'static>(&self, sub: (Receiver<T>, Subscription<T>)) -> Option<(Receiver<T>, Subscription<T>)> {
        let mut g = self.inner.lock().unwrap();
        if g.0 {
            return None;
        }
        g.1.push(sub.1.unsubscribe_fn());
        Some(sub)
    }

    pub(crate) fn track_sub<T: Clone + Send + 'static>(&self, sub: Subscription<T>) -> Option<Subscription<T>> {
        let mut g = self.inner.lock().unwrap();
        if g.0 {
            return None;
        }
        g.1.push(sub.unsubscribe_fn());
        Some(sub)
    }

    pub(crate) fn close(&self) {
        let mut g = self.inner.lock().unwrap();
        g.0 = true;
        for f in g.1.drain(..) {
            f();
        }
    }
}

/// Go's `*prque.Prque` of (hash, -number) items.
type TrieGc = BinaryHeap<(i64, Hash)>;

static LAST_WRITE: AtomicU64 = AtomicU64::new(0);

/// `shouldPreserve`
pub type ShouldPreserve = Arc<dyn Fn(&Block) -> bool + Send + Sync>;
/// `terminateInsert`: testing hook used to terminate ancient receipt chain insertion.
pub type TerminateInsert = Arc<dyn Fn(&Hash, u64) -> bool + Send + Sync>;
/// `setPrivateState`: function to check extension and set private state
pub type SetPrivateState = Arc<dyn Fn(&[Log], &StateDb, &PrivateStateIdentifier) + Send + Sync>;

/// A follow-up block for the prefetch worker.
struct PrefetchJob {
    followup: Arc<Block>,
    root: Hash,
    interrupt: Arc<AtomicU32>,
}

/// The follow-up block is only prefetched when the previous block took at least this long to
/// process (see `insert_chain_locked`).
const PREFETCH_MIN_PROCESS: Duration = Duration::from_millis(10);

/// BlockChain represents the canonical chain given a database with a genesis block. The
/// Blockchain manages chain imports, reverts, chain reorganisations.
///
/// Importing blocks in to the block chain happens according to the set of rules defined by the
/// two stage Validator. Processing of blocks is done using the Processor which processes the
/// included transaction. The validation of the state is done in the second part of the
/// Validator. Failing results in aborting of the import.
///
/// The BlockChain also helps in returning blocks from **any** chain included in the database as
/// well as blocks that represents the canonical chain. It's important to note that GetBlock can
/// return any block and does not need to be included in the canonical one where as
/// GetBlockByNumber always represents the canonical chain.
pub struct BlockChain {
    chain_config: Arc<ChainConfig>,
    cache_config: CacheConfig,

    /// Low level persistent database to store final content in
    db: Arc<dyn Database>,
    /// Snapshot tree for fast trie leaf access
    snaps: RwLock<Option<Arc<snapshot::Tree>>>,
    /// Priority queue mapping block numbers to tries to gc
    triegc: Mutex<TrieGc>,
    /// Accumulates canonical block processing for trie dumping
    gcproc: Mutex<Duration>,
    /// Sender of the long-lived follow-up block prefetch worker (started on first use)
    prefetch_tx: Mutex<Option<std::sync::mpsc::Sender<PrefetchJob>>>,
    /// How long the main path took to process the previous block (microseconds); decides whether a
    /// follow-up prefetch has any latency to hide
    last_proc_micros: AtomicU64,

    /// txLookupLimit is the maximum number of blocks from head whose tx indices are reserved:
    ///  * 0:   means no limit and regenerate any missing indexes
    ///  * N:   means N block limit [HEAD-N+1, HEAD] and delete extra indexes
    ///  * nil: disable tx reindexer/deleter, but still index new blocks
    tx_lookup_limit: AtomicU64,

    hc: Arc<HeaderChain>,
    rm_logs_feed: Feed<RemovedLogsEvent>,
    chain_feed: Feed<ChainEvent>,
    chain_side_feed: Feed<ChainSideEvent>,
    chain_head_feed: Feed<ChainHeadEvent>,
    logs_feed: Feed<Vec<Log>>,
    block_proc_feed: Feed<bool>,
    scope: Scope,
    genesis_block: RwLock<Arc<Block>>,

    /// blockchain insertion lock
    chainmu: RwLock<()>,

    /// Current head of the block chain
    current_block: RwLock<Option<Arc<Block>>>,
    /// Current head of the fast-sync chain (may be above the block chain!)
    current_fast_block: RwLock<Option<Arc<Block>>>,

    /// State database to reuse between imports (contains state cache)
    state_cache: Arc<StateDatabase>,
    /// Cache for the most recent block bodies
    body_cache: Lru<Hash, Arc<Body>>,
    /// Cache for the most recent block bodies in RLP encoded format
    body_rlp_cache: Lru<Hash, Arc<Vec<u8>>>,
    /// Cache for the most recent receipts per block
    receipts_cache: Lru<Hash, Arc<Vec<Receipt>>>,
    /// Cache for the most recent entire blocks
    block_cache: Lru<Hash, Arc<Block>>,
    /// Cache for the most recent transaction lookup data.
    tx_lookup_cache: Lru<Hash, Arc<LegacyTxLookupEntry>>,
    /// future blocks are blocks added for later processing
    future_blocks: Lru<Hash, Arc<Block>>,

    /// blockchain quit channel
    quit: Signal,
    /// chain processing wait group for shutting down
    wg: WaitGroup,
    /// 0 if chain is running, 1 when stopped
    running: AtomicBool,
    /// interrupt signaler for block processing
    proc_interrupt: Arc<AtomicBool>,

    engine: Arc<dyn Engine>,
    /// Block and state validator interface
    validator: Arc<dyn Validator>,
    prefetcher: Arc<dyn Prefetcher>,
    /// Block transaction processor interface
    processor: Arc<dyn Processor>,
    vm_config: VmConfig,

    /// Function used to determine whether should preserve the given block.
    should_preserve: Option<ShouldPreserve>,
    /// Testing hook used to terminate ancient receipt chain insertion.
    terminate_insert: RwLock<Option<TerminateInsert>>,

    // Quorum
    /// quorum chain config holds all the possible configuration fields for GoQuorum
    quorum_config: QuorumChainConfig,
    /// Function to check extension and set private state
    set_private_state: RwLock<Option<SetPrivateState>>,

    /// privateStateManager manages private state(s) for this blockchain
    private_state_manager: RwLock<Arc<dyn PrivateStateManager>>,
    private_state_root_hash_validator: RwLock<Option<Arc<dyn PrivateStateRootHashValidator>>>,
    // End Quorum
    rand: crate::headerchain::FastRand,
}

/// `lru.Cache` of futureBlocks etc. are keyed by hash; this is the `rawdb.LegacyTxLookupEntry`
/// returned to callers.
pub type TxLookup = Arc<LegacyTxLookupEntry>;

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn hash_prefix(h: &Hash) -> String {
    hex::encode(&h.0[..4])
}

impl BlockChain {
    /// NewBlockChain returns a fully initialised block chain using information available in the
    /// database. It initialises the default Ethereum Validator and Processor.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<dyn Database>,
        cache_config: Option<CacheConfig>,
        chain_config: Arc<ChainConfig>,
        engine: Arc<dyn Engine>,
        vm_config: VmConfig,
        should_preserve: Option<ShouldPreserve>,
        tx_lookup_limit: Option<u64>,
        quorum_chain_config: Option<QuorumChainConfig>,
    ) -> Result<Arc<BlockChain>, Error> {
        // Go registers its metrics at package initialisation
        let _ = crate::metrics::chain();
        let cache_config = cache_config.unwrap_or_default();
        let quorum_chain_config = quorum_chain_config.unwrap_or_default();

        let state_cache = StateDatabase::with_config(
            db.clone(),
            Some(&TrieConfig { cache: cache_config.trie_clean_limit, journal: cache_config.trie_clean_journal.clone(), preimages: cache_config.preimages }),
        );

        let private_state_cache_provider = new_private_cache_provider(
            db.clone(),
            Some(TrieConfig { cache: cache_config.trie_clean_limit, journal: String::new(), preimages: cache_config.preimages }),
            Some(state_cache.clone()),
            quorum_chain_config.private_trie_cache_enabled(),
        );
        // Quorum: attempt to initialize PSM
        let psm = new_private_state_manager(db.clone(), private_state_cache_provider, chain_config.is_mps).map_err(Error::Other)?;

        let proc_interrupt = Arc::new(AtomicBool::new(false));
        let pi = proc_interrupt.clone();
        let hc = HeaderChain::new(db.clone(), chain_config.clone(), engine.clone(), Arc::new(move || pi.load(Ordering::SeqCst)))?;

        let bc = Arc::new_cyclic(|weak: &Weak<BlockChain>| BlockChain {
            chain_config: chain_config.clone(),
            cache_config: cache_config.clone(),
            db: db.clone(),
            snaps: RwLock::new(None),
            triegc: Mutex::new(BinaryHeap::new()),
            gcproc: Mutex::new(Duration::ZERO),
            prefetch_tx: Mutex::new(None),
            last_proc_micros: AtomicU64::new(0),
            tx_lookup_limit: AtomicU64::new(0),
            hc,
            rm_logs_feed: Feed::new(),
            chain_feed: Feed::new(),
            chain_side_feed: Feed::new(),
            chain_head_feed: Feed::new(),
            logs_feed: Feed::new(),
            block_proc_feed: Feed::new(),
            scope: Scope::default(),
            genesis_block: RwLock::new(Arc::new(Block::new_with_header(&Header::default()))),
            chainmu: RwLock::new(()),
            current_block: RwLock::new(None),
            current_fast_block: RwLock::new(None),
            state_cache,
            body_cache: Lru::new(BODY_CACHE_LIMIT),
            body_rlp_cache: Lru::new(BODY_CACHE_LIMIT),
            receipts_cache: Lru::new(RECEIPTS_CACHE_LIMIT),
            block_cache: Lru::new(BLOCK_CACHE_LIMIT),
            tx_lookup_cache: Lru::new(TX_LOOKUP_CACHE_LIMIT),
            future_blocks: Lru::new(MAX_FUTURE_BLOCKS),
            quit: Signal::new(),
            wg: WaitGroup::default(),
            running: AtomicBool::new(false),
            proc_interrupt,
            engine: engine.clone(),
            validator: Arc::new(BlockValidator::new(chain_config.clone(), weak.clone())),
            prefetcher: Arc::new(StatePrefetcher::new(chain_config.clone(), weak.clone(), engine.clone())),
            processor: Arc::new(StateProcessor::new(chain_config.clone(), weak.clone(), engine.clone())),
            vm_config,
            should_preserve,
            terminate_insert: RwLock::new(None),
            quorum_config: quorum_chain_config,
            set_private_state: RwLock::new(None),
            private_state_manager: RwLock::new(psm),
            private_state_root_hash_validator: RwLock::new(None),
            rand: crate::headerchain::FastRand::new(),
        });

        let genesis = bc.get_block_by_number(0).ok_or(Error::NoGenesis)?;
        *bc.genesis_block.write().unwrap() = genesis;

        // Initialize the chain with ancient data if it isn't empty.
        let mut tx_index_block: u64 = 0;

        if bc.empty() {
            rawdb::init_database_from_freezer(&*bc.db);
            // If ancient database is not empty, reconstruct all missing indices in the background.
            let frozen = bc.db.ancients().unwrap_or(0);
            if frozen > 0 {
                tx_index_block = frozen;
            }
        }
        bc.load_last_state()?;
        // Make sure the state associated with the block is available
        let head = bc.current_block();
        if StateDb::new_with_snaps(head.root(), bc.state_cache.clone(), bc.snaps()).is_err() {
            // Head state is missing, before the state recovery, find out the disk layer point of
            // snapshot(if it's enabled). Make sure the rewound point is lower than disk layer.
            let mut disk_root = Hash::ZERO;
            if bc.cache_config.snapshot_limit > 0 {
                disk_root = rawdb::read_snapshot_root(&*bc.db);
            }
            if disk_root != Hash::ZERO {
                log::warn!("Head state missing, repairing number={} hash={:x} snaproot={:x}", head.number_u64(), head.hash(), disk_root);

                let snap_disk = bc.set_head_beyond_root(head.number_u64(), disk_root)?;
                // Chain rewound, persist old snapshot number to indicate recovery procedure
                if snap_disk != 0 {
                    rawdb::write_snapshot_recovery_number(&*bc.db, snap_disk);
                }
            } else {
                log::warn!("Head state missing, repairing number={} hash={:x}", head.number_u64(), head.hash());
                bc.set_head(head.number_u64())?;
            }
        }

        // Quorum
        if bc.private_state_manager().check_at(&head.root()).is_err() {
            log::warn!("Head private state missing, resetting chain number={} hash={:x}", head.number_u64(), head.hash());
            bc.reset()?;
            return Ok(bc);
        }
        // End Quorum

        // Ensure that a previous crash in SetHead doesn't leave extra ancients
        if let Ok(frozen) = bc.db.ancients() {
            if frozen > 0 {
                let mut need_rewind = false;
                let mut low: u64 = 0;
                // The head full block may be rolled back to a very low height due to blockchain
                // repair. If the head full block is even lower than the ancient chain, truncate
                // the ancient store.
                let full_block = bc.current_block();
                if full_block.hash() != bc.genesis().hash() && full_block.number_u64() < frozen - 1 {
                    need_rewind = true;
                    low = full_block.number_u64();
                }
                // In fast sync, it may happen that ancient data has been written to the ancient
                // store, but the LastFastBlock has not been updated, truncate the extra data here.
                let fast_block = bc.current_fast_block();
                if fast_block.number_u64() < frozen - 1 {
                    need_rewind = true;
                    if fast_block.number_u64() < low || low == 0 {
                        low = fast_block.number_u64();
                    }
                }
                if need_rewind {
                    log::error!("Truncating ancient chain from={} to={}", bc.current_header().number.as_limbs()[0], low);
                    bc.set_head(low)?;
                }
            }
        }
        // The first thing the node will do is reconstruct the verification data for the head
        // block (ethash cache or clique voting snapshot). Might as well do it in advance.
        let _ = bc.engine.verify_header(&*bc, &bc.current_header(), true);

        // Check the current state of the block hashes and make sure that we do not have any of
        // the bad blocks in our chain
        for hash in crate::blocks::bad_hashes() {
            if let Some(header) = bc.get_header_by_hash(&hash) {
                // get the canonical block corresponding to the offending header's number
                let header_by_number = bc.get_header_by_number(header.number.as_limbs()[0]);
                // make sure the headerByNumber (if present) is in our current canonical chain
                if let Some(hbn) = header_by_number {
                    if hbn.hash() == header.hash() {
                        log::error!("Found bad hash, rewinding chain number={} hash={:x}", header.number, header.parent_hash);
                        bc.set_head(header.number.as_limbs()[0].wrapping_sub(1))?;
                        log::error!("Chain rewind was successful, resuming normal operation");
                    }
                }
            }
        }
        // Load any existing snapshot, regenerating it if loading failed
        if bc.cache_config.snapshot_limit > 0 {
            // If the chain was rewound past the snapshot persistent layer (causing a recovery
            // block number to be persisted to disk), check if we're still in recovery mode and in
            // that case, don't invalidate the snapshot on a head mismatch.
            let mut recover = false;

            let head = bc.current_block();
            if let Some(layer) = rawdb::read_snapshot_recovery_number(&*bc.db) {
                if layer > head.number_u64() {
                    log::warn!("Enabling snapshot recovery chainhead={} diskbase={}", head.number_u64(), layer);
                    recover = true;
                }
            }
            match snapshot::Tree::new(bc.state_cache.trie_db().disk_db().clone(), bc.state_cache.trie_db().clone(), bc.cache_config.snapshot_limit, head.root(), !bc.cache_config.snapshot_wait, true, recover) {
                Ok(t) => *bc.snaps.write().unwrap() = Some(Arc::new(t)),
                Err(e) => log::error!("Error trying to load snapshot err={}", e),
            }
        }
        // Take ownership of this particular state
        Self::spawn_update(&bc);
        if let Some(limit) = tx_lookup_limit {
            bc.tx_lookup_limit.store(limit, Ordering::SeqCst);

            // Subscribe before the background maintainer starts: a block inserted right after
            // construction must not be missed by the tx index updater.
            let head_sub = bc.subscribe_chain_head_event();
            bc.wg.add(1);
            Self::spawn_maintain_tx_index(&bc, tx_index_block, head_sub);
        }
        // If periodic cache journal is required, spin it up.
        if !bc.cache_config.trie_clean_rejournal.is_zero() {
            let mut rejournal = bc.cache_config.trie_clean_rejournal;
            if rejournal < Duration::from_secs(60) {
                log::warn!("Sanitizing invalid trie cache journal time provided={:?} updated={:?}", rejournal, Duration::from_secs(60));
                rejournal = Duration::from_secs(60);
            }
            let triedb = bc.state_cache.trie_db().clone();
            let journal = bc.cache_config.trie_clean_journal.clone();
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            bc.quit.subscribe(move || {
                let _ = tx.send(());
            });
            bc.wg.add(1);
            let me = bc.clone();
            std::thread::Builder::new()
                .name("trie-cache-journal".into())
                .spawn(move || {
                    triedb.save_cache_periodically(&journal, rejournal, &rx);
                    me.wg.done();
                })
                .expect("spawn trie cache journaller");
        }
        Ok(bc)
    }

    /// Quorum
    /// Decorates NewBlockChain with multitenancy flag
    #[allow(clippy::too_many_arguments)]
    pub fn new_multitenant(
        db: Arc<dyn Database>,
        cache_config: Option<CacheConfig>,
        chain_config: Arc<ChainConfig>,
        engine: Arc<dyn Engine>,
        vm_config: VmConfig,
        should_preserve: Option<ShouldPreserve>,
        tx_lookup_limit: Option<u64>,
        quorum_chain_config: Option<QuorumChainConfig>,
    ) -> Result<Arc<BlockChain>, Error> {
        let q = match quorum_chain_config {
            None => QuorumChainConfig::new(true, false, false, false),
            Some(q) => QuorumChainConfig::new(true, q.revert_reason_enabled(), q.privacy_marker_enabled(), q.private_trie_cache_enabled()),
        };
        BlockChain::new(db, cache_config, chain_config, engine, vm_config, should_preserve, tx_lookup_limit, Some(q))
    }

    // Quorum

    pub fn private_state_manager(&self) -> Arc<dyn PrivateStateManager> {
        self.private_state_manager.read().unwrap().clone()
    }

    pub fn set_private_state_manager(&self, psm: Arc<dyn PrivateStateManager>) {
        *self.private_state_manager.write().unwrap() = psm;
    }

    // End Quorum

    /// GetVMConfig returns the block chain VM config.
    pub fn vm_config(&self) -> &VmConfig {
        &self.vm_config
    }

    /// The low level database.
    pub fn db(&self) -> &Arc<dyn Database> {
        &self.db
    }

    /// The header chain.
    pub fn header_chain(&self) -> &Arc<HeaderChain> {
        &self.hc
    }

    /// The cache config the chain was created with.
    pub fn cache_config(&self) -> &CacheConfig {
        &self.cache_config
    }

    /// empty returns an indicator whether the blockchain is empty. Note, it's a special case that
    /// we connect a non-empty ancient database with an empty node, so that we can plugin the
    /// ancient into node seamlessly.
    fn empty(&self) -> bool {
        let genesis = self.genesis().hash();
        for hash in [rawdb::read_head_block_hash(&*self.db), rawdb::read_head_header_hash(&*self.db), rawdb::read_head_fast_block_hash(&*self.db)] {
            if hash != genesis {
                return false;
            }
        }
        true
    }

    /// loadLastState loads the last known chain state from the database. This method assumes that
    /// the chain manager mutex is held.
    fn load_last_state(&self) -> Result<(), Error> {
        // Restore the last known head block
        let head = rawdb::read_head_block_hash(&*self.db);
        if head == Hash::ZERO {
            // Corrupt or empty database, init from scratch
            log::warn!("Empty database, resetting chain");
            return self.reset();
        }
        // Make sure the entire head block is available
        let current_block = match self.get_block_by_hash(&head) {
            Some(b) => b,
            None => {
                // Corrupt or empty database, init from scratch
                log::warn!("Head block missing, resetting chain hash={:x}", head);
                return self.reset();
            }
        };

        // Quorum
        if self.private_state_manager().state_repository(&current_block.root()).is_err() {
            log::warn!("Head private state missing, resetting chain number={} hash={:x}", current_block.number_u64(), current_block.hash());
            *self.current_block.write().unwrap() = Some(current_block);
            return self.reset();
        }
        // /Quorum

        // Everything seems to be fine, set as the head block
        *self.current_block.write().unwrap() = Some(current_block.clone());

        // Restore the last known head header
        let mut current_header = Arc::new(current_block.header());
        let head = rawdb::read_head_header_hash(&*self.db);
        if head != Hash::ZERO {
            if let Some(header) = self.get_header_by_hash(&head) {
                current_header = header;
            }
        }
        self.hc.set_current_header(current_header.clone());

        // Restore the last known head fast block
        *self.current_fast_block.write().unwrap() = Some(current_block.clone());

        let head = rawdb::read_head_fast_block_hash(&*self.db);
        if head != Hash::ZERO {
            if let Some(block) = self.get_block_by_hash(&head) {
                *self.current_fast_block.write().unwrap() = Some(block);
            }
        }
        // Issue a status log for the user
        let current_fast_block = self.current_fast_block();

        let header_td = self.get_td(&current_header.hash(), current_header.number.as_limbs()[0]);
        let block_td = self.get_td(&current_block.hash(), current_block.number_u64());
        let fast_td = self.get_td(&current_fast_block.hash(), current_fast_block.number_u64());

        log::info!("Loaded most recent local header number={} hash={:x} td={:?}", current_header.number, current_header.hash(), header_td);
        log::info!("Loaded most recent local full block number={} hash={:x} td={:?}", current_block.number_u64(), current_block.hash(), block_td);
        log::info!("Loaded most recent local fast block number={} hash={:x} td={:?}", current_fast_block.number_u64(), current_fast_block.hash(), fast_td);
        if let Some(pivot) = rawdb::read_last_pivot_number(&*self.db) {
            log::info!("Loaded last fast-sync pivot marker number={}", pivot);
        }
        Ok(())
    }

    /// SetHead rewinds the local chain to a new head. Depending on whether the node was fast
    /// synced or full synced and in which state, the method will try to delete minimal data from
    /// disk whilst retaining chain consistency.
    pub fn set_head(&self, head: u64) -> Result<(), Error> {
        self.set_head_beyond_root(head, Hash::ZERO).map(|_| ())
    }

    /// SetHeadBeyondRoot rewinds the local chain to a new head with the extra condition that the
    /// rewind must pass the specified state root. This method is meant to be used when rewinding
    /// with snapshots enabled to ensure that we go back further than persistent disk layer.
    /// Depending on whether the node was fast synced or full, and in which state, the method will
    /// try to delete minimal data from disk whilst retaining chain consistency.
    ///
    /// The method returns the block number where the requested root cap was found.
    pub fn set_head_beyond_root(&self, head: u64, root: Hash) -> Result<u64, Error> {
        let _chainmu = self.chainmu.write().unwrap();

        // Track the block number of the requested root hash
        let mut root_number: u64 = 0; // (no root == always 0)

        // Retrieve the last pivot block to short circuit rollbacks beyond it and the current
        // freezer limit to start nuking id underflown
        let pivot = rawdb::read_last_pivot_number(&*self.db);
        let frozen = self.db.ancients().unwrap_or(0);

        let mut update_fn = |db: &dyn quorum_ethdb::KeyValueWriter, header: &Header| -> (u64, bool) {
            // Rewind the block chain, ensuring we don't end up with a stateless head block. Note,
            // depth equality is permitted to allow using SetHead as a chain reparation mechanism
            // without deleting any data!
            let header_number = header.number.as_limbs()[0];
            let current_block = self.current_block_opt();
            if let Some(cb) = &current_block {
                if header_number <= cb.number_u64() {
                    let mut new_head_block = self.get_block(&header.hash(), header_number);
                    let nhb: Arc<Block> = match new_head_block.take() {
                        None => {
                            log::error!("Gap in the chain, rewinding to genesis number={} hash={:x}", header.number, header.hash());
                            self.genesis()
                        }
                        Some(mut nhb) => {
                            // Block exists, keep rewinding until we find one with state, keeping
                            // rewinding until we exceed the optional threshold root hash
                            let mut beyond_root = root == Hash::ZERO; // Flag whether we're beyond the requested root (no root, always true)

                            loop {
                                // If a root threshold was requested but not yet crossed, check
                                if root != Hash::ZERO && !beyond_root && nhb.root() == root {
                                    beyond_root = true;
                                    root_number = nhb.number_u64();
                                }
                                if StateDb::new_with_snaps(nhb.root(), self.state_cache.clone(), self.snaps()).is_err() {
                                    log::trace!("Block state missing, rewinding further number={} hash={:x}", nhb.number_u64(), nhb.hash());
                                    if pivot.is_none() || nhb.number_u64() > pivot.unwrap() {
                                        if let Some(parent) = self.get_block(&nhb.parent_hash(), nhb.number_u64().wrapping_sub(1)) {
                                            nhb = parent;
                                            continue;
                                        }
                                        log::error!("Missing block in the middle, aiming genesis number={} hash={:x}", nhb.number_u64().wrapping_sub(1), nhb.parent_hash());
                                        nhb = self.genesis();
                                    } else {
                                        log::trace!("Rewind passed pivot, aiming genesis number={} hash={:x} pivot={}", nhb.number_u64(), nhb.hash(), pivot.unwrap());
                                        nhb = self.genesis();
                                    }
                                }
                                if beyond_root || nhb.number_u64() == 0 {
                                    log::debug!("Rewound to block with state number={} hash={:x}", nhb.number_u64(), nhb.hash());
                                    break;
                                }
                                log::debug!("Skipping block with threshold state number={} hash={:x} root={:x}", nhb.number_u64(), nhb.hash(), nhb.root());
                                match self.get_block(&nhb.parent_hash(), nhb.number_u64().wrapping_sub(1)) {
                                    Some(p) => nhb = p, // Keep rewinding
                                    None => {
                                        // Go dereferences a nil block here; the chain is corrupt.
                                        crate::headerchain::crit("Missing parent while rewinding", "nil block");
                                    }
                                }
                            }
                            nhb
                        }
                    };
                    rawdb::write_head_block_hash(db, &nhb.hash());

                    // Degrade the chain markers if they are explicitly reverted. In theory we
                    // should update all in-memory markers in the last step, however the direction
                    // of SetHead is from high to low, so it's safe the update in-memory markers
                    // directly.
                    *self.current_block.write().unwrap() = Some(nhb);
                }
            }
            // Rewind the fast block in a simpleton way to the target head
            if let Some(cfb) = self.current_fast_block_opt() {
                if header_number < cfb.number_u64() {
                    let new_head_fast_block = self.get_block(&header.hash(), header_number);
                    // If either blocks reached nil, reset to the genesis state
                    let nhfb = new_head_fast_block.unwrap_or_else(|| self.genesis());
                    rawdb::write_head_fast_block_hash(db, &nhfb.hash());

                    // Degrade the chain markers if they are explicitly reverted. In theory we
                    // should update all in-memory markers in the last step, however the direction
                    // of SetHead is from high to low, so it's safe the update in-memory markers
                    // directly.
                    *self.current_fast_block.write().unwrap() = Some(nhfb);
                }
            }
            let mut local_head = head;
            if let Some(cb) = self.current_block_opt() {
                local_head = cb.number_u64();
            }

            // If setHead underflown the freezer threshold and the block processing intent
            // afterwards is full block importing, delete the chain segment between the
            // stateful-block and the sethead target.
            let mut wipe = false;
            if local_head + 1 < frozen {
                wipe = pivot.is_none() || local_head >= pivot.unwrap();
            }
            (local_head, wipe) // Only force wipe if full synced
        };
        // Rewind the header chain, deleting all block bodies until then
        let mut del_fn = |db: &dyn quorum_ethdb::KeyValueWriter, hash: &Hash, num: u64| {
            // Ignore the error here since light client won't hit this path
            let frozen = self.db.ancients().unwrap_or(0);
            if num + 1 <= frozen {
                // Truncate all relative data(header, total difficulty, body, receipt and
                // canonical hash) from ancient store.
                if let Err(e) = self.db.truncate_ancients(num) {
                    crate::headerchain::crit(&format!("Failed to truncate ancient data number={}", num), &e.to_string());
                }
                // Remove the hash <-> number mapping from the active store.
                rawdb::delete_header_number(db, hash);
            } else {
                // Remove relative body and receipts from the active store. The header, total
                // difficulty and canonical hash will be removed in the hc.SetHead function.
                rawdb::delete_body(db, hash, num);
                rawdb::delete_receipts(db, hash, num);
            }
            // Todo(rjl493456442) txlookup, bloombits, etc
        };
        // If SetHead was only called as a chain reparation method, try to skip touching the
        // header chain altogether, unless the freezer is broken
        let cb = self.current_block_opt();
        match cb {
            Some(block) if block.number_u64() == head => {
                let (target, force) = update_fn(&*self.db, block.header_ref());
                if force {
                    self.hc.set_head(target, Some(&mut update_fn), Some(&mut del_fn));
                }
            }
            _ => {
                // Rewind the chain to the requested head and keep going backwards until a block
                // with a state is found or fast sync pivot is passed
                log::warn!("Rewinding blockchain target={}", head);
                self.hc.set_head(head, Some(&mut update_fn), Some(&mut del_fn));
            }
        }
        // Clear out any stale content from the caches
        self.body_cache.purge();
        self.body_rlp_cache.purge();
        self.receipts_cache.purge();
        self.block_cache.purge();
        self.tx_lookup_cache.purge();
        self.future_blocks.purge();

        self.load_last_state()?;
        Ok(root_number)
    }

    /// FastSyncCommitHead sets the current head block to the one defined by the hash irrelevant
    /// what the chain contents were prior.
    pub fn fast_sync_commit_head(&self, hash: &Hash) -> Result<(), Error> {
        // Make sure that both the block as well at its state trie exists
        let block = self.get_block_by_hash(hash).ok_or_else(|| Error::Other(format!("non existent block [{}..]", hash_prefix(hash))))?;
        self.state_cache.open_trie(block.root()).map_err(|e| Error::Other(e.to_string()))?;
        // If all checks out, manually set the head block
        {
            let _g = self.chainmu.write().unwrap();
            *self.current_block.write().unwrap() = Some(block.clone());
        }

        // Destroy any existing state snapshot and regenerate it in the background, also resuming
        // the normal maintenance of any previously paused snapshot.
        if let Some(snaps) = self.snaps() {
            snaps.rebuild(&block.root());
        }
        log::info!("Committed new head block number={} hash={:x}", block.number_u64(), hash);
        Ok(())
    }

    /// GasLimit returns the gas limit of the current HEAD block.
    pub fn gas_limit(&self) -> u64 {
        let _g = self.chainmu.read().unwrap();
        self.current_block().gas_limit()
    }

    fn current_block_opt(&self) -> Option<Arc<Block>> {
        self.current_block.read().unwrap().clone()
    }

    fn current_fast_block_opt(&self) -> Option<Arc<Block>> {
        self.current_fast_block.read().unwrap().clone()
    }

    /// CurrentBlock retrieves the current head block of the canonical chain. The block is
    /// retrieved from the blockchain's internal cache.
    pub fn current_block(&self) -> Arc<Block> {
        self.current_block_opt().expect("current block is set once the chain is loaded")
    }

    /// Snapshots returns the blockchain snapshot tree.
    pub fn snapshots(&self) -> Option<Arc<snapshot::Tree>> {
        self.snaps()
    }

    fn snaps(&self) -> Option<Arc<snapshot::Tree>> {
        self.snaps.read().unwrap().clone()
    }

    /// CurrentFastBlock retrieves the current fast-sync head block of the canonical chain. The
    /// block is retrieved from the blockchain's internal cache.
    pub fn current_fast_block(&self) -> Arc<Block> {
        self.current_fast_block_opt().expect("current fast block is set once the chain is loaded")
    }

    /// Validator returns the current validator.
    pub fn validator(&self) -> &Arc<dyn Validator> {
        &self.validator
    }

    /// Processor returns the current processor.
    pub fn processor(&self) -> &Arc<dyn Processor> {
        &self.processor
    }

    /// State returns a new mutable state based on the current HEAD block.
    pub fn state(&self) -> Result<(Rc<StateDb>, Rc<dyn PrivateStateRepository>), Error> {
        self.state_at(&self.current_block().root())
    }

    /// Quorum
    ///
    /// StatePSI returns a new mutable public state and a mutable private state for given PSI,
    /// based on the current HEAD block.
    pub fn state_psi(&self, psi: &PrivateStateIdentifier) -> Result<(Rc<StateDb>, Rc<StateDb>), Error> {
        self.state_at_psi(&self.current_block().root(), psi)
    }

    /// Quorum
    ///
    /// SetPrivateStateRootHashValidator allows injecting a private state root hash validator
    pub fn set_private_state_root_hash_validator(&self, psrhv: Option<Arc<dyn PrivateStateRootHashValidator>>) {
        *self.private_state_root_hash_validator.write().unwrap() = psrhv;
    }

    /// StatePSI returns a new mutable public state and a mutable private state for the given PSI,
    /// based on a particular point in time.
    pub fn state_at_psi(&self, root: &Hash, psi: &PrivateStateIdentifier) -> Result<(Rc<StateDb>, Rc<StateDb>), Error> {
        let (public_state_db, private_state_repo) = self.state_at(root)?;
        let private_state_db = private_state_repo.state_psi(psi).map_err(Error::Other)?;
        Ok((public_state_db, private_state_db))
    }

    /// StateAt returns a new mutable public state and a new mutable private state repo based on a
    /// particular point in time. The returned private state repo can be used to obtain a mutable
    /// private state for a given PSI
    pub fn state_at(&self, root: &Hash) -> Result<(Rc<StateDb>, Rc<dyn PrivateStateRepository>), Error> {
        let public_state_db = StateDb::new_with_snaps(*root, self.state_cache.clone(), self.snaps()).map_err(Error::Other)?;

        let private_state_repo = self.private_state_manager().state_repository(root).map_err(Error::Other)?;

        Ok((Rc::new(public_state_db), Rc::from(private_state_repo)))
    }

    /// StateCache returns the caching database underpinning the blockchain instance.
    pub fn state_cache(&self) -> &Arc<StateDatabase> {
        &self.state_cache
    }

    /// Reset purges the entire blockchain, restoring it to its genesis state.
    pub fn reset(&self) -> Result<(), Error> {
        self.reset_with_genesis_block(self.genesis())
    }

    /// ResetWithGenesisBlock purges the entire blockchain, restoring it to the specified genesis
    /// state.
    pub fn reset_with_genesis_block(&self, genesis: Arc<Block>) -> Result<(), Error> {
        // Dump the entire block chain and purge the caches
        self.set_head(0)?;
        let _g = self.chainmu.write().unwrap();

        // Prepare the genesis block and reinitialise the chain
        let batch = self.db.new_batch();
        rawdb::write_td(&*batch, &genesis.hash(), genesis.number_u64(), &genesis.difficulty());
        rawdb::write_block(&*batch, &genesis);
        if let Err(e) = batch.write() {
            crate::headerchain::crit("Failed to write genesis block", &e.to_string());
        }
        self.write_head_block(&genesis);

        // Last update all in-memory chain markers
        *self.genesis_block.write().unwrap() = genesis.clone();
        *self.current_block.write().unwrap() = Some(genesis.clone());
        self.hc.set_genesis(Arc::new(genesis.header()));
        self.hc.set_current_header(Arc::new(genesis.header()));
        *self.current_fast_block.write().unwrap() = Some(genesis);
        Ok(())
    }

    /// Export writes the active chain to the given writer.
    pub fn export(&self, w: &mut dyn std::io::Write) -> Result<(), Error> {
        self.export_n(w, 0, self.current_block().number_u64())
    }

    /// ExportN writes a subset of the active chain to the given writer.
    pub fn export_n(&self, w: &mut dyn std::io::Write, first: u64, last: u64) -> Result<(), Error> {
        let _g = self.chainmu.read().unwrap();

        if first > last {
            return Err(Error::Other(format!("export failed: first ({}) is greater than last ({})", first, last)));
        }
        log::info!("Exporting batch of blocks count={}", last - first + 1);

        let (start, mut reported) = (Instant::now(), Instant::now());
        for nr in first..=last {
            let block = self.get_block_by_number(nr).ok_or_else(|| Error::Other(format!("export failed on #{}: not found", nr)))?;
            let mut buf = Vec::new();
            quorum_rlp::Encodable::rlp_append(&*block, &mut buf);
            w.write_all(&buf).map_err(|e| Error::Other(e.to_string()))?;
            if reported.elapsed() >= STATS_REPORT_LIMIT {
                log::info!("Exporting blocks exported={} elapsed={}", block.number_u64() - first, PrettyDuration(start.elapsed().into()));
                reported = Instant::now();
            }
        }
        Ok(())
    }

    /// flushHeadState persists the state trie of the current head block to disk.
    ///
    /// A node that only follows the chain (sync / block propagation from peers) never commits
    /// through consensus, so its head state would otherwise stay in the in-memory trie cache until
    /// a periodic flush or a clean shutdown. A restart then found the head state missing and
    /// rewound all head markers to the last flushed state, re-importing the chain from there.
    /// Flushing the head state together with the head marker keeps the persisted head restartable.
    fn flush_head_state(&self) {
        // Archive nodes commit every trie to disk on write already.
        if self.cache_config.trie_dirty_disabled || !self.cache_config.persist_head_state {
            return;
        }
        let head = self.current_block();
        let root = head.root();
        let triedb = self.state_cache.trie_db();
        if let Err(e) = triedb.commit(root, false, None) {
            log::error!("Failed to commit head state to disk block={} hash={:x} err={}", head.number_u64(), head.hash(), e);
        }
    }

    /// writeHeadBlock injects a new head block into the current block chain. This method assumes
    /// that the block is indeed a true head. It will also reset the head header and the head fast
    /// sync block to this very same block if they are older or if they are on a different side
    /// chain.
    ///
    /// Note, this function assumes that the `mu` mutex is held!
    fn write_head_block(&self, block: &Arc<Block>) {
        let number = block.number_u64();
        let number_256 = block.number();
        let hash = block.hash();
        // If the block is on a side chain or an unknown one, force other heads onto it too
        let canonical_changed = rawdb::read_canonical_hash(&*self.db, number) != hash;
        // A block can already have its canonical hash written while the head header/fast markers
        // still lag behind it: a header-only sync writes the canonical mapping before the bodies
        // are imported from peers. Advance each marker when it points at an older block (or a
        // different block at the same height) so the follow path does not leave them stale.
        let header = self.current_header();
        let header_number = header.number;
        let update_header = canonical_changed || number_256 > header_number || (number_256 == header_number && hash != header.hash());
        let fast = self.current_fast_block();
        let fast_number = fast.number();
        let update_fast = canonical_changed || number_256 > fast_number || (number_256 == fast_number && hash != fast.hash());

        // Add the block to the canonical chain number scheme and mark as the head
        let batch = self.db.new_batch();
        rawdb::write_canonical_hash(&*batch, &hash, number);
        rawdb::write_tx_lookup_entries_by_block(&*batch, block);
        rawdb::write_head_block_hash(&*batch, &hash);

        // If the block is better than our head or is on a different chain, force update heads
        if update_header {
            rawdb::write_head_header_hash(&*batch, &hash);
        }
        if update_fast {
            rawdb::write_head_fast_block_hash(&*batch, &hash);
        }
        // Flush the whole batch into the disk, exit the node if failed
        if let Err(e) = batch.write() {
            crate::headerchain::crit("Failed to update chain indexes and markers", &e.to_string());
        }
        // Update all in-memory chain markers in the last step
        if update_header {
            self.hc.set_current_header(Arc::new(block.header()));
        }
        if update_fast {
            *self.current_fast_block.write().unwrap() = Some(block.clone());
        }
        *self.current_block.write().unwrap() = Some(block.clone());
    }

    /// Genesis retrieves the chain's genesis block.
    pub fn genesis(&self) -> Arc<Block> {
        self.genesis_block.read().unwrap().clone()
    }

    /// GetBody retrieves a block body (transactions and uncles) from the database by hash,
    /// caching it if found.
    pub fn get_body(&self, hash: &Hash) -> Option<Arc<Body>> {
        // Short circuit if the body's already in the cache, retrieve otherwise
        if let Some(body) = self.body_cache.get(hash) {
            return Some(body);
        }
        let number = self.hc.get_block_number(hash)?;
        let body = Arc::new(rawdb::read_body(&*self.db, hash, number)?);
        // Cache the found body for next time and return
        self.body_cache.add(*hash, body.clone());
        Some(body)
    }

    /// GetBodyRLP retrieves a block body in RLP encoding from the database by hash, caching it if
    /// found.
    pub fn get_body_rlp(&self, hash: &Hash) -> Option<Arc<Vec<u8>>> {
        // Short circuit if the body's already in the cache, retrieve otherwise
        if let Some(body) = self.body_rlp_cache.get(hash) {
            return Some(body);
        }
        let number = self.hc.get_block_number(hash)?;
        let body = rawdb::read_body_rlp(&*self.db, hash, number);
        if body.is_empty() {
            return None;
        }
        let body = Arc::new(body);
        // Cache the found body for next time and return
        self.body_rlp_cache.add(*hash, body.clone());
        Some(body)
    }

    /// HasBlock checks if a block is fully present in the database or not.
    pub fn has_block(&self, hash: &Hash, number: u64) -> bool {
        if self.block_cache.contains(hash) {
            return true;
        }
        rawdb::has_body(&*self.db, hash, number)
    }

    /// HasFastBlock checks if a fast block is fully present in the database or not.
    pub fn has_fast_block(&self, hash: &Hash, number: u64) -> bool {
        if !self.has_block(hash, number) {
            return false;
        }
        if self.receipts_cache.contains(hash) {
            return true;
        }
        rawdb::has_receipts(&*self.db, hash, number)
    }

    /// HasState checks if state trie is fully present in the database or not.
    pub fn has_state(&self, hash: &Hash) -> bool {
        self.state_cache.open_trie(*hash).is_ok()
    }

    /// HasBlockAndState checks if a block and associated state trie is fully present in the
    /// database or not, caching it if present.
    pub fn has_block_and_state(&self, hash: &Hash, number: u64) -> bool {
        // Check first that the block itself is known
        match self.get_block(hash, number) {
            None => false,
            Some(block) => self.has_state(&block.root()),
        }
    }

    /// GetBlock retrieves a block from the database by hash and number, caching it if found.
    pub fn get_block(&self, hash: &Hash, number: u64) -> Option<Arc<Block>> {
        // Short circuit if the block's already in the cache, retrieve otherwise
        if let Some(block) = self.block_cache.get(hash) {
            return Some(block);
        }
        let block = Arc::new(rawdb::read_block(&*self.db, hash, number)?);
        // Cache the found block for next time and return
        self.block_cache.add(block.hash(), block.clone());
        Some(block)
    }

    /// GetBlockByHash retrieves a block from the database by hash, caching it if found.
    pub fn get_block_by_hash(&self, hash: &Hash) -> Option<Arc<Block>> {
        let number = self.hc.get_block_number(hash)?;
        self.get_block(hash, number)
    }

    /// GetBlockByNumber retrieves a block from the database by number, caching it (associated
    /// with its hash) if found.
    pub fn get_block_by_number(&self, number: u64) -> Option<Arc<Block>> {
        let hash = rawdb::read_canonical_hash(&*self.db, number);
        if hash == Hash::ZERO {
            return None;
        }
        self.get_block(&hash, number)
    }

    /// GetReceiptsByHash retrieves the receipts for all transactions in a given block.
    pub fn get_receipts_by_hash(&self, hash: &Hash) -> Option<Arc<Vec<Receipt>>> {
        if let Some(receipts) = self.receipts_cache.get(hash) {
            return Some(receipts);
        }
        let number = rawdb::read_header_number(&*self.db, hash)?;
        let receipts = Arc::new(rawdb::read_receipts(&*self.db, hash, number, &self.chain_config)?);
        self.receipts_cache.add(*hash, receipts.clone());
        Some(receipts)
    }

    /// (Quorum) GetPMTPrivateReceiptsByHash retrieves the receipts for all internal private
    /// transactions (i.e. the private transaction for a privacy marker transaction) in a given
    /// block. `psi` is the private state identifier of the user context.
    pub fn get_pmt_private_receipts_by_hash(&self, psi: Option<&PrivateStateIdentifier>, hash: &Hash) -> Result<Vec<Receipt>, Error> {
        let psm = self.private_state_manager().resolve_for_user_context(psi).map_err(Error::Other)?;

        let all_receipts = self.get_receipts_by_hash(hash);

        let block = match self.get_block_by_hash(hash) {
            Some(b) => b,
            None => return Ok(Vec::new()),
        };

        let mut private_receipts = Vec::new();
        for (i, tx) in block.transactions().iter().enumerate() {
            if tx.is_privacy_marker() {
                let receipt = &all_receipts.as_ref().ok_or_else(|| Error::Other("could not find receipt for private transaction".into()))?[i];
                match receipt.ps_receipts.as_ref().and_then(|m| m.get(&psm.id)) {
                    Some(r) => private_receipts.push(r.clone()),
                    None => return Err(Error::Other("could not find receipt for private transaction".into())),
                }
            }
        }
        Ok(private_receipts)
    }

    /// GetBlocksFromHash returns the block corresponding to hash and up to n-1 ancestors.
    /// [deprecated by eth/62]
    pub fn get_blocks_from_hash(&self, hash: &Hash, n: usize) -> Vec<Arc<Block>> {
        let mut blocks = Vec::new();
        let mut number = match self.hc.get_block_number(hash) {
            Some(n) => n,
            None => return blocks,
        };
        let mut hash = *hash;
        for _ in 0..n {
            let block = match self.get_block(&hash, number) {
                Some(b) => b,
                None => break,
            };
            hash = block.parent_hash();
            blocks.push(block);
            number = number.wrapping_sub(1);
        }
        blocks
    }

    /// GetUnclesInChain retrieves all the uncles from a given block backwards until a specific
    /// distance is reached.
    pub fn get_uncles_in_chain(&self, block: Option<Arc<Block>>, length: usize) -> Vec<Header> {
        let mut uncles = Vec::new();
        let mut block = block;
        let mut i = 0;
        while let Some(b) = block {
            if i >= length {
                break;
            }
            uncles.extend(b.uncles().iter().cloned());
            block = self.get_block(&b.parent_hash(), b.number_u64().wrapping_sub(1));
            i += 1;
        }
        uncles
    }

    /// TrieNode retrieves a blob of data associated with a trie node either from ephemeral
    /// in-memory cache, or from persistent storage.
    pub fn trie_node(&self, hash: &Hash) -> Result<Vec<u8>, Error> {
        self.state_cache.trie_db().node(hash).map_err(|e| Error::Other(e.to_string()))
    }

    /// ContractCode retrieves a blob of data associated with a contract hash either from
    /// ephemeral in-memory cache, or from persistent storage.
    pub fn contract_code(&self, hash: &Hash) -> Result<Arc<Vec<u8>>, Error> {
        self.state_cache.contract_code(&Hash::ZERO, hash).map_err(Error::Other)
    }

    /// ContractCodeWithPrefix retrieves a blob of data associated with a contract hash either
    /// from ephemeral in-memory cache, or from persistent storage.
    ///
    /// If the code doesn't exist in the in-memory cache, check the storage with new code scheme.
    pub fn contract_code_with_prefix(&self, hash: &Hash) -> Result<Arc<Vec<u8>>, Error> {
        self.state_cache.contract_code_with_prefix(&Hash::ZERO, hash).map_err(Error::Other)
    }

    /// Stop stops the blockchain service. If any imports are currently in progress it will abort
    /// them using the procInterrupt.
    pub fn stop(&self) {
        if self.running.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return;
        }
        // Unsubscribe all subscriptions registered from blockchain
        self.scope.close();
        self.quit.close();
        self.stop_insert();
        self.wg.wait();

        // Ensure that the entirety of the state snapshot is journalled to disk.
        let mut snap_base = Hash::ZERO;
        if let Some(snaps) = self.snaps() {
            match snaps.journal(&self.current_block().root()) {
                Ok(h) => snap_base = h,
                Err(e) => log::error!("Failed to journal state snapshot err={}", e),
            }
        }
        // Ensure the state of a recent block is also stored to disk before exiting. We're writing
        // three different states to catch different restart scenarios:
        //  - HEAD:     So we don't need to reprocess any blocks in the general case
        //  - HEAD-1:   So we don't do large reorgs if our HEAD becomes an uncle
        //  - HEAD-127: So we have a hard limit on the number of blocks reexecuted
        if !self.cache_config.trie_dirty_disabled {
            let triedb = self.state_cache.trie_db();

            for offset in [0u64, 1, TRIES_IN_MEMORY - 1] {
                let number = self.current_block().number_u64();
                if number > offset {
                    if let Some(recent) = self.get_block_by_number(number - offset) {
                        log::info!("Writing cached state to disk block={} hash={:x} root={:x}", recent.number_u64(), recent.hash(), recent.root());
                        if let Err(e) = triedb.commit(recent.root(), true, None) {
                            log::error!("Failed to commit recent state trie err={}", e);
                        }
                    }
                }
            }
            if snap_base != Hash::ZERO {
                log::info!("Writing snapshot state to disk root={:x}", snap_base);
                if let Err(e) = triedb.commit(snap_base, true, None) {
                    log::error!("Failed to commit recent state trie err={}", e);
                }
            }
            {
                let mut gc = self.triegc.lock().unwrap();
                while let Some((_, root)) = gc.pop() {
                    triedb.dereference(root);
                }
            }
            let (size, _) = triedb.size();
            if size != 0.0 {
                log::error!("Dangling trie nodes after full cleanup");
            }
        }
        // Ensure all live cached entries be saved into disk, so that we can skip cache warmup
        // when node restarts.
        if !self.cache_config.trie_clean_journal.is_empty() {
            let _ = self.state_cache.trie_db().save_cache(&self.cache_config.trie_clean_journal);
        }
        log::info!("Blockchain stopped");
    }

    /// StopInsert interrupts all insertion methods, causing them to return
    /// err_insertion_interrupted as soon as possible. Insertion is permanently disabled after
    /// calling this method.
    pub fn stop_insert(&self) {
        self.proc_interrupt.store(true, Ordering::SeqCst);
    }

    /// insertStopped returns true after StopInsert has been called.
    fn insert_stopped(&self) -> bool {
        self.proc_interrupt.load(Ordering::SeqCst)
    }

    fn proc_future_blocks(self: &Arc<Self>) {
        let mut blocks: Vec<Arc<Block>> = Vec::with_capacity(self.future_blocks.len());
        for hash in self.future_blocks.keys() {
            if let Some(block) = self.future_blocks.peek(&hash) {
                blocks.push(block);
            }
        }
        if !blocks.is_empty() {
            blocks.sort_by_key(|b| b.number_u64());
            // Insert one by one as chain insertion needs contiguous ancestry between blocks
            for i in 0..blocks.len() {
                let _ = self.insert_chain(&blocks[i..i + 1]);
            }
        }
    }

    /// truncateAncient rewinds the blockchain to the specified header and deletes all data in the
    /// ancient store that exceeds the specified header.
    fn truncate_ancient(&self, head: u64) -> Result<(), Error> {
        let frozen = self.db.ancients().map_err(|e| Error::Other(e.to_string()))?;
        // Short circuit if there is no data to truncate in ancient store.
        if frozen <= head + 1 {
            return Ok(());
        }
        // Truncate all the data in the freezer beyond the specified head
        self.db.truncate_ancients(head + 1).map_err(|e| Error::Other(e.to_string()))?;
        // Clear out any stale content from the caches
        self.hc.purge_caches();

        // Clear out any stale content from the caches
        self.body_cache.purge();
        self.body_rlp_cache.purge();
        self.receipts_cache.purge();
        self.block_cache.purge();
        self.tx_lookup_cache.purge();
        self.future_blocks.purge();

        log::info!("Rewind ancient data number={}", head);
        Ok(())
    }

    /// InsertReceiptChain attempts to complete an already existing header chain with transaction
    /// and receipt data.
    pub fn insert_receipt_chain(&self, block_chain: &[Arc<Block>], receipt_chain: &[Vec<Receipt>], ancient_limit: u64) -> (usize, Result<(), Error>) {
        // We don't require the chainMu here since we want to maximize the concurrency of header
        // insertion and receipt insertion.
        let _wg = WgGuard::new(&self.wg);

        let mut ancient_blocks: Vec<Arc<Block>> = Vec::new();
        let mut live_blocks: Vec<Arc<Block>> = Vec::new();
        let mut ancient_receipts: Vec<Vec<Receipt>> = Vec::new();
        let mut live_receipts: Vec<Vec<Receipt>> = Vec::new();

        // Do a sanity check that the provided chain is actually ordered and linked
        for i in 0..block_chain.len() {
            if i != 0 && (block_chain[i].number_u64() != block_chain[i - 1].number_u64() + 1 || block_chain[i].parent_hash() != block_chain[i - 1].hash()) {
                log::error!(
                    "Non contiguous receipt insert number={} hash={:x} parent={:x} prevnumber={} prevhash={:x}",
                    block_chain[i].number_u64(),
                    block_chain[i].hash(),
                    block_chain[i].parent_hash(),
                    block_chain[i - 1].number_u64(),
                    block_chain[i - 1].hash()
                );
                return (
                    0,
                    Err(Error::Other(format!(
                        "non contiguous insert: item {} is #{} [{}..], item {} is #{} [{}..] (parent [{}..])",
                        i - 1,
                        block_chain[i - 1].number_u64(),
                        hash_prefix(&block_chain[i - 1].hash()),
                        i,
                        block_chain[i].number_u64(),
                        hash_prefix(&block_chain[i].hash()),
                        hash_prefix(&block_chain[i].parent_hash())
                    ))),
                );
            }
            if block_chain[i].number_u64() <= ancient_limit {
                ancient_blocks.push(block_chain[i].clone());
                ancient_receipts.push(receipt_chain[i].clone());
            } else {
                live_blocks.push(block_chain[i].clone());
                live_receipts.push(receipt_chain[i].clone());
            }
        }

        let mut processed: i32 = 0;
        let mut ignored: i32 = 0;
        let start = Instant::now();
        let mut size: usize = 0;

        // updateHead updates the head fast sync block if the inserted blocks are better and
        // returns an indicator whether the inserted blocks are canonical.
        let update_head = |head: &Arc<Block>| -> bool {
            let _g = self.chainmu.write().unwrap();

            // Rewind may have occurred, skip in that case.
            if self.current_header().number.as_limbs()[0] >= head.number_u64() {
                let current_fast_block = self.current_fast_block();
                let td = self.get_td(&head.hash(), head.number_u64());
                let cur_td = self.get_td(&current_fast_block.hash(), current_fast_block.number_u64());
                if cur_td < td {
                    rawdb::write_head_fast_block_hash(&*self.db, &head.hash());
                    *self.current_fast_block.write().unwrap() = Some(head.clone());
                    return true;
                }
            }
            false
        };
        // writeAncient writes blockchain and corresponding receipt chain into ancient store.
        //
        // this function only accepts canonical chain data. All side chain will be reverted
        // eventually.
        let mut write_ancient = |block_chain: &[Arc<Block>], receipt_chain: &[Vec<Receipt>], processed: &mut i32, size: &mut usize| -> (usize, Result<(), Error>) {
            struct Rollback<'a> {
                bc: &'a BlockChain,
                previous: Option<Arc<Block>>,
            }
            impl Drop for Rollback<'_> {
                fn drop(&mut self) {
                    // If any error occurs before updating the head or we are inserting a side
                    // chain, all the data written this time wll be rolled back.
                    if let Some(prev) = &self.previous {
                        if let Err(e) = self.bc.truncate_ancient(prev.number_u64()) {
                            crate::headerchain::crit("Truncate ancient store failed", &e.to_string());
                        }
                    }
                }
            }
            let mut guard = Rollback { bc: self, previous: Some(self.current_fast_block()) };
            let batch = self.db.new_batch();
            let deleted: Vec<(u64, Hash)> = Vec::new();
            for (i, block) in block_chain.iter().enumerate() {
                // Short circuit insertion if shutting down or processing failed
                if self.insert_stopped() {
                    return (0, Err(err_insertion_interrupted()));
                }
                // Short circuit insertion if it is required(used in testing only)
                if let Some(ti) = &*self.terminate_insert.read().unwrap() {
                    if ti(&block.hash(), block.number_u64()) {
                        return (i, Err(Error::Other("insertion is terminated for testing purpose".into())));
                    }
                }
                // Short circuit if the owner header is unknown
                if !self.has_header(&block.hash(), block.number_u64()) {
                    return (i, Err(Error::Other(format!("containing header #{} [{}..] unknown", block.number_u64(), hash_prefix(&block.hash())))));
                }
                if block.number_u64() == 1 {
                    // Make sure to write the genesis into the freezer
                    if self.db.ancients().unwrap_or(0) == 0 {
                        let h = rawdb::read_canonical_hash(&*self.db, 0);
                        if let Some(b) = rawdb::read_block(&*self.db, &h, 0) {
                            let r = rawdb::read_receipts(&*self.db, &h, 0, &self.chain_config).unwrap_or_default();
                            let td = rawdb::read_td(&*self.db, &h, 0).unwrap_or_default();
                            *size += rawdb::write_ancient_block(&*self.db, &b, &r, &td);
                        }
                        log::info!("Wrote genesis to ancients");
                    }
                }
                // Flush data into ancient database.
                let td = self.get_td(&block.hash(), block.number_u64()).unwrap_or_default();
                *size += rawdb::write_ancient_block(&*self.db, block, &receipt_chain[i], &td);

                // Write tx indices if any condition is satisfied:
                // * If user requires to reserve all tx indices(txlookuplimit=0)
                // * If all ancient tx indices are required to be reserved(txlookuplimit is even higher than ancientlimit)
                // * If block number is large enough to be regarded as a recent block
                // It means blocks below the ancientLimit-txlookupLimit won't be indexed.
                //
                // But if the `TxIndexTail` is not nil, e.g. Geth is initialized with an external
                // ancient database, during the setup, blockchain will start a background routine
                // to re-indexed all indices in [ancients - txlookupLimit, ancients) range. In
                // this case, all tx indices of newly imported blocks should be generated.
                let limit = self.tx_lookup_limit.load(Ordering::SeqCst);
                if limit == 0 || ancient_limit <= limit || block.number_u64() >= ancient_limit - limit {
                    rawdb::write_tx_lookup_entries_by_block(&*batch, block);
                } else if rawdb::read_tx_index_tail(&*self.db).is_some() {
                    rawdb::write_tx_lookup_entries_by_block(&*batch, block);
                }
                *processed += 1;
            }
            // Flush all tx-lookup index data.
            *size += batch.value_size();
            if let Err(e) = batch.write() {
                return (0, Err(Error::Other(e.to_string())));
            }
            batch.reset();

            // Sync the ancient store explicitly to ensure all data has been flushed to disk.
            if let Err(e) = self.db.sync() {
                return (0, Err(Error::Other(e.to_string())));
            }
            if !update_head(&block_chain[block_chain.len() - 1]) {
                return (0, Err(Error::Other("side blocks can't be accepted as the ancient chain data".into())));
            }
            guard.previous = None; // disable rollback explicitly

            // Wipe out canonical block data.
            for (number, hash) in &deleted {
                rawdb::delete_block_without_number(&*batch, hash, *number);
                rawdb::delete_canonical_hash(&*batch, *number);
            }
            for block in block_chain {
                // Always keep genesis block in active database.
                if block.number_u64() != 0 {
                    rawdb::delete_block_without_number(&*batch, &block.hash(), block.number_u64());
                    rawdb::delete_canonical_hash(&*batch, block.number_u64());
                }
            }
            if let Err(e) = batch.write() {
                return (0, Err(Error::Other(e.to_string())));
            }
            batch.reset();

            // Wipe out side chain too.
            for (number, _) in &deleted {
                for hash in rawdb::read_all_hashes(&*self.db, *number) {
                    rawdb::delete_block(&*batch, &hash, *number);
                }
            }
            for block in block_chain {
                // Always keep genesis block in active database.
                if block.number_u64() != 0 {
                    for hash in rawdb::read_all_hashes(&*self.db, block.number_u64()) {
                        rawdb::delete_block(&*batch, &hash, block.number_u64());
                    }
                }
            }
            if let Err(e) = batch.write() {
                return (0, Err(Error::Other(e.to_string())));
            }
            (0, Ok(()))
        };
        // writeLive writes blockchain and corresponding receipt chain into active store.
        let write_live = |block_chain: &[Arc<Block>], receipt_chain: &[Vec<Receipt>], processed: &mut i32, ignored: &mut i32, size: &mut usize| -> (usize, Result<(), Error>) {
            let mut skip_presence_check = false;
            let batch = self.db.new_batch();
            for (i, block) in block_chain.iter().enumerate() {
                // Short circuit insertion if shutting down or processing failed
                if self.insert_stopped() {
                    return (0, Err(err_insertion_interrupted()));
                }
                // Short circuit if the owner header is unknown
                if !self.has_header(&block.hash(), block.number_u64()) {
                    return (i, Err(Error::Other(format!("containing header #{} [{}..] unknown", block.number_u64(), hash_prefix(&block.hash())))));
                }
                if !skip_presence_check {
                    // Ignore if the entire data is already known
                    if self.has_block(&block.hash(), block.number_u64()) {
                        *ignored += 1;
                        continue;
                    } else {
                        // If block N is not present, neither are the later blocks. This should be
                        // true, but if we are mistaken, the shortcut here will only cause
                        // overwriting of some existing data
                        skip_presence_check = true;
                    }
                }
                // Write all the data out into the database
                rawdb::write_body(&*batch, &block.hash(), block.number_u64(), &block.body());
                rawdb::write_receipts(&*batch, &block.hash(), block.number_u64(), &receipt_chain[i]);
                rawdb::write_tx_lookup_entries_by_block(&*batch, block); // Always write tx indices for live blocks, we assume they are needed

                // Write everything belongs to the blocks into the database. So that we can ensure
                // all components of body is completed(body, receipts, tx indexes)
                if batch.value_size() >= IDEAL_BATCH_SIZE {
                    if let Err(e) = batch.write() {
                        return (0, Err(Error::Other(e.to_string())));
                    }
                    *size += batch.value_size();
                    batch.reset();
                }
                *processed += 1;
            }
            // Write everything belongs to the blocks into the database. So that we can ensure all
            // components of body is completed(body, receipts, tx indexes)
            if batch.value_size() > 0 {
                *size += batch.value_size();
                if let Err(e) = batch.write() {
                    return (0, Err(Error::Other(e.to_string())));
                }
            }
            update_head(&block_chain[block_chain.len() - 1]);
            (0, Ok(()))
        };
        // Write downloaded chain data and corresponding receipt chain data
        if !ancient_blocks.is_empty() {
            let (n, r) = write_ancient(&ancient_blocks, &ancient_receipts, &mut processed, &mut size);
            if let Err(err) = r {
                if is_insertion_interrupted(&err) {
                    return (0, Ok(()));
                }
                return (n, Err(err));
            }
        }
        // Write the tx index tail (block number from where we index) before write any live blocks
        if !live_blocks.is_empty() && live_blocks[0].number_u64() == ancient_limit + 1 {
            // The tx index tail can only be one of the following two options:
            // * 0: all ancient blocks have been indexed
            // * ancient-limit: the indices of blocks before ancient-limit are ignored
            if rawdb::read_tx_index_tail(&*self.db).is_none() {
                let limit = self.tx_lookup_limit.load(Ordering::SeqCst);
                if limit == 0 || ancient_limit <= limit {
                    rawdb::write_tx_index_tail(&*self.db, 0);
                } else {
                    rawdb::write_tx_index_tail(&*self.db, ancient_limit - limit);
                }
            }
        }
        if !live_blocks.is_empty() {
            let (n, r) = write_live(&live_blocks, &live_receipts, &mut processed, &mut ignored, &mut size);
            if let Err(err) = r {
                if is_insertion_interrupted(&err) {
                    return (0, Ok(()));
                }
                return (n, Err(err));
            }
        }

        let head = &block_chain[block_chain.len() - 1];
        let mut ctx = format!(
            "count={} elapsed={} number={} hash={:x} age={} size={}",
            processed,
            PrettyDuration(start.elapsed().into()),
            head.number_u64(),
            head.hash(),
            pretty_age_string(Duration::from_secs(unix_now().saturating_sub(head.time())).into()),
            StorageSize(size as f64)
        );
        if ignored > 0 {
            ctx.push_str(&format!(" ignored={}", ignored));
        }
        log::info!("Imported new block receipts {}", ctx);

        (0, Ok(()))
    }

    /// SetTxLookupLimit is responsible for updating the txlookup limit to the original one stored
    /// in db if the new mismatches with the old one.
    pub fn set_tx_lookup_limit(&self, limit: u64) {
        self.tx_lookup_limit.store(limit, Ordering::SeqCst);
    }

    /// TxLookupLimit retrieves the txlookup limit used by blockchain to prune stale transaction
    /// indices.
    pub fn tx_lookup_limit(&self) -> u64 {
        self.tx_lookup_limit.load(Ordering::SeqCst)
    }

    /// Sets the testing hook used to terminate ancient receipt chain insertion.
    pub fn set_terminate_insert(&self, f: Option<TerminateInsert>) {
        *self.terminate_insert.write().unwrap() = f;
    }

    /// writeBlockWithoutState writes only the block and its metadata to the database, but does
    /// not write any state. This is used to construct competing side forks up to the point where
    /// they exceed the canonical total difficulty.
    fn write_block_without_state(&self, block: &Arc<Block>, td: &U256) -> Result<(), Error> {
        let _wg = WgGuard::new(&self.wg);

        let batch = self.db.new_batch();
        rawdb::write_td(&*batch, &block.hash(), block.number_u64(), td);
        rawdb::write_block(&*batch, block);
        if let Err(e) = batch.write() {
            crate::headerchain::crit("Failed to write block into disk", &e.to_string());
        }
        Ok(())
    }

    /// writeKnownBlock updates the head block flag with a known block and introduces chain reorg
    /// if necessary.
    fn write_known_block(&self, block: &Arc<Block>) -> Result<(), Error> {
        let _wg = WgGuard::new(&self.wg);

        let current = self.current_block();
        if block.parent_hash() != current.hash() {
            self.reorg(&current, block)?;
        }
        self.write_head_block(block);
        Ok(())
    }

    /// WriteBlockWithState writes the block and all associated state to the database.
    pub fn write_block_with_state(&self, block: &Arc<Block>, receipts: &[Receipt], logs: &[Log], state: &StateDb, ps_manager: &dyn PrivateStateRepository, emit_head_event: bool) -> Result<WriteStatus, Error> {
        let status = {
            let _g = self.chainmu.write().unwrap();
            self.write_block_with_state_locked(block, receipts, logs, state, ps_manager, emit_head_event, None)?
        };
        // A canonical block committed through consensus (the miner/validator path) is not flushed
        // here: like Go, its state is kept in the in-memory trie cache until the periodic /
        // shutdown commit, which avoids a full trie-to-disk commit per mined block. The
        // peer-follow/import path (`insert_chain_locked`) flushes the head state so a node that
        // only follows the chain is restartable (KNOWN-ISSUES.md issue 1).
        Ok(status)
    }

    /// QUORUM
    /// checks if the consensus engine is Rfat
    fn is_raft(&self) -> bool {
        let c = &self.chain_config;
        c.is_quorum && c.istanbul.is_none() && c.ibft.is_none() && c.qbft.is_none() && c.clique.is_none()
    }

    /// function specifically added for Raft consensus. This is called from mintNewBlock to commit
    /// public and private state using bc.chainmu lock added to avoid concurrent map errors in
    /// high stress conditions
    pub fn commit_block_with_state(&self, delete_empty_objects: bool, state: &StateDb, private_state: &StateDb) -> Result<(), Error> {
        // check if consensus is not Raft
        if !self.is_raft() {
            return Err(Error::Other("error function can be called only for Raft consensus".into()));
        }
        let _g = self.chainmu.write().unwrap();
        state.commit(delete_empty_objects).map_err(|e| Error::Other(format!("error committing public state: {}", e)))?;
        private_state.commit(delete_empty_objects).map_err(|e| Error::Other(format!("error committing private state: {}", e)))?;
        Ok(())
    }

    // END QUORUM

    /// writeBlockWithState writes the block and all associated state to the database, but is
    /// expects the chain mutex to be held.
    /// `private_receipts`: when given, the private bloom of the block is written in the same batch as
    /// the block (Go writes it with a second database write right after; the stored result is the
    /// same, the batch saves a write and cannot be torn by a crash).
    fn write_block_with_state_locked(&self, block: &Arc<Block>, receipts: &[Receipt], logs: &[Log], state: &StateDb, ps_manager: &dyn PrivateStateRepository, emit_head_event: bool, private_receipts: Option<&[Receipt]>) -> Result<WriteStatus, Error> {
        let _wg = WgGuard::new(&self.wg);

        // Calculate the total difficulty of the block
        let ptd = match self.get_td(&block.parent_hash(), block.number_u64().wrapping_sub(1)) {
            Some(t) => t,
            None => return Err(quorum_consensus::Error::UnknownAncestor.into()),
        };

        let mut current_block = self.current_block();
        let local_td = self.get_td(&current_block.hash(), current_block.number_u64()).unwrap_or_default();
        let extern_td = block.difficulty().wrapping_add(ptd);

        // Irrelevant of the canonical status, write the block itself to the database.
        //
        // Note all the components of block(td, hash->number map, header, body, receipts) should
        // be written atomically. BlockBatch is used for containing all components.
        let block_batch = self.db.new_batch();
        rawdb::write_td(&*block_batch, &block.hash(), block.number_u64(), &extern_td);
        rawdb::write_block(&*block_batch, block);
        rawdb::write_receipts(&*block_batch, &block.hash(), block.number_u64(), receipts);
        rawdb::write_preimages(&*block_batch, &state.preimages());
        if let Some(private_receipts) = private_receipts {
            // Quorum
            if let Err(e) = rawdb::write_private_block_bloom(&*block_batch, block.number_u64(), private_receipts) {
                return Err(Error::Other(e.to_string()));
            }
        }
        if let Err(e) = block_batch.write() {
            crate::headerchain::crit("Failed to write block into disk", &e.to_string());
        }
        // Commit all cached state changes into underlying memory database.
        let is_eip158 = self.chain_config.is_eip158(&block.number());
        let root = state.commit(is_eip158).map_err(Error::Other)?;

        // quorum - private state commit must come after public state commit. If the private state
        // is being cached then the private state root will reference the public state root, hence
        // the need for public state trie to have already been committed.

        // Make sure no inconsistent state is leaked during insertion
        // Quorum
        // Write private state changes to database
        ps_manager.commit_and_write(is_eip158, block).map_err(Error::Other)?;
        if let Some(v) = &*self.private_state_root_hash_validator.read().unwrap() {
            v.validate_private_state_root(&block.hash(), &block.root()).map_err(Error::Other)?;
        }
        // /Quorum

        let triedb = self.state_cache.trie_db();

        // If we're running an archive node, always flush
        if self.cache_config.trie_dirty_disabled {
            triedb.commit(root, false, None).map_err(|e| Error::Other(e.to_string()))?;
        } else {
            // Full but not archive node, do proper garbage collection
            triedb.reference(root, Hash::ZERO); // metadata reference to keep trie alive
            let mut triegc = self.triegc.lock().unwrap();
            triegc.push((-(block.number_u64() as i64), root));

            let current = block.number_u64();
            if current > TRIES_IN_MEMORY {
                // If we exceeded our memory allowance, flush matured singleton nodes to disk
                let (nodes, imgs) = triedb.size();
                let limit = self.cache_config.trie_dirty_limit as f64 * 1024.0 * 1024.0;
                if nodes > limit || imgs > 4.0 * 1024.0 * 1024.0 {
                    let _ = triedb.cap(limit - IDEAL_BATCH_SIZE as f64);
                }
                // Find the next state trie we need to commit
                let chosen = current - TRIES_IN_MEMORY;

                // If we exceeded out time allowance, flush an entire trie to disk
                let mut gcproc = self.gcproc.lock().unwrap();
                if *gcproc > self.cache_config.trie_time_limit {
                    // If the header is missing (canonical chain behind), we're reorging a low
                    // diff sidechain. Suspend committing until this operation is completed.
                    match self.get_header_by_number(chosen) {
                        None => log::warn!("Reorg in progress, trie commit postponed number={}", chosen),
                        Some(header) => {
                            // If we're exceeding limits but haven't reached a large enough memory
                            // gap, warn the user that the system is becoming unstable.
                            let last_write = LAST_WRITE.load(Ordering::SeqCst);
                            if chosen < last_write + TRIES_IN_MEMORY && *gcproc >= 2 * self.cache_config.trie_time_limit {
                                log::info!(
                                    "State in memory for too long, committing time={:?} allowance={:?} optimum={}",
                                    *gcproc,
                                    self.cache_config.trie_time_limit,
                                    (chosen as f64 - last_write as f64) / TRIES_IN_MEMORY as f64
                                );
                            }
                            // Flush an entire trie and restart the counters
                            let _ = triedb.commit(header.root, true, None);
                            LAST_WRITE.store(chosen, Ordering::SeqCst);
                            *gcproc = Duration::ZERO;
                        }
                    }
                }
                // Garbage collect anything below our required write retention
                while let Some((number, root)) = triegc.pop() {
                    if (-number) as u64 > chosen {
                        triegc.push((number, root));
                        break;
                    }
                    triedb.dereference(root);
                }
            }
        }
        // If the total difficulty is higher than our known, add it to the canonical chain Second
        // clause in the if statement reduces the vulnerability to selfish mining. Please refer to
        // http://www.cs.cornell.edu/~ie53/publications/btcProcFC.pdf
        let mut reorg = extern_td > local_td;
        current_block = self.current_block();
        if !reorg && extern_td == local_td {
            // Split same-difficulty blocks by number, then preferentially select the block
            // generated by the local miner as the canonical block.
            if block.number_u64() < current_block.number_u64() {
                reorg = true;
            } else if block.number_u64() == current_block.number_u64() {
                let (mut current_preserve, mut block_preserve) = (false, false);
                if let Some(sp) = &self.should_preserve {
                    current_preserve = sp(&current_block);
                    block_preserve = sp(block);
                }
                reorg = !current_preserve && (block_preserve || self.rand.float64() < 0.5);
            }
        }
        let status;
        if reorg {
            // Reorganise the chain if the parent is not the head block
            if block.parent_hash() != current_block.hash() {
                self.reorg(&current_block, block)?;
            }
            status = WriteStatus::CanonStatTy;
        } else {
            status = WriteStatus::SideStatTy;
        }
        // Set new head.
        if status == WriteStatus::CanonStatTy {
            self.write_head_block(block);
        }
        self.future_blocks.remove(&block.hash());

        if status == WriteStatus::CanonStatTy {
            self.chain_feed.send(ChainEvent { block: block.clone(), hash: block.hash(), logs: logs.to_vec() });
            if !logs.is_empty() {
                self.logs_feed.send(logs.to_vec());
            }
            // In theory we should fire a ChainHeadEvent when we inject a canonical block, but
            // sometimes we can insert a batch of canonicial blocks. Avoid firing too much
            // ChainHeadEvents, we will fire an accumulated ChainHeadEvent and disable fire event
            // here.
            if emit_head_event {
                self.chain_head_feed.send(ChainHeadEvent { block: block.clone() });
            }
        } else {
            self.chain_side_feed.send(ChainSideEvent { block: block.clone() });
        }
        Ok(status)
    }

    /// addFutureBlock checks if the block is within the max allowed window to get accepted for
    /// future processing, and returns an error if the block is too far ahead and was not added.
    fn add_future_block(&self, block: &Arc<Block>) -> Result<(), Error> {
        let max = unix_now() + MAX_TIME_FUTURE_BLOCKS;
        if block.time() > max {
            return Err(Error::Other(format!("future block timestamp {} > allowed {}", block.time(), max)));
        }
        self.future_blocks.add(block.hash(), block.clone());
        Ok(())
    }

    /// InsertChain attempts to insert the given batch of blocks in to the canonical chain or,
    /// otherwise, create a fork. If an error is returned it will return the index number of the
    /// failing block as well an error describing what went wrong.
    ///
    /// After insertion is done, all accumulated events will be fired.
    pub fn insert_chain(self: &Arc<Self>, chain: &[Arc<Block>]) -> (usize, Result<(), Error>) {
        // Sanity check that we have something meaningful to import
        if chain.is_empty() {
            return (0, Ok(()));
        }

        self.block_proc_feed.send(true);
        struct Done<'a>(&'a Feed<bool>);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.send(false);
            }
        }
        let _done = Done(&self.block_proc_feed);

        // Remove already known canon-blocks
        // Do a sanity check that the provided chain is actually ordered and linked
        for i in 1..chain.len() {
            let block = &chain[i];
            let prev = &chain[i - 1];
            if block.number_u64() != prev.number_u64() + 1 || block.parent_hash() != prev.hash() {
                // Chain broke ancestry, log a message (programming error) and skip insertion
                log::error!("Non contiguous block insert number={} hash={:x} parent={:x} prevnumber={} prevhash={:x}", block.number_u64(), block.hash(), block.parent_hash(), prev.number_u64(), prev.hash());

                return (
                    0,
                    Err(Error::Other(format!(
                        "non contiguous insert: item {} is #{} [{}..], item {} is #{} [{}..] (parent [{}..])",
                        i - 1,
                        prev.number_u64(),
                        hash_prefix(&prev.hash()),
                        i,
                        block.number_u64(),
                        hash_prefix(&block.hash()),
                        hash_prefix(&block.parent_hash())
                    ))),
                );
            }
        }
        // Pre-checks passed, start the full block imports
        let _wg = WgGuard::new(&self.wg);
        let _g = self.chainmu.write().unwrap();
        self.insert_chain_locked(chain, true)
    }

    /// InsertChainWithoutSealVerification works exactly the same except for seal verification,
    /// seal verification is omitted
    pub fn insert_chain_without_seal_verification(self: &Arc<Self>, block: &Arc<Block>) -> (usize, Result<(), Error>) {
        self.block_proc_feed.send(true);
        struct Done<'a>(&'a Feed<bool>);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.send(false);
            }
        }
        let _done = Done(&self.block_proc_feed);

        // Pre-checks passed, start the full block imports
        let _wg = WgGuard::new(&self.wg);
        let _g = self.chainmu.write().unwrap();
        self.insert_chain_locked(std::slice::from_ref(block), false)
    }

    /// insertChain is the internal implementation of InsertChain, which assumes that 1) chains
    /// are contiguous, and 2) The chain mutex is held.
    ///
    /// This method is split out so that import batches that require re-injecting historical
    /// blocks can do so without releasing the lock, which could lead to racey behaviour. If a
    /// sidechain import is in progress, and the historic state is imported, but then new
    /// canon-head is added before the actual sidechain completes, then the historic state could
    /// be pruned again
    fn insert_chain_locked(self: &Arc<Self>, chain: &[Arc<Block>], verify_seals: bool) -> (usize, Result<(), Error>) {
        // If the chain is terminating, don't even bother starting up
        if self.proc_interrupt.load(Ordering::SeqCst) {
            log::debug!("Premature abort during blocks processing");
            // QUORUM
            if self.is_raft() {
                // Only returns an error for raft mode
                return (0, Err(Error::AbortBlocksProcessing));
            }
            return (0, Ok(()));
        }
        // Start a parallel signature recovery (signer will fluke on fork transition, minimal perf loss)
        tx_cacher::recover_from_blocks(make_signer(&self.chain_config, &chain[0].number()), chain);

        let mut stats = InsertStats::new();
        let last_canon: RefCell<Option<Arc<Block>>> = RefCell::new(None);

        // Fire a single chain head event if we've progressed the chain (the Go `defer`)
        struct HeadEvent<'a> {
            bc: &'a BlockChain,
            last_canon: &'a RefCell<Option<Arc<Block>>>,
        }
        impl Drop for HeadEvent<'_> {
            fn drop(&mut self) {
                if let Some(lc) = &*self.last_canon.borrow() {
                    if self.bc.current_block().hash() == lc.hash() {
                        self.bc.chain_head_feed.send(ChainHeadEvent { block: lc.clone() });
                    }
                }
            }
        }
        let _head_event = HeadEvent { bc: self, last_canon: &last_canon };

        // Start the parallel header verifier
        let headers: Vec<Arc<Header>> = chain.iter().map(|b| Arc::new(b.header())).collect();
        let seals: Vec<bool> = vec![verify_seals; chain.len()];

        let chain_reader: Arc<dyn ChainHeaderReader> = self.clone();
        let (abort, results) = self.engine.verify_headers(chain_reader, headers, seals);
        struct Abort(Signal);
        impl Drop for Abort {
            fn drop(&mut self) {
                self.0.close();
            }
        }
        let _abort = Abort(abort);

        // Peek the error for the first block to decide the directing import logic
        let mut it = InsertIterator::new(chain, results, self.validator.clone());

        let (mut block, mut err) = it.next();

        // Left-trim all the known blocks
        if matches!(err, Some(Error::KnownBlock)) {
            // First block (and state) is known
            //   1. We did a roll-back, and should now do a re-import
            //   2. The block is stored as a sidechain, and is lying about it's stateroot, and passes a stateroot
            // 	    from the canonical chain, which has not been verified.
            // Skip all known blocks that are behind us
            let current = self.current_block();
            let local_td = self.get_td(&current.hash(), current.number_u64()).unwrap_or_default();
            let mut extern_td = self.get_td(&block.as_ref().unwrap().parent_hash(), block.as_ref().unwrap().number_u64() - 1).unwrap_or_default(); // The first block can't be nil
            while block.is_some() && matches!(err, Some(Error::KnownBlock)) {
                let b = block.as_ref().unwrap();
                extern_td = extern_td.wrapping_add(b.difficulty());
                if local_td < extern_td {
                    break;
                }
                log::debug!("Ignoring already known block number={} hash={:x}", b.number_u64(), b.hash());
                stats.ignored += 1;

                let r = it.next();
                block = r.0;
                err = r.1;
            }
            // The remaining blocks are still known blocks, the only scenario here is: During the
            // fast sync, the pivot point is already submitted but rollback happens. Then node
            // resets the head full block to a lower height via `rollback` and leaves a few known
            // blocks in the database.
            //
            // When node runs a fast sync again, it can re-import a batch of known blocks via
            // `insertChain` while a part of them have higher total difficulty than current head
            // full block(new pivot point).
            while block.is_some() && matches!(err, Some(Error::KnownBlock)) {
                let b = block.as_ref().unwrap();
                log::debug!("Writing previously known block number={} hash={:x}", b.number_u64(), b.hash());
                if let Err(e) = self.write_known_block(b) {
                    return (it.index(), Err(e));
                }
                *last_canon.borrow_mut() = Some(b.clone());

                let r = it.next();
                block = r.0;
                err = r.1;
            }
            // Falls through to the block import
        }
        let is_err = |e: &Option<Error>, target: quorum_consensus::Error| e.as_ref().map_or(false, |e| e.is(&Error::Consensus(target)));
        // First block is pruned, insert as sidechain and reorg only if TD grows enough
        if is_err(&err, quorum_consensus::Error::PrunedAncestor) {
            let b = block.as_ref().unwrap();
            log::debug!("Pruned ancestor, inserting as sidechain number={} hash={:x}", b.number_u64(), b.hash());
            return self.insert_side_chain(b.clone(), &mut it);
        }
        // First block is future, shove it (and all children) to the future queue (unknown ancestor)
        else if is_err(&err, quorum_consensus::Error::FutureBlock) || (is_err(&err, quorum_consensus::Error::UnknownAncestor) && self.future_blocks.contains(&it.first().parent_hash())) {
            while block.is_some() && (it.index() == 0 || is_err(&err, quorum_consensus::Error::UnknownAncestor)) {
                let b = block.as_ref().unwrap();
                log::debug!("Future block, postponing import number={} hash={:x}", b.number_u64(), b.hash());
                if let Err(e) = self.add_future_block(b) {
                    return (it.index(), Err(e));
                }
                let r = it.next();
                block = r.0;
                err = r.1;
            }
            stats.queued += it.processed();
            stats.ignored += it.remaining();

            // If there are any still remaining, mark as ignored
            return (it.index(), err.map_or(Ok(()), Err));
        }
        // Some other error occurred, abort
        else if let Some(e) = &err {
            self.future_blocks.remove(&block.as_ref().unwrap().hash());
            stats.ignored += it.chain.len();
            self.report_block(block.as_ref().unwrap(), None, e);
            return (it.index(), Err(e.clone()));
        }
        // No validation errors for the first block (or chain prefix skipped)

        loop {
            let cur = match &block {
                Some(b) if err.is_none() || matches!(err, Some(Error::KnownBlock)) => b.clone(),
                _ => break,
            };
            // If the chain is terminating, stop processing blocks
            if self.insert_stopped() {
                log::debug!("Abort during block processing");
                // QUORUM
                if self.is_raft() {
                    // Only returns an error for raft mode
                    return (it.index(), Err(Error::AbortBlocksProcessing));
                }
                // END QUORUM
                break;
            }
            // If the header is a banned one, straight out abort
            if is_bad_hash(&cur.hash()) {
                self.report_block(&cur, None, &Error::BlacklistedHash);
                return (it.index(), Err(Error::BlacklistedHash));
            }
            // If the block is known (in the middle of the chain), it's a special case for Clique
            // blocks where they can share state among each other, so importing an older block
            // might complete the state of the subsequent one. In this case, just skip the block
            // (we already validated it once fully (and crashed), since its header and body was
            // already in the database).
            if matches!(err, Some(Error::KnownBlock)) {
                if self.chain_config.clique.is_none() {
                    log::warn!("Inserted known block number={} hash={:x} uncles={} txs={} gas={} root={:x}", cur.number_u64(), cur.hash(), cur.uncles().len(), cur.transactions().len(), cur.gas_used(), cur.root());
                } else {
                    log::debug!("Inserted known block number={} hash={:x} uncles={} txs={} gas={} root={:x}", cur.number_u64(), cur.hash(), cur.uncles().len(), cur.transactions().len(), cur.gas_used(), cur.root());
                }

                // Special case. Commit the empty receipt slice if we meet the known block in the
                // middle. It can only happen in the clique chain. Whenever we insert blocks via
                // `insertSideChain`, we only commit `td`, `header` and `body` if it's
                // non-existent. Since we don't have receipts without reexecution, so nothing to
                // commit. But if the sidechain will be adpoted as the canonical chain eventually,
                // it needs to be reexecuted for missing state, but if it's this special case
                // here(skip reexecution) we will lose the empty receipt entry.
                if cur.transactions().is_empty() {
                    rawdb::write_receipts(&*self.db, &cur.hash(), cur.number_u64(), &[]);
                } else {
                    log::error!("Please file an issue, skip known block execution without receipt hash={:x} number={}", cur.hash(), cur.number_u64());
                }
                if let Err(e) = self.write_known_block(&cur) {
                    return (it.index(), Err(e));
                }
                stats.processed += 1;

                // We can assume that logs are empty here, since the only way for consecutive
                // Clique blocks to have the same state is if there are no transactions.
                *last_canon.borrow_mut() = Some(cur.clone());
                let r = it.next();
                block = r.0;
                err = r.1;
                continue;
            }
            // Retrieve the parent block and it's state to execute on top
            let start = Instant::now();

            let parent: Arc<Header> = match it.previous() {
                Some(p) => p,
                None => match self.get_header(&cur.parent_hash(), cur.number_u64().wrapping_sub(1)) {
                    Some(p) => p,
                    None => return (it.index(), Err(Error::Other("missing parent header".into()))),
                },
            };
            let statedb = match StateDb::new_with_snaps(parent.root, self.state_cache.clone(), self.snaps()) {
                Ok(s) => Rc::new(s),
                Err(e) => return (it.index(), Err(Error::Other(e))),
            };
            // Quorum
            let private_state_repo: Rc<dyn PrivateStateRepository> = match self.private_state_manager().state_repository(&parent.root) {
                Ok(r) => Rc::from(r),
                Err(e) => return (it.index(), Err(Error::Other(e))),
            };
            // End Quorum

            // If we have a followup block, run that against the current state to pre-cache
            // transactions and probabilistically some of the account/storage trie nodes.
            let followup_interrupt = Arc::new(AtomicU32::new(0));
            if !self.cache_config.trie_clean_no_prefetch {
                let (followup, ferr) = it.peek();
                if let (Some(followup), None) = (followup, ferr) {
                    // Quorum
                    // Go prefetches to hide disk latency at the price of CPU (the follow-up block is
                    // executed twice). Here it is only started when it can pay off: the follow-up has
                    // transactions to execute and the previous block took long enough to process
                    // (PREFETCH_MIN_PROCESS) that state loading dominated it. A chain whose state is in
                    // memory processes blocks in well under that, and the prefetch would only
                    // duplicate the work of the main path.
                    if !followup.transactions().is_empty() && self.last_proc_micros.load(Ordering::Relaxed) >= PREFETCH_MIN_PROCESS.as_micros() as u64 {
                        self.start_prefetch(followup, parent.root, followup_interrupt.clone());
                    }
                    // End Quorum
                }
            }
            // Process block using the parent state as reference point
            let substart = std::time::Instant::now();
            let result = self.processor.process(&cur, &statedb, &private_state_repo, self.vm_config.clone());
            let (receipts, private_receipts, logs, used_gas) = match result {
                Ok(r) => r,
                Err(e) => {
                    self.report_block(&cur, None, &e);
                    followup_interrupt.store(1, Ordering::SeqCst);
                    return (it.index(), Err(e));
                }
            };
            // Update the metrics touched during block processing. The state database keeps no
            // per-phase durations (Go fills them only with --metrics.expensive and updates the
            // timers with zero otherwise, which is what is exported here)
            let cm = crate::metrics::chain();
            let zero = std::time::Duration::ZERO;
            cm.account_read.update(zero);
            cm.storage_read.update(zero);
            cm.account_update.update(zero);
            cm.storage_update.update(zero);
            cm.snapshot_account_read.update(zero);
            cm.snapshot_storage_read.update(zero);
            cm.block_execution.update(substart.elapsed());

            // Validate the state using the default validator
            let substart = std::time::Instant::now();
            if let Err(e) = self.validator.validate_state(&cur, &statedb, &receipts, used_gas) {
                self.report_block(&cur, Some(&receipts), &e);
                followup_interrupt.store(1, Ordering::SeqCst);
                return (it.index(), Err(e));
            }

            let all_receipts = private_state_repo.merge_receipts(&receipts, &private_receipts);
            let proctime = start.elapsed();
            self.last_proc_micros.store(proctime.as_micros() as u64, Ordering::Relaxed);

            // Update the metrics touched during block validation
            cm.account_hash.update(zero);
            cm.storage_hash.update(zero);
            cm.block_validation.update(substart.elapsed());

            // Write the block to the chain and get the status.
            let substart = std::time::Instant::now();
            let status = self.write_block_with_state_locked(&cur, &all_receipts, &logs, &statedb, &*private_state_repo, false, Some(&private_receipts));
            followup_interrupt.store(1, Ordering::SeqCst);
            let status = match status {
                Ok(s) => s,
                Err(e) => return (it.index(), Err(e)),
            };
            // Update the metrics touched during block commit
            cm.account_commit.update(zero);
            cm.storage_commit.update(zero);
            cm.snapshot_commit.update(zero);
            cm.block_write.update(substart.elapsed());
            cm.block_insert.update_since(start);

            // (the private bloom of the block went into the batch of write_block_with_state_locked)

            match status {
                WriteStatus::CanonStatTy => {
                    log::debug!(
                        "Inserted new block number={} hash={:x} uncles={} txs={} gas={} elapsed={} root={:x}",
                        cur.number_u64(),
                        cur.hash(),
                        cur.uncles().len(),
                        cur.transactions().len(),
                        cur.gas_used(),
                        PrettyDuration(start.elapsed().into()),
                        cur.root()
                    );

                    *last_canon.borrow_mut() = Some(cur.clone());

                    // Only count canonical blocks for GC processing time
                    *self.gcproc.lock().unwrap() += proctime;
                }
                WriteStatus::SideStatTy => {
                    log::debug!(
                        "Inserted forked block number={} hash={:x} diff={} elapsed={} txs={} gas={} uncles={} root={:x}",
                        cur.number_u64(),
                        cur.hash(),
                        cur.difficulty(),
                        PrettyDuration(start.elapsed().into()),
                        cur.transactions().len(),
                        cur.gas_used(),
                        cur.uncles().len(),
                        cur.root()
                    );
                }
                _ => {
                    // This in theory is impossible, but lets be nice to our future selves and
                    // leave a log, instead of trying to track down blocks imports that don't emit
                    // logs.
                    log::warn!("Inserted block with unknown status number={} hash={:x}", cur.number_u64(), cur.hash());
                }
            }
            stats.processed += 1;
            stats.used_gas += used_gas;

            let (dirty, _) = self.state_cache.trie_db().size();
            stats.report(chain, it.index(), dirty);

            let r = it.next();
            block = r.0;
            err = r.1;
        }
        // Any blocks remaining here? The only ones we care about are the future ones
        if block.is_some() && is_err(&err, quorum_consensus::Error::FutureBlock) {
            if let Err(e) = self.add_future_block(block.as_ref().unwrap()) {
                return (it.index(), Err(e));
            }
            let r = it.next();
            block = r.0;
            err = r.1;

            while block.is_some() && is_err(&err, quorum_consensus::Error::UnknownAncestor) {
                if let Err(e) = self.add_future_block(block.as_ref().unwrap()) {
                    return (it.index(), Err(e));
                }
                stats.queued += 1;
                let r = it.next();
                block = r.0;
                err = r.1;
            }
        }
        stats.ignored += it.remaining();

        // Make the new head restartable: the head markers written above may only have moved with
        // the head state still in the in-memory trie cache. Flush the head state to disk at the
        // end of the import so a restart loads the persisted head instead of rewinding to the last
        // flushed state and re-importing the chain.
        if let Some(lc) = &*last_canon.borrow() {
            if lc.hash() == self.current_block().hash() {
                self.flush_head_state();
            }
        }

        (it.index(), err.map_or(Ok(()), Err))
    }

    /// The body of Go's follow-up prefetch goroutine.
    /// Hands the follow-up block to the prefetch worker (one long-lived thread, started on first
    /// use; it holds the chain weakly and ends when the chain is dropped).
    fn start_prefetch(self: &Arc<Self>, followup: Arc<Block>, root: Hash, interrupt: Arc<AtomicU32>) {
        let mut guard = self.prefetch_tx.lock().unwrap();
        if guard.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<PrefetchJob>();
            let weak = Arc::downgrade(self);
            let spawned = std::thread::Builder::new().name("block-prefetch".into()).spawn(move || {
                while let Ok(job) = rx.recv() {
                    // a job whose block was processed before the worker got to it is already interrupted
                    if job.interrupt.load(Ordering::SeqCst) == 1 {
                        continue;
                    }
                    match weak.upgrade() {
                        Some(bc) => bc.prefetch_followup(&job.followup, job.root, &job.interrupt),
                        None => return,
                    }
                }
            });
            match spawned {
                Ok(_) => *guard = Some(tx),
                Err(e) => {
                    log::warn!("Unable to start the block prefetcher err={}", e);
                    return;
                }
            }
        }
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(PrefetchJob { followup, root, interrupt });
        }
    }

    fn prefetch_followup(self: &Arc<Self>, followup: &Arc<Block>, parent_root: Hash, interrupt: &Arc<AtomicU32>) {
        let throwaway = match StateDb::new_with_snaps(parent_root, self.state_cache.clone(), self.snaps()) {
            Ok(s) => Rc::new(s),
            Err(_) => return,
        };
        // Quorum
        match self.private_state_manager().state_repository(&parent_root) {
            Ok(repo) => {
                let throwaway_repo: Rc<dyn PrivateStateRepository> = Rc::from(repo.copy());
                self.prefetcher.prefetch(followup, &throwaway, &throwaway_repo, self.vm_config.clone(), interrupt);
            }
            Err(e) => log::warn!("Unable to load the private state repository for pre-fetching stateRepoErr={}", e),
        }
        // End Quorum
    }

    /// insertSideChain is called when an import batch hits upon a pruned ancestor error, which
    /// happens when a sidechain with a sufficiently old fork-block is found.
    ///
    /// The method writes all (header-and-body-valid) blocks to disk, then tries to switch over to
    /// the new chain if the TD exceeded the current chain.
    fn insert_side_chain(self: &Arc<Self>, block: Arc<Block>, it: &mut InsertIterator<'_>) -> (usize, Result<(), Error>) {
        let mut extern_td: Option<U256> = None;
        let current = self.current_block();

        // The first sidechain block error is already verified to be ErrPrunedAncestor. Since we
        // don't import them here, we expect ErrUnknownAncestor for the remaining ones. Any other
        // errors means that the block is invalid, and should not be written to disk.
        let mut err: Option<Error> = Some(quorum_consensus::Error::PrunedAncestor.into());
        let mut block = Some(block);
        let pruned = Error::Consensus(quorum_consensus::Error::PrunedAncestor);
        while block.is_some() && err.as_ref().map_or(false, |e| e.is(&pruned)) {
            let b = block.clone().unwrap();
            // Check the canonical state root for that number
            let number = b.number_u64();
            let mut skip = false;
            if current.number_u64() >= number {
                let canonical = self.get_block_by_number(number);
                if let Some(c) = &canonical {
                    if c.hash() == b.hash() {
                        // Not a sidechain block, this is a re-import of a canon block which has it's state pruned

                        // Collect the TD of the block. Since we know it's a canon one, we can get
                        // it directly, and not (like further below) use the parent and then add
                        // the block on top
                        extern_td = self.get_td(&b.hash(), b.number_u64());
                        skip = true;
                    } else if c.root() == b.root() {
                        // This is most likely a shadow-state attack. When a fork is imported into
                        // the database, and it eventually reaches a block height which is not
                        // pruned, we just found that the state already exist! This means that the
                        // sidechain block refers to a state which already exists in our canon
                        // chain.
                        //
                        // If left unchecked, we would now proceed importing the blocks, without
                        // actually having verified the state of the previous blocks.
                        log::warn!("Sidechain ghost-state attack detected number={} sideroot={:x} canonroot={:x}", b.number_u64(), b.root(), c.root());

                        // If someone legitimately side-mines blocks, they would still be imported
                        // as usual. However, we cannot risk writing unverified blocks to disk when
                        // they obviously target the pruning mechanism.
                        return (it.index(), Err(Error::Other("sidechain ghost-state attack".into())));
                    }
                }
            }
            if !skip {
                if extern_td.is_none() {
                    extern_td = self.get_td(&b.parent_hash(), b.number_u64().wrapping_sub(1));
                }
                let td = extern_td.unwrap_or_default().wrapping_add(b.difficulty());
                extern_td = Some(td);

                if !self.has_block(&b.hash(), b.number_u64()) {
                    let start = Instant::now();
                    if let Err(e) = self.write_block_without_state(&b, &td) {
                        return (it.index(), Err(e));
                    }
                    log::debug!(
                        "Injected sidechain block number={} hash={:x} diff={} elapsed={} txs={} gas={} uncles={} root={:x}",
                        b.number_u64(),
                        b.hash(),
                        b.difficulty(),
                        PrettyDuration(start.elapsed().into()),
                        b.transactions().len(),
                        b.gas_used(),
                        b.uncles().len(),
                        b.root()
                    );
                }
            }
            let r = it.next();
            block = r.0;
            err = r.1;
        }
        // At this point, we've written all sidechain blocks to database. Loop ended either on
        // some other error or all were processed. If there was some other error, we can ignore
        // the rest of those blocks.
        //
        // If the externTd was larger than our local TD, we now need to reimport the previous
        // blocks to regenerate the required state
        let local_td = self.get_td(&current.hash(), current.number_u64()).unwrap_or_default();
        let extern_td = extern_td.unwrap_or_default();
        if local_td > extern_td {
            log::info!(
                "Sidechain written to disk start={} end={} sidetd={} localtd={}",
                it.first().number_u64(),
                it.previous().map(|p| p.number.as_limbs()[0]).unwrap_or(0),
                extern_td,
                local_td
            );
            return (it.index(), err.map_or(Ok(()), Err));
        }
        // Gather all the sidechain hashes (full blocks may be memory heavy)
        let mut hashes: Vec<Hash> = Vec::new();
        let mut numbers: Vec<u64> = Vec::new();
        let mut parent = it.previous();
        while let Some(p) = &parent {
            if self.has_state(&p.root) {
                break;
            }
            hashes.push(p.hash());
            numbers.push(p.number.as_limbs()[0]);

            parent = self.get_header(&p.parent_hash, p.number.as_limbs()[0].wrapping_sub(1));
        }
        if parent.is_none() {
            return (it.index(), Err(Error::Other("missing parent".into())));
        }
        // Import all the pruned blocks to make the state available
        let mut blocks: Vec<Arc<Block>> = Vec::new();
        let mut memory: f64 = 0.0;
        for i in (0..hashes.len()).rev() {
            // Append the next block to our batch
            let block = match self.get_block(&hashes[i], numbers[i]) {
                Some(b) => b,
                None => return (0, Err(Error::Other("missing block".into()))),
            };

            memory += block.size();
            blocks.push(block.clone());

            // If memory use grew too large, import and continue. Sadly we need to discard all
            // raised events and logs from notifications since we're too heavy on the memory here.
            if blocks.len() >= 2048 || memory > 64.0 * 1024.0 * 1024.0 {
                log::info!("Importing heavy sidechain segment blocks={} start={} end={}", blocks.len(), blocks[0].number_u64(), block.number_u64());
                let (_, r) = self.insert_chain_locked(&blocks, false);
                if let Err(e) = r {
                    return (0, Err(e));
                }
                blocks.clear();
                memory = 0.0;

                // If the chain is terminating, stop processing blocks
                if self.insert_stopped() {
                    log::debug!("Abort during blocks processing");
                    return (0, Ok(()));
                }
            }
        }
        if !blocks.is_empty() {
            log::info!("Importing sidechain segment start={} end={}", blocks[0].number_u64(), blocks[blocks.len() - 1].number_u64());
            return self.insert_chain_locked(&blocks, false);
        }
        (0, Ok(()))
    }

    /// reorg takes two blocks, an old chain and a new chain and will reconstruct the blocks and
    /// inserts them to be part of the new canonical chain and accumulates potential missing
    /// transactions and post an event about them.
    fn reorg(&self, old_block: &Arc<Block>, new_block: &Arc<Block>) -> Result<(), Error> {
        let mut new_chain: Vec<Arc<Block>> = Vec::new();
        let mut old_chain: Vec<Arc<Block>> = Vec::new();

        let mut deleted_txs: Vec<Arc<quorum_types::Transaction>> = Vec::new();
        let mut added_txs: Vec<Arc<quorum_types::Transaction>> = Vec::new();

        let mut deleted_logs: Vec<Vec<Log>> = Vec::new();
        let mut rebirth_logs: Vec<Vec<Log>> = Vec::new();

        // collectLogs collects the logs that were generated or removed during the processing of
        // the block that corresponds with the given hash. These logs are later announced as
        // deleted or reborn
        let collect_logs = |hash: &Hash, removed: bool, deleted_logs: &mut Vec<Vec<Log>>, rebirth_logs: &mut Vec<Vec<Log>>| {
            let number = match self.hc.get_block_number(hash) {
                Some(n) => n,
                None => return,
            };
            let receipts = rawdb::read_receipts(&*self.db, hash, number, &self.chain_config).unwrap_or_default();

            let mut logs: Vec<Log> = Vec::new();
            for receipt in &receipts {
                for log in &receipt.logs {
                    let mut l = log.clone();
                    if removed {
                        l.removed = true;
                    }
                    logs.push(l);
                }
            }
            if !logs.is_empty() {
                if removed {
                    deleted_logs.push(logs);
                } else {
                    rebirth_logs.push(logs);
                }
            }
        };
        // mergeLogs returns a merged log slice with specified sort order.
        let merge_logs = |logs: &[Vec<Log>], reverse: bool| -> Vec<Log> {
            let mut ret = Vec::new();
            if reverse {
                for l in logs.iter().rev() {
                    ret.extend(l.iter().cloned());
                }
            } else {
                for l in logs {
                    ret.extend(l.iter().cloned());
                }
            }
            ret
        };

        let mut old_block: Option<Arc<Block>> = Some(old_block.clone());
        let mut new_block: Option<Arc<Block>> = Some(new_block.clone());

        // Reduce the longer chain to the same number as the shorter one
        if old_block.as_ref().unwrap().number_u64() > new_block.as_ref().unwrap().number_u64() {
            // Old chain is longer, gather all transactions and logs as deleted ones
            while let Some(ob) = old_block.clone() {
                if ob.number_u64() == new_block.as_ref().unwrap().number_u64() {
                    break;
                }
                old_chain.push(ob.clone());
                deleted_txs.extend(ob.transactions().iter().cloned());
                collect_logs(&ob.hash(), true, &mut deleted_logs, &mut rebirth_logs);
                old_block = self.get_block(&ob.parent_hash(), ob.number_u64().wrapping_sub(1));
            }
        } else {
            // New chain is longer, stash all blocks away for subsequent insertion
            while let Some(nb) = new_block.clone() {
                if nb.number_u64() == old_block.as_ref().unwrap().number_u64() {
                    break;
                }
                new_chain.push(nb.clone());
                new_block = self.get_block(&nb.parent_hash(), nb.number_u64().wrapping_sub(1));
            }
        }
        let mut old_block = old_block.ok_or_else(|| Error::Other("invalid old chain".into()))?;
        let mut new_block = new_block.ok_or_else(|| Error::Other("invalid new chain".into()))?;
        // Both sides of the reorg are at the same number, reduce both until the common ancestor
        // is found
        let common_block;
        loop {
            // If the common ancestor was found, bail out
            if old_block.hash() == new_block.hash() {
                common_block = old_block.clone();
                break;
            }
            // Remove an old block as well as stash away a new block
            old_chain.push(old_block.clone());
            deleted_txs.extend(old_block.transactions().iter().cloned());
            collect_logs(&old_block.hash(), true, &mut deleted_logs, &mut rebirth_logs);

            new_chain.push(new_block.clone());

            // Step back with both chains
            old_block = self.get_block(&old_block.parent_hash(), old_block.number_u64().wrapping_sub(1)).ok_or_else(|| Error::Other("invalid old chain".into()))?;
            new_block = self.get_block(&new_block.parent_hash(), new_block.number_u64().wrapping_sub(1)).ok_or_else(|| Error::Other("invalid new chain".into()))?;
        }
        // Ensure the user sees large reorgs
        if !old_chain.is_empty() && !new_chain.is_empty() {
            let msg = if old_chain.len() > 63 { "Large chain reorg detected" } else { "Chain reorg detected" };
            let line = format!(
                "{} number={} hash={:x} drop={} dropfrom={:x} add={} addfrom={:x}",
                msg,
                common_block.number_u64(),
                common_block.hash(),
                old_chain.len(),
                old_chain[0].hash(),
                new_chain.len(),
                new_chain[0].hash()
            );
            if old_chain.len() > 63 {
                log::warn!("{}", line);
            } else {
                log::info!("{}", line);
            }
            let cm = crate::metrics::chain();
            cm.block_reorg_add.mark(new_chain.len() as i64);
            cm.block_reorg_drop.mark(old_chain.len() as i64);
            cm.block_reorg.mark(1);
        } else {
            log::error!("Impossible reorg, please file an issue oldnum={} oldhash={:x} newnum={} newhash={:x}", old_block.number_u64(), old_block.hash(), new_block.number_u64(), new_block.hash());
        }
        // Insert the new chain(except the head block(reverse order)), taking care of the proper
        // incremental order.
        for i in (1..new_chain.len()).rev() {
            // Insert the block in the canonical way, re-writing history
            self.write_head_block(&new_chain[i]);

            // Collect reborn logs due to chain reorg
            collect_logs(&new_chain[i].hash(), false, &mut deleted_logs, &mut rebirth_logs);

            // Collect the new added transactions.
            added_txs.extend(new_chain[i].transactions().iter().cloned());
        }
        // Delete useless indexes right now which includes the non-canonical transaction indexes,
        // canonical chain indexes which above the head.
        let indexes_batch = self.db.new_batch();
        for tx in tx_difference(&deleted_txs, &added_txs) {
            rawdb::delete_tx_lookup_entry(&*indexes_batch, &tx.hash());
        }
        // Delete any canonical number assignments above the new head
        let number = self.current_block().number_u64();
        let mut i = number + 1;
        loop {
            let hash = rawdb::read_canonical_hash(&*self.db, i);
            if hash == Hash::ZERO {
                break;
            }
            rawdb::delete_canonical_hash(&*indexes_batch, i);
            i += 1;
        }
        if let Err(e) = indexes_batch.write() {
            crate::headerchain::crit("Failed to delete useless indexes", &e.to_string());
        }
        // If any logs need to be fired, do it now. In theory we could avoid creating this
        // goroutine if there are no events to fire, but realistcally that only ever happens if
        // we're reorging empty blocks, which will only happen on idle networks where performance
        // is not an issue either way.
        if !deleted_logs.is_empty() {
            self.rm_logs_feed.send(RemovedLogsEvent { logs: merge_logs(&deleted_logs, true) });
        }
        if !rebirth_logs.is_empty() {
            self.logs_feed.send(merge_logs(&rebirth_logs, false));
        }
        for ob in old_chain.iter().rev() {
            self.chain_side_feed.send(ChainSideEvent { block: ob.clone() });
        }
        Ok(())
    }

    fn spawn_update(bc: &Arc<BlockChain>) {
        let weak = Arc::downgrade(bc);
        let quit = bc.quit.clone();
        std::thread::Builder::new()
            .name("blockchain-update".into())
            .spawn(move || {
                // futureTimer := time.NewTicker(5 * time.Second)
                while !quit.wait_timeout(Duration::from_secs(5)) {
                    match weak.upgrade() {
                        Some(bc) => bc.proc_future_blocks(),
                        None => return,
                    }
                }
            })
            .expect("spawn blockchain update loop");
    }

    /// maintainTxIndex is responsible for the construction and deletion of the transaction index.
    ///
    /// User can use flag `txlookuplimit` to specify a "recentness" block, below which ancient tx
    /// indices get deleted. If `txlookuplimit` is 0, it means all tx indices will be reserved.
    ///
    /// The user can adjust the txlookuplimit value for each launch after fast sync, Geth will
    /// automatically construct the missing indices and delete the extra indices.
    fn spawn_maintain_tx_index(bc: &Arc<BlockChain>, ancients: u64, head_sub: Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)>) {
        let me = bc.clone();
        std::thread::Builder::new()
            .name("tx-index-maintainer".into())
            .spawn(move || {
                me.maintain_tx_index(ancients, head_sub);
                me.wg.done();
            })
            .expect("spawn tx index maintainer");
    }

    fn maintain_tx_index(self: &Arc<Self>, ancients: u64, head_sub: Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)>) {
        let interrupt = quorum_ethdb::rawdb::Interrupt::new();
        {
            let i = interrupt.clone();
            self.quit.subscribe(move || i.close());
        }
        let limit = self.tx_lookup_limit.load(Ordering::SeqCst);
        // Before starting the actual maintenance, we need to handle a special case, where user
        // might init Geth with an external ancient database. If so, we need to reindex all
        // necessary transactions before starting to process any pruning requests.
        if ancients > 0 {
            let mut from = 0u64;
            if limit != 0 && ancients > limit {
                from = ancients - limit;
            }
            rawdb::index_transactions(&self.db, from, ancients, Some(interrupt.clone()));
        }
        // indexBlocks reindexes or unindexes transactions depending on user configuration
        let index_blocks = {
            let db = self.db.clone();
            let interrupt = interrupt.clone();
            move |tail: Option<u64>, head: u64| {
                // If the user just upgraded Geth to a new version which supports transaction
                // index pruning, write the new tail and remove anything older.
                let tail = match tail {
                    None => {
                        if limit == 0 || head < limit {
                            // Nothing to delete, write the tail and return
                            rawdb::write_tx_index_tail(&*db, 0);
                        } else {
                            // Prune all stale tx indices and record the tx index tail
                            rawdb::unindex_transactions(&db, 0, head - limit + 1, Some(interrupt.clone()));
                        }
                        return;
                    }
                    Some(t) => t,
                };
                // If a previous indexing existed, make sure that we fill in any missing entries
                if limit == 0 || head < limit {
                    if tail > 0 {
                        rawdb::index_transactions(&db, 0, tail, Some(interrupt.clone()));
                    }
                    return;
                }
                // Update the transaction index to the new chain state
                if head - limit + 1 < tail {
                    // Reindex a part of missing indices and rewind index tail to HEAD-limit
                    rawdb::index_transactions(&db, head - limit + 1, tail, Some(interrupt.clone()));
                } else {
                    // Unindex a part of stale indices and forward index tail to HEAD-limit
                    rawdb::unindex_transactions(&db, tail, head - limit + 1, Some(interrupt.clone()));
                }
            }
        };
        // Any reindexing done, start moving the index window with the head events subscribed
        // when the chain was created (so none was lost while the initial pass ran).
        let (rx, _sub) = match head_sub {
            Some(s) => s,
            None => return,
        };
        let mut done: Option<std::thread::JoinHandle<()>> = None;
        // Go selects over the head channel, the done channel and quit; closing quit (scope.Close
        // unsubscribes the feed, which disconnects `rx`) wakes this loop.
        while let Ok(head) = rx.recv() {
            if done.as_ref().map_or(false, |h| h.is_finished()) {
                if let Some(h) = done.take() {
                    let _ = h.join();
                }
            }
            if done.is_none() {
                let f = index_blocks.clone();
                let tail = rawdb::read_tx_index_tail(&*self.db);
                let n = head.block.number_u64();
                done = Some(std::thread::spawn(move || f(tail, n)));
            }
        }
        if let Some(h) = done {
            log::info!("Waiting background transaction indexer to exit");
            let _ = h.join();
        }
    }

    /// reportBlock logs a bad block error.
    fn report_block(&self, block: &Block, receipts: Option<&[Receipt]>, err: &Error) {
        rawdb::write_bad_block(&*self.db, block);

        let mut receipt_string = String::new();
        for (i, receipt) in receipts.unwrap_or(&[]).iter().enumerate() {
            receipt_string.push_str(&format!(
                "\t {}: cumulative: {} gas: {} contract: {} status: {} tx: {} logs: {:?} bloom: {} state: {}\n",
                i,
                receipt.cumulative_gas_used,
                receipt.gas_used,
                receipt.contract_address.hex(),
                receipt.status,
                receipt.tx_hash.hex(),
                receipt.logs,
                hex::encode(receipt.bloom.0),
                hex::encode(&receipt.post_state)
            ));
        }
        log::error!(
            "\n########## BAD BLOCK #########\nChain config: {:?}\n\nNumber: {}\nHash: 0x{:x}\n{}\n\nError: {}\n##############################\n",
            self.chain_config,
            block.number(),
            block.hash(),
            receipt_string,
            err
        );
    }

    /// InsertHeaderChain attempts to insert the given header chain in to the local chain,
    /// possibly creating a reorg. If an error is returned, it will return the index number of the
    /// failing header as well an error describing what went wrong.
    ///
    /// The verify parameter can be used to fine tune whether nonce verification should be done or
    /// not. The reason behind the optional check is because some of the header retrieval
    /// mechanisms already need to verify nonces, as well as because nonces can be verified
    /// sparsely, not needing to check each.
    pub fn insert_header_chain(&self, chain: &[Arc<Header>], check_freq: usize) -> (usize, Result<(), Error>) {
        let start = Instant::now();
        if let Err((i, e)) = self.hc.validate_header_chain(chain, check_freq) {
            return (i, Err(e));
        }

        // Make sure only one thread manipulates the chain at once
        let _g = self.chainmu.write().unwrap();

        let _wg = WgGuard::new(&self.wg);
        match self.hc.insert_header_chain(chain, start) {
            Ok(_) => (0, Ok(())),
            Err(e) => (0, Err(e)),
        }
    }

    /// CurrentHeader retrieves the current head header of the canonical chain. The header is
    /// retrieved from the HeaderChain's internal cache.
    pub fn current_header(&self) -> Arc<Header> {
        self.hc.current_header()
    }

    /// GetTd retrieves a block's total difficulty in the canonical chain from the database by
    /// hash and number, caching it if found.
    pub fn get_td(&self, hash: &Hash, number: u64) -> Option<U256> {
        self.hc.get_td(hash, number)
    }

    /// GetTdByHash retrieves a block's total difficulty in the canonical chain from the database
    /// by hash, caching it if found.
    pub fn get_td_by_hash(&self, hash: &Hash) -> Option<U256> {
        self.hc.get_td_by_hash(hash)
    }

    /// GetHeader retrieves a block header from the database by hash and number, caching it if
    /// found.
    pub fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        self.hc.get_header(hash, number)
    }

    /// GetHeaderByHash retrieves a block header from the database by hash, caching it if found.
    pub fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        self.hc.get_header_by_hash(hash)
    }

    /// HasHeader checks if a block header is present in the database or not, caching it if
    /// present.
    pub fn has_header(&self, hash: &Hash, number: u64) -> bool {
        self.hc.has_header(hash, number)
    }

    /// GetCanonicalHash returns the canonical hash for a given block number
    pub fn get_canonical_hash(&self, number: u64) -> Hash {
        self.hc.get_canonical_hash(number)
    }

    /// GetBlockHashesFromHash retrieves a number of block hashes starting at a given hash,
    /// fetching towards the genesis block.
    pub fn get_block_hashes_from_hash(&self, hash: &Hash, max: u64) -> Vec<Hash> {
        self.hc.get_block_hashes_from_hash(hash, max)
    }

    /// GetAncestor retrieves the Nth ancestor of a given block. It assumes that either the given
    /// block or a close ancestor of it is canonical. maxNonCanonical points to a downwards
    /// counter limiting the number of blocks to be individually checked before we reach the
    /// canonical chain.
    ///
    /// Note: ancestor == 0 returns the same block, 1 returns its parent and so on.
    pub fn get_ancestor(&self, hash: &Hash, number: u64, ancestor: u64, max_non_canonical: &mut u64) -> (Hash, u64) {
        self.hc.get_ancestor(hash, number, ancestor, max_non_canonical)
    }

    /// GetHeaderByNumber retrieves a block header from the database by number, caching it
    /// (associated with its hash) if found.
    pub fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        self.hc.get_header_by_number(number)
    }

    /// GetTransactionLookup retrieves the lookup associate with the given transaction hash from
    /// the cache or database.
    pub fn get_transaction_lookup(&self, hash: &Hash) -> Option<TxLookup> {
        // Short circuit if the txlookup already in the cache, retrieve otherwise
        if let Some(lookup) = self.tx_lookup_cache.get(hash) {
            return Some(lookup);
        }
        let (tx, block_hash, block_number, tx_index) = rawdb::read_transaction(&*self.db, hash)?;
        drop(tx);
        let lookup = Arc::new(LegacyTxLookupEntry { block_hash, block_index: block_number, index: tx_index });
        self.tx_lookup_cache.add(*hash, lookup.clone());
        Some(lookup)
    }

    /// Config retrieves the chain's fork configuration.
    pub fn config(&self) -> &Arc<ChainConfig> {
        &self.chain_config
    }

    /// QuorumConfig retrieves the Quorum chain's configuration
    pub fn quorum_config(&self) -> QuorumChainConfig {
        self.quorum_config
    }

    /// Engine retrieves the blockchain's consensus engine.
    pub fn engine(&self) -> &Arc<dyn Engine> {
        &self.engine
    }

    /// SubscribeRemovedLogsEvent registers a subscription of RemovedLogsEvent.
    pub fn subscribe_removed_logs_event(&self) -> Option<(Receiver<RemovedLogsEvent>, Subscription<RemovedLogsEvent>)> {
        self.scope.track(self.rm_logs_feed.subscribe())
    }

    /// SubscribeChainEvent registers a subscription of ChainEvent.
    pub fn subscribe_chain_event(&self) -> Option<(Receiver<ChainEvent>, Subscription<ChainEvent>)> {
        self.scope.track(self.chain_feed.subscribe())
    }

    /// SubscribeChainHeadEvent registers a subscription of ChainHeadEvent.
    pub fn subscribe_chain_head_event(&self) -> Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)> {
        self.scope.track(self.chain_head_feed.subscribe())
    }

    /// SubscribeChainSideEvent registers a subscription of ChainSideEvent.
    pub fn subscribe_chain_side_event(&self) -> Option<(Receiver<ChainSideEvent>, Subscription<ChainSideEvent>)> {
        self.scope.track(self.chain_side_feed.subscribe())
    }

    /// SubscribeLogsEvent registers a subscription of []*types.Log.
    pub fn subscribe_logs_event(&self) -> Option<(Receiver<Vec<Log>>, Subscription<Vec<Log>>)> {
        self.scope.track(self.logs_feed.subscribe())
    }

    /// SubscribeBlockProcessingEvent registers a subscription of bool where true means block
    /// processing has started while false means it has stopped.
    pub fn subscribe_block_processing_event(&self) -> Option<(Receiver<bool>, Subscription<bool>)> {
        self.scope.track(self.block_proc_feed.subscribe())
    }

    /// Quorum
    pub fn supports_multitenancy(&self) -> bool {
        self.quorum_config.multi_tenant_enabled()
    }

    /// PopulateSetPrivateState function pointer for updating private state
    /// Quorum
    pub fn populate_set_private_state(&self, ps: Option<SetPrivateState>) {
        *self.set_private_state.write().unwrap() = ps;
    }

    /// CheckAndSetPrivateState function to update the private state as a part contract state
    /// extension
    /// Quorum
    pub fn check_and_set_private_state_impl(&self, tx_logs: &[Log], private_state: &StateDb, psi: &PrivateStateIdentifier) {
        if let Some(f) = &*self.set_private_state.read().unwrap() {
            f(tx_logs, private_state, psi);
        }
    }

    /// The `bc.hc.headerCache` etc. are private to the header chain; this is what the pruning
    /// paths need.
    pub fn author(&self, header: &Header) -> Result<Address, Error> {
        self.engine.author(header).map_err(Error::from)
    }
}

impl ChainHeaderReader for BlockChain {
    fn config(&self) -> &ChainConfig {
        &self.chain_config
    }

    fn current_header(&self) -> Arc<Header> {
        BlockChain::current_header(self)
    }

    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        BlockChain::get_header(self, hash, number)
    }

    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        BlockChain::get_header_by_number(self, number)
    }

    fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        BlockChain::get_header_by_hash(self, hash)
    }
}

impl ChainReader for BlockChain {
    fn get_block(&self, hash: &Hash, number: u64) -> Option<Arc<Block>> {
        BlockChain::get_block(self, hash, number)
    }
}

impl ChainContext for BlockChain {
    fn engine(&self) -> Arc<dyn Engine> {
        self.engine.clone()
    }

    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        BlockChain::get_header(self, hash, number)
    }

    fn config(&self) -> Arc<ChainConfig> {
        self.chain_config.clone()
    }

    fn quorum_config(&self) -> QuorumChainConfig {
        self.quorum_config
    }

    fn private_state_manager(&self) -> Arc<dyn PrivateStateManager> {
        BlockChain::private_state_manager(self)
    }

    fn check_and_set_private_state(&self, tx_logs: &[Log], private_state: &StateDb, psi: &PrivateStateIdentifier) {
        self.check_and_set_private_state_impl(tx_logs, private_state, psi);
    }
}

impl mps::ChainReader for BlockChain {
    fn config(&self) -> Arc<ChainConfig> {
        self.chain_config.clone()
    }

    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        BlockChain::get_header_by_number(self, number)
    }

    fn get_block(&self, hash: &Hash, number: u64) -> Option<Arc<Block>> {
        BlockChain::get_block(self, hash, number)
    }

    fn current_block(&self) -> Arc<Block> {
        BlockChain::current_block(self)
    }

    fn get_receipts_by_hash(&self, hash: &Hash) -> Option<Vec<Receipt>> {
        BlockChain::get_receipts_by_hash(self, hash).map(|r| (*r).clone())
    }
}

/// insertStats tracks and reports on block insertion.
struct InsertStats {
    queued: usize,
    processed: usize,
    ignored: usize,
    used_gas: u64,
    last_index: usize,
    start_time: Instant,
}

impl InsertStats {
    fn new() -> InsertStats {
        InsertStats { queued: 0, processed: 0, ignored: 0, used_gas: 0, last_index: 0, start_time: Instant::now() }
    }

    /// report prints statistics if some number of blocks have been processed or more than a few
    /// seconds have passed since the last message.
    fn report(&mut self, chain: &[Arc<Block>], index: usize, dirty: f64) {
        // Fetch the timings for the batch
        let now = Instant::now();
        let elapsed = now.duration_since(self.start_time);
        // If we're at the last block of the batch or report period reached, log
        if index == chain.len() - 1 || elapsed >= STATS_REPORT_LIMIT {
            // Count the number of transactions in this segment
            let mut txs = 0;
            for block in &chain[self.last_index..=index] {
                txs += block.transactions().len();
            }
            let end = &chain[index];

            // Assemble the log context and send it to the logger
            let mut ctx = format!(
                "blocks={} txs={} mgas={:.3} elapsed={} mgasps={:.3} number={} hash={}",
                self.processed,
                txs,
                self.used_gas as f64 / 1_000_000.0,
                PrettyDuration(elapsed.into()),
                self.used_gas as f64 * 1000.0 / elapsed.as_nanos().max(1) as f64,
                end.number_u64(),
                end.hash().terminal_string()
            );
            let age = unix_now().saturating_sub(end.time());
            if age > 60 {
                ctx.push_str(&format!(" age={}", pretty_age_string(Duration::from_secs(age).into())));
            }
            ctx.push_str(&format!(" dirty={}", StorageSize(dirty).terminal_string()));

            if self.queued > 0 {
                ctx.push_str(&format!(" queued={}", self.queued));
            }
            if self.ignored > 0 {
                ctx.push_str(&format!(" ignored={}", self.ignored));
            }
            log::info!("Imported new chain segment {}", ctx);

            // Bump the stats reported to the next section
            *self = InsertStats { start_time: now, last_index: index + 1, ..InsertStats::new() };
        }
    }
}

/// insertIterator is a helper to assist during chain import.
struct InsertIterator<'a> {
    /// Chain of blocks being iterated over
    chain: &'a [Arc<Block>],

    /// Verification result sink from the consensus engine
    results: Receiver<Result<(), quorum_consensus::Error>>,
    /// Header verification errors for the blocks
    errors: Vec<Option<Error>>,

    /// Current offset of the iterator
    index: isize,
    /// Validator to run if verification succeeds
    validator: Arc<dyn Validator>,
}

impl<'a> InsertIterator<'a> {
    /// newInsertIterator creates a new iterator based on the given blocks, which are assumed to
    /// be a contiguous chain.
    fn new(chain: &'a [Arc<Block>], results: Receiver<Result<(), quorum_consensus::Error>>, validator: Arc<dyn Validator>) -> InsertIterator<'a> {
        InsertIterator { chain, results, errors: Vec::with_capacity(chain.len()), index: -1, validator }
    }

    fn recv(&mut self) -> Option<Error> {
        // (a closed result channel yields Go's nil error)
        match self.results.recv() {
            Ok(Ok(())) | Err(_) => None,
            Ok(Err(e)) => Some(Error::Consensus(e)),
        }
    }

    /// next returns the next block in the iterator, along with any potential validation error
    /// for that block. When the end is reached, it will return (nil, nil).
    fn next(&mut self) -> (Option<Arc<Block>>, Option<Error>) {
        // If we reached the end of the chain, abort
        if self.index + 1 >= self.chain.len() as isize {
            self.index = self.chain.len() as isize;
            return (None, None);
        }
        // Advance the iterator and wait for verification result if not yet done
        self.index += 1;
        if self.errors.len() as isize <= self.index {
            let e = self.recv();
            self.errors.push(e);
        }
        if let Some(e) = &self.errors[self.index as usize] {
            return (Some(self.chain[self.index as usize].clone()), Some(e.clone()));
        }
        // Block header valid, run body validation and return
        let b = self.chain[self.index as usize].clone();
        let e = self.validator.validate_body(&b).err();
        (Some(b), e)
    }

    /// peek returns the next block in the iterator, along with any potential validation error for
    /// that block, but does **not** advance the iterator.
    ///
    /// Both header and body validation errors (nil too) is cached into the iterator to avoid
    /// duplicating work on the following next() call.
    fn peek(&mut self) -> (Option<Arc<Block>>, Option<Error>) {
        // If we reached the end of the chain, abort
        if self.index + 1 >= self.chain.len() as isize {
            return (None, None);
        }
        // Wait for verification result if not yet done
        if self.errors.len() as isize <= self.index + 1 {
            let e = self.recv();
            self.errors.push(e);
        }
        let i = (self.index + 1) as usize;
        if let Some(e) = &self.errors[i] {
            return (Some(self.chain[i].clone()), Some(e.clone()));
        }
        // Block header valid, ignore body validation since we don't have a parent anyway
        (Some(self.chain[i].clone()), None)
    }

    /// previous returns the previous header that was being processed, or nil.
    fn previous(&self) -> Option<Arc<Header>> {
        if self.index < 1 {
            return None;
        }
        Some(Arc::new(self.chain[(self.index - 1) as usize].header()))
    }

    /// first returns the first block in the it.
    fn first(&self) -> &Arc<Block> {
        &self.chain[0]
    }

    /// remaining returns the number of remaining blocks.
    fn remaining(&self) -> usize {
        (self.chain.len() as isize - self.index).max(0) as usize
    }

    /// processed returns the number of processed blocks.
    fn processed(&self) -> usize {
        (self.index + 1).max(0) as usize
    }

    /// The offset of the iterator (Go reads the `index` field).
    fn index(&self) -> usize {
        self.index.max(0) as usize
    }
}

// Ports of the Go tests (they use the private fields of the chain).
#[cfg(test)]
#[path = "blockchain_tests.rs"]
mod blockchain_tests;
#[cfg(test)]
#[path = "blockchain_sethead_tests.rs"]
mod blockchain_sethead_tests;
#[cfg(test)]
#[path = "blockchain_repair_tests.rs"]
mod blockchain_repair_tests;
#[cfg(test)]
#[path = "blockchain_snapshot_tests.rs"]
mod blockchain_snapshot_tests;
#[cfg(test)]
#[path = "dao_tests.rs"]
mod dao_tests;
#[cfg(test)]
#[path = "blockchain_psm_tests.rs"]
mod blockchain_psm_tests;
#[cfg(test)]
#[path = "blockchain_cache_provider_tests.rs"]
mod blockchain_cache_provider_tests;
#[cfg(test)]
#[path = "blockchain_prefetch_tests.rs"]
mod blockchain_prefetch_tests;
#[cfg(test)]
#[path = "blockchain_upgrade_db_tests.rs"]
mod blockchain_upgrade_db_tests;
