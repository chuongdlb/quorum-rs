//! Port of `eth/downloader/downloader.go`: the manual full chain synchronisation.
//!
//! The Go goroutines map to tokio tasks, `select` to `tokio::select!`, the cancel channel to a
//! [`Signal`]. Blocking chain operations run on the blocking thread pool.

use super::error::{ErrKind, Error, Result};
use super::metrics::metrics;
use super::modes::SyncMode;
use super::peer::{Peer, PeerConnection, PeerSet};
use super::queue::{FetchRequest, FetchResult, Queue, BLOCK_CACHE_INITIAL_ITEMS, BLOCK_CACHE_MAX_ITEMS};
use super::state_sync::{StateReq, StateSync};
use super::types::{DataPack, Event, PeerDropFn};
use super::*;
use crate::protocols::eth::header_number;
use crate::protocols::snap::{self, Syncer};
use quorum_common::{Hash, U256};
use quorum_core::blockchain::BlockChain;
use quorum_core::feed::Feed;
use quorum_ethdb::rawdb;
use quorum_ethdb::Database;
use quorum_p2p::util::Signal;
use quorum_trie::SyncBloom;
use quorum_types::{Block, Header};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};
use tokio::time::{sleep, Instant as TokioInstant};

const ONE_MILLION: u64 = 1_000_000;

/// Go `ethereum.SyncProgress`: the synchronisation boundaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncProgress {
    /// Block number where sync began
    pub starting_block: u64,
    /// Current block number where sync is at
    pub current_block: u64,
    /// Highest alleged block number in the chain
    pub highest_block: u64,
    /// Number of state trie entries already downloaded
    pub pulled_states: u64,
    /// Total number of state trie entries known about
    pub known_states: u64,
}

#[derive(Default)]
pub(super) struct SyncStats {
    chain_origin: u64,
    chain_height: u64,
    pub(super) state_processed: u64,
    pub(super) state_pending: u64,
    pub(super) state_duplicate: u64,
    pub(super) state_unexpected: u64,
}

/// A wait group (Go `sync.WaitGroup`) for the fetcher tasks.
#[derive(Default)]
struct WaitGroup {
    n: AtomicUsize,
    notify: Notify,
}

impl WaitGroup {
    fn add(&self, n: usize) {
        self.n.fetch_add(n, Ordering::SeqCst);
    }
    fn done(&self) {
        if self.n.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.notify.notify_waiters();
        }
    }
    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.n.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// The sync-cycle cancellation state (Go `cancelCh`, `cancelPeer` under `cancelLock`).
#[derive(Default)]
struct CancelState {
    /// None until the first sync
    signal: Option<Signal>,
    /// Identifier of the peer currently being used as the master (cancel on drop)
    peer: String,
}

/// Go `Downloader`.
pub struct Downloader {
    /// Round trip time to target for download requests (ns)
    rtt_estimate: AtomicU64,
    /// Confidence in the estimated RTT (unit: millionths)
    rtt_confidence: AtomicU64,

    /// Synchronisation mode defining the strategy used (per sync cycle)
    mode: AtomicU32,
    /// Feed announcing the sync operation events (Go's event multiplexer)
    pub events: Feed<Event>,

    /// Checkpoint block number to enforce head against (e.g. fast sync)
    checkpoint: u64,
    /// Scheduler for selecting the hashes to download
    queue: Queue,
    /// Set of active peers from which download can proceed
    pub(super) peers: PeerSet,

    /// Database to state sync into (and deduplicate via)
    pub(super) state_db: Arc<dyn Database>,
    /// Bloom filter for fast trie node and contract code existence checks
    pub(super) state_bloom: Option<Arc<SyncBloom>>,

    pub(super) stats: RwLock<SyncStats>,

    blockchain: Arc<BlockChain>,

    /// Drops a peer for misbehaving
    pub(super) drop_peer: Option<PeerDropFn>,
    /// Quorum: called when a sync starts (permissioned nodes track the sync status)
    sync_status_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Maximum chain reorganisation
    full_max_fork_ancestry: u64,

    // Status
    synchronising: AtomicU32,
    notified: AtomicU32,
    committed: AtomicU32,
    /// The maximum block number which can be regarded as ancient data.
    ancient_limit: AtomicU64,
    /// Whether the state sync runs through the snap syncer (Go `snapSync`)
    pub(super) snap_sync: std::sync::atomic::AtomicBool,
    /// Go `SnapSyncer`: the snap syncer the peers register with
    pub snap_syncer: Arc<Syncer>,
    /// Number of state syncs requested so far (tests observe the pivot moves through it)
    pub(super) state_syncs_started: std::sync::atomic::AtomicUsize,
    /// Pivot header is lock protected (Go `pivotHeader` under `pivotLock`)
    pivot_header: RwLock<Option<Arc<Header>>>,

    // Channels
    header_tx: mpsc::Sender<DataPack>,
    header_rx: tokio::sync::Mutex<mpsc::Receiver<DataPack>>,
    body_tx: mpsc::Sender<DataPack>,
    body_rx: tokio::sync::Mutex<mpsc::Receiver<DataPack>>,
    receipt_tx: mpsc::Sender<DataPack>,
    receipt_rx: tokio::sync::Mutex<mpsc::Receiver<DataPack>>,
    body_wake_tx: mpsc::Sender<bool>,
    body_wake_rx: tokio::sync::Mutex<mpsc::Receiver<bool>>,
    receipt_wake_tx: mpsc::Sender<bool>,
    receipt_wake_rx: tokio::sync::Mutex<mpsc::Receiver<bool>>,
    header_proc_tx: mpsc::Sender<Vec<Arc<Header>>>,
    header_proc_rx: tokio::sync::Mutex<mpsc::Receiver<Vec<Arc<Header>>>>,
    /// Go `stateSyncStart`: state sync jobs for the state fetcher
    pub(super) state_sync_start_tx: mpsc::Sender<Arc<StateSync>>,
    /// Go `trackStateReq`: requests the state sync loop made, for timeout tracking
    pub(super) track_state_req_tx: mpsc::Sender<StateReq>,
    /// Go `stateCh`: node state data delivered by peers
    state_ch_tx: mpsc::Sender<DataPack>,

    cancel: Mutex<CancelState>,
    cancel_wg: WaitGroup,

    /// Quit signal to signal termination
    pub(super) quit: Signal,
}

/// Which kind of data a `fetch_parts` run downloads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Headers,
    Bodies,
    Receipts,
}

impl Part {
    fn kind(&self) -> &'static str {
        match self {
            Part::Headers => "headers",
            Part::Bodies => "bodies",
            Part::Receipts => "receipts",
        }
    }
}

pub(super) fn short(id: &str) -> &str {
    // Tests use short IDs, don't choke on them
    if id.len() < 16 {
        id
    } else {
        &id[..8]
    }
}

/// A resettable one-shot timer (Go `time.Timer` that starts stopped).
pub(crate) struct Timer {
    sleep: std::pin::Pin<Box<tokio::time::Sleep>>,
}

impl Timer {
    pub(crate) fn stopped() -> Timer {
        Timer { sleep: Box::pin(sleep(Duration::from_secs(86400 * 365))) }
    }
    pub(crate) fn reset(&mut self, d: Duration) {
        self.sleep.as_mut().reset(TokioInstant::now() + d);
    }
    pub(crate) fn stop(&mut self) {
        self.sleep.as_mut().reset(TokioInstant::now() + Duration::from_secs(86400 * 365));
    }
    pub(crate) async fn fired(&mut self) {
        self.sleep.as_mut().await
    }
}

impl Downloader {
    /// Go `New`: creates a new downloader to fetch hashes and blocks from remote peers.
    pub fn new(
        checkpoint: u64,
        state_db: Arc<dyn Database>,
        state_bloom: Option<Arc<SyncBloom>>,
        chain: Arc<BlockChain>,
        drop_peer: Option<PeerDropFn>,
    ) -> Arc<Downloader> {
        Self::new_inner(checkpoint, state_db, state_bloom, chain, drop_peer, None)
    }

    /// Like `new`, with the Quorum permission hook `core.SetSyncStatus` (called when a sync
    /// cycle starts).
    pub fn new_with_sync_status_hook(
        checkpoint: u64,
        state_db: Arc<dyn Database>,
        state_bloom: Option<Arc<SyncBloom>>,
        chain: Arc<BlockChain>,
        drop_peer: Option<PeerDropFn>,
        hook: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Downloader> {
        Self::new_inner(checkpoint, state_db, state_bloom, chain, drop_peer, Some(hook))
    }

    fn new_inner(
        checkpoint: u64,
        state_db: Arc<dyn Database>,
        state_bloom: Option<Arc<SyncBloom>>,
        chain: Arc<BlockChain>,
        drop_peer: Option<PeerDropFn>,
        sync_status_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Arc<Downloader> {
        let (header_tx, header_rx) = mpsc::channel(1);
        let (body_tx, body_rx) = mpsc::channel(1);
        let (receipt_tx, receipt_rx) = mpsc::channel(1);
        let (body_wake_tx, body_wake_rx) = mpsc::channel(1);
        let (receipt_wake_tx, receipt_wake_rx) = mpsc::channel(1);
        let (header_proc_tx, header_proc_rx) = mpsc::channel(1);
        let (state_sync_start_tx, state_sync_start_rx) = mpsc::channel(1);
        let (track_state_req_tx, track_state_req_rx) = mpsc::channel(1);
        let (state_ch_tx, state_ch_rx) = mpsc::channel(1);
        let quit = Signal::new();
        let dl = Arc::new(Downloader {
            rtt_estimate: AtomicU64::new(RTT_MAX_ESTIMATE.as_nanos() as u64),
            rtt_confidence: AtomicU64::new(ONE_MILLION),
            mode: AtomicU32::new(0),
            events: Feed::new(),
            checkpoint,
            queue: Queue::new(BLOCK_CACHE_MAX_ITEMS, BLOCK_CACHE_INITIAL_ITEMS),
            peers: PeerSet::new(),
            stats: RwLock::new(SyncStats { state_processed: rawdb::read_fast_trie_progress(&*state_db), ..Default::default() }),
            snap_syncer: Syncer::new(state_db.clone()),
            state_db,
            state_bloom,
            blockchain: chain,
            drop_peer,
            sync_status_hook,
            // Quorum: reset the value of maxForkAncestry for Quorum based
            full_max_fork_ancestry: quorum_params::get_immutability_threshold(),
            synchronising: AtomicU32::new(0),
            notified: AtomicU32::new(0),
            committed: AtomicU32::new(0),
            ancient_limit: AtomicU64::new(0),
            snap_sync: std::sync::atomic::AtomicBool::new(false),
            state_syncs_started: std::sync::atomic::AtomicUsize::new(0),
            pivot_header: RwLock::new(None),
            header_tx,
            header_rx: tokio::sync::Mutex::new(header_rx),
            body_tx,
            body_rx: tokio::sync::Mutex::new(body_rx),
            receipt_tx,
            receipt_rx: tokio::sync::Mutex::new(receipt_rx),
            body_wake_tx,
            body_wake_rx: tokio::sync::Mutex::new(body_wake_rx),
            receipt_wake_tx,
            receipt_wake_rx: tokio::sync::Mutex::new(receipt_wake_rx),
            header_proc_tx,
            header_proc_rx: tokio::sync::Mutex::new(header_proc_rx),
            state_sync_start_tx,
            track_state_req_tx,
            state_ch_tx,
            cancel: Mutex::new(CancelState::default()),
            cancel_wg: WaitGroup::default(),
            quit: quit.clone(),
        });
        let weak = Arc::downgrade(&dl);
        tokio::spawn(Self::qos_tuner(weak.clone()));
        tokio::spawn(Self::state_fetcher(weak, quit, state_sync_start_rx, state_ch_rx, track_state_req_rx));
        dl
    }

    /// Go `Progress`: retrieves the synchronisation boundaries, specifically the origin block
    /// where synchronisation started at (may have failed/suspended); the block or header sync
    /// is currently at; and the latest known block which the sync targets.
    /// Number of state syncs requested so far: the first one for the pivot, one more for every
    /// pivot move (the previous state sync has been cancelled when the next one is requested).
    pub fn state_syncs_started(&self) -> usize {
        self.state_syncs_started.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Go `DeliverSnapPacket`: invoked from a peer's message handler when it transmits a data
    /// packet for the local node to consume.
    pub fn deliver_snap_packet(&self, peer: &snap::Peer, packet: snap::Packet) -> std::result::Result<(), String> {
        match packet {
            snap::Packet::AccountRange(p) => {
                let (hashes, accounts) = p.unpack()?;
                self.snap_syncer.on_accounts(peer.id(), p.id, hashes, accounts, p.proof)
            }
            snap::Packet::StorageRanges(p) => {
                let (hashset, slotset) = p.unpack();
                self.snap_syncer.on_storage(peer.id(), p.id, hashset, slotset, p.proof)
            }
            snap::Packet::ByteCodes(p) => self.snap_syncer.on_byte_codes(peer.id(), p.id, p.codes),
            snap::Packet::TrieNodes(p) => self.snap_syncer.on_trie_nodes(peer.id(), p.id, p.nodes),
            other => Err(format!("unexpected snap packet type: {}", other.name())),
        }
    }

    pub fn progress(&self) -> SyncProgress {
        // Lock the current stats and return the progress
        let stats = self.stats.read().unwrap();

        let mode = self.get_mode();
        let current = if mode == SyncMode::FAST_SYNC { self.blockchain.current_fast_block().number_u64() } else if mode == SyncMode::FULL_SYNC { self.blockchain.current_block().number_u64() } else { header_number(&self.blockchain.current_header()) };
        SyncProgress {
            starting_block: stats.chain_origin,
            current_block: current,
            highest_block: stats.chain_height,
            pulled_states: stats.state_processed,
            known_states: stats.state_processed + stats.state_pending,
        }
    }

    /// Go `Synchronising`: whether the downloader is currently retrieving blocks.
    pub fn synchronising(&self) -> bool {
        self.synchronising.load(Ordering::SeqCst) > 0
    }

    /// Go `RegisterPeer`: injects a new download peer into the set of block source to be used
    /// for fetching hashes and blocks from.
    pub fn register_peer(&self, id: &str, version: u32, peer: Arc<dyn Peer>) -> Result<()> {
        quorum_log::trace!("Registering sync peer", "peer" => short(id));
        if let Err(e) = self.peers.register(PeerConnection::new(id.to_string(), version, peer)) {
            quorum_log::error!("Failed to register sync peer", "peer" => short(id), "err" => e.to_string());
            return Err(e);
        }
        self.qos_reduce_confidence();
        Ok(())
    }

    /// Go `UnregisterPeer`: removes a peer from the known list, preventing any action from
    /// the specified peer. An effort is also made to return any pending fetches into the
    /// queue.
    pub fn unregister_peer(&self, id: &str) -> Result<()> {
        // Unregister the peer from the active peer set and revoke any fetch tasks
        quorum_log::trace!("Unregistering sync peer", "peer" => short(id));
        if let Err(e) = self.peers.unregister(id) {
            quorum_log::error!("Failed to unregister sync peer", "peer" => short(id), "err" => e.to_string());
            return Err(e);
        }
        self.queue.revoke(id);
        Ok(())
    }

    /// Go `Synchronise`: tries to sync up our local block chain with a remote peer, both
    /// adding various sanity checks as well as wrapping it with various log entries.
    pub async fn synchronise(self: &Arc<Self>, id: &str, head: Hash, td: U256, mode: SyncMode) -> Result<()> {
        let r = self.synchronise_inner(id, head, td, mode).await;
        let err = match r {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        if err.is(ErrKind::Busy) || err.is(ErrKind::Canceled) {
            return Err(err);
        }
        if [ErrKind::InvalidChain, ErrKind::BadPeer, ErrKind::Timeout, ErrKind::StallingPeer, ErrKind::UnsyncedPeer, ErrKind::EmptyHeaderSet, ErrKind::PeersUnavailable, ErrKind::TooOld, ErrKind::InvalidAncestor]
            .iter()
            .any(|k| err.is(*k))
        {
            quorum_log::warn!("Synchronisation failed, dropping peer", "peer" => id, "err" => err.to_string());
            match &self.drop_peer {
                // The dropPeer method is nil when `--copydb` is used for a local copy.
                // Timeouts can occur if e.g. compaction hits at the wrong time, and can be ignored
                None => quorum_log::warn!("Downloader wants to drop peer, but peerdrop-function is not set", "peer" => id),
                Some(f) => f(id),
            }
            return Err(err);
        }
        quorum_log::warn!("Synchronisation failed, retrying", "err" => err.to_string());
        Err(err)
    }

    /// Go `synchronise`: selects the peer and uses it for synchronising. This method is
    /// synchronous.
    async fn synchronise_inner(self: &Arc<Self>, id: &str, hash: Hash, td: U256, mut mode: SyncMode) -> Result<()> {
        // Make sure only one task is ever allowed past this point at once
        if self.synchronising.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(Error::new(ErrKind::Busy));
        }
        // Quorum: changes for permissions. added set sync status to indicate permissions that
        // node sync has started
        if let Some(hook) = &self.sync_status_hook {
            hook();
        }
        let _synchronising = scopeguard(|| self.synchronising.store(0, Ordering::SeqCst));

        // Post a user notification of the sync (only once per session)
        if self.notified.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            quorum_log::info!("Block synchronisation started");
        }
        // If we are already full syncing, but have a fast-sync bloom filter laying around,
        // make sure it doesn't use memory any more. This is a special case when the user
        // attempts to fast sync a new empty network.
        if mode == SyncMode::FULL_SYNC {
            if let Some(b) = &self.state_bloom {
                b.close();
            }
        }
        // If snap sync was requested, create the snap scheduler and switch to fast sync mode.
        // Long term we could drop fast sync or merge the two together, but until snap becomes
        // prevalent, we should support both. TODO(karalabe).
        if mode == SyncMode::SNAP_SYNC && !self.snap_sync.load(Ordering::SeqCst) {
            // Snap sync uses the snapshot namespace to store potentially flakey data until
            // sync completely heals and finishes. Pause snapshot maintenance in the mean time
            // to prevent access.
            if let Some(snapshots) = self.blockchain.snapshots() {
                snapshots.disable();
            }
            quorum_log::warn!("Enabling snapshot sync prototype");
            self.snap_sync.store(true, Ordering::SeqCst);
        }
        // Reset the queue, peer set and wake channels to clean any internal leftover state
        self.queue.reset(BLOCK_CACHE_MAX_ITEMS, BLOCK_CACHE_INITIAL_ITEMS);
        self.peers.reset();

        self.drain_channels().await;

        // Create cancel channel for aborting mid-flight and mark the master peer
        {
            let mut c = self.cancel.lock().unwrap();
            c.signal = Some(Signal::new());
            c.peer = id.to_string();
        }
        // No matter what, we can't leave the cancel channel open
        let this = self.clone();
        let _cancel = AsyncDefer::new(move || {
            let this = this.clone();
            tokio::spawn(async move { this.cancel_and_wait().await });
        });

        // Atomically set the requested sync mode
        if mode == SyncMode::SNAP_SYNC {
            mode = SyncMode::FAST_SYNC;
        }
        self.mode.store(mode.0, Ordering::SeqCst);

        // Retrieve the origin peer and initiate the downloading process
        let Some(p) = self.peers.peer(id) else {
            return Err(Error::new(ErrKind::UnknownPeer));
        };
        let r = if mode == SyncMode::BOUNDED_FULL_SYNC { self.sync_with_peer_until(&p, hash, td).await } else { self.sync_with_peer(&p, hash, td).await };
        // (Go's deferred d.Cancel(): close the cancel channel and wait for the fetchers)
        self.cancel_and_wait().await;
        r
    }

    async fn drain_channels(&self) {
        while self.body_wake_rx.lock().await.try_recv().is_ok() {}
        while self.receipt_wake_rx.lock().await.try_recv().is_ok() {}
        while self.header_rx.lock().await.try_recv().is_ok() {}
        while self.body_rx.lock().await.try_recv().is_ok() {}
        while self.receipt_rx.lock().await.try_recv().is_ok() {}
        while self.header_proc_rx.lock().await.try_recv().is_ok() {}
    }

    /// The number of the current fast sync pivot header (0 without one).
    fn pivot_number(&self) -> u64 {
        self.pivot_header.read().unwrap().as_ref().map_or(0, |h| header_number(h))
    }

    fn get_mode(&self) -> SyncMode {
        SyncMode(self.mode.load(Ordering::SeqCst))
    }

    /// The identifier of the peer the current sync cycle runs against (Go `cancelPeer`).
    pub(super) fn cancel_peer(&self) -> String {
        self.cancel.lock().unwrap().peer.clone()
    }

    pub(super) fn cancel_signal(&self) -> Signal {
        // Go reads a possibly nil channel (blocks forever); an unfired signal is equivalent
        self.cancel.lock().unwrap().signal.clone().unwrap_or_default()
    }

    /// Go `syncWithPeer`: starts a block synchronization based on the hash chain from the
    /// specified peer and head hash.
    async fn sync_with_peer(self: &Arc<Self>, p: &Arc<PeerConnection>, hash: Hash, td: U256) -> Result<()> {
        self.events.send(Event::Start);
        let r = self.sync_with_peer_body(p, hash, td).await;
        // reset on error
        match &r {
            Err(e) => {
                self.events.send(Event::Failed { err: e.to_string() });
            }
            Ok(()) => {
                let latest = self.blockchain.current_header();
                self.events.send(Event::Done { latest: Some(latest) });
            }
        }
        r
    }

    async fn sync_with_peer_body(self: &Arc<Self>, p: &Arc<PeerConnection>, hash: Hash, td: U256) -> Result<()> {
        if p.version < 65 {
            return Err(Error::wrap(ErrKind::TooOld, format!("advertized {} < required {}", p.version, 65)));
        }
        let mode = self.get_mode();

        quorum_log::debug!("Synchronising with the network", "peer" => p.id.as_str(), "eth" => p.version, "head" => format!("{hash:x}"), "td" => td.to_string(), "mode" => mode.to_string());
        let start = Instant::now();
        let _terminated = scopeguard(move || quorum_log::debug!("Synchronisation terminated", "elapsed" => format!("{:?}", start.elapsed())));

        // Look up the sync boundaries: the common ancestor and the target block
        let (latest, mut pivot) = self.fetch_head(p).await?;
        if mode == SyncMode::FAST_SYNC && pivot.is_none() {
            // If no pivot block was returned, the head is below the min full block threshold
            // (i.e. new chian). In that case we won't really fast sync anyway, but still
            // need a valid pivot block to avoid some code hitting nil panics on an access.
            pivot = Some(Arc::new(self.blockchain.current_block().header()));
        }
        let height = header_number(&latest);

        let mut origin = self.find_ancestor(p, &latest).await?;
        {
            let mut s = self.stats.write().unwrap();
            if s.chain_height <= origin || s.chain_origin > origin {
                s.chain_origin = origin;
            }
            s.chain_height = height;
        }
        // Ensure our origin point is below any fast sync pivot point
        if mode == SyncMode::FAST_SYNC {
            if height <= FS_MIN_FULL_BLOCKS {
                origin = 0;
            } else {
                let pivot_number = header_number(pivot.as_ref().expect("fast sync pivot"));
                if pivot_number <= origin {
                    origin = pivot_number - 1;
                }
                // Write out the pivot into the database so a rollback beyond it will
                // reenable fast sync
                rawdb::write_last_pivot_number(&*self.state_db, pivot_number);
            }
        }
        self.committed.store(1, Ordering::SeqCst);
        if mode == SyncMode::FAST_SYNC && header_number(pivot.as_ref().expect("fast sync pivot")) != 0 {
            self.committed.store(0, Ordering::SeqCst);
        }
        if mode == SyncMode::FAST_SYNC {
            // Set the ancient data limitation. If we are running fast sync, all block data
            // older than ancientLimit will be written to the ancient store. More recent data
            // will be written to the active database and will wait for the freezer to
            // migrate.
            //
            // If there is a checkpoint available, then calculate the ancientLimit through
            // that. Otherwise calculate the ancient limit through the advertised height of
            // the remote peer.
            //
            // The reason for picking checkpoint first is that a malicious peer can give us a
            // fake (very high) height, forcing the ancient limit to also be very high. The
            // peer would start to feed us valid blocks until head, resulting in all of the
            // blocks might be written into the ancient store. A following mini-reorg could
            // cause issues.
            let max_fork = self.full_max_fork_ancestry;
            let limit = if self.checkpoint != 0 && self.checkpoint > max_fork + 1 {
                self.checkpoint
            } else if height > max_fork + 1 {
                height - max_fork - 1
            } else {
                0
            };
            self.ancient_limit.store(limit, Ordering::SeqCst);
            // Ignore the error here since light client can also hit here.
            let frozen = self.state_db.ancients().unwrap_or(0);

            // If a part of blockchain data has already been written into active store,
            // disable the ancient style insertion explicitly.
            if origin >= frozen && frozen != 0 {
                self.ancient_limit.store(0, Ordering::SeqCst);
                quorum_log::info!("Disabling direct-ancient mode", "origin" => origin, "ancient" => frozen - 1);
            } else if limit > 0 {
                quorum_log::debug!("Enabling direct-ancient mode", "ancient" => limit);
            }
            // Rewind the ancient store and blockchain if reorg happens.
            if origin + 1 < frozen {
                let bc = self.blockchain.clone();
                let r = tokio::task::spawn_blocking(move || bc.set_head(origin + 1)).await.expect("set_head task");
                if let Err(e) = r {
                    return Err(Error::other(e.to_string()));
                }
            }
        }
        // Initiate the sync using a concurrent header and content retrieval algorithm
        self.queue.prepare(origin + 1, mode);
        let from = origin + 1;
        let this = self.clone();
        let p1 = p.clone();
        let mut fetchers: Vec<FetcherFn> = vec![
            // Headers are always retrieved
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.fetch_headers(&p1, from).await })
            }),
            // Bodies are retrieved during normal and fast sync
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.fetch_bodies(from).await })
            }),
            // Receipts are retrieved during fast sync
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.fetch_receipts(from).await })
            }),
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.process_headers(from, td).await })
            }),
        ];
        if mode == SyncMode::FAST_SYNC {
            *self.pivot_header.write().unwrap() = pivot;
            fetchers.push(Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.process_fast_sync_content().await })
            }));
        } else if mode == SyncMode::FULL_SYNC {
            fetchers.push(Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.process_full_sync_content().await })
            }));
        }
        self.spawn_sync(fetchers).await
    }

    /// Go `spawnSync`: runs d.process and all given fetcher functions to completion in
    /// separate tasks, returning the first error that appears.
    async fn spawn_sync(self: &Arc<Self>, fetchers: Vec<FetcherFn>) -> Result<()> {
        let n = fetchers.len();
        let (errc_tx, mut errc_rx) = mpsc::unbounded_channel::<Result<()>>();
        self.cancel_wg.add(n);
        for f in fetchers {
            let this = self.clone();
            let tx = errc_tx.clone();
            tokio::spawn(async move {
                let r = f().await;
                let _ = tx.send(r);
                this.cancel_wg.done();
            });
        }
        // Wait for the first error, then terminate the others.
        let mut err: Result<()> = Ok(());
        for i in 0..n {
            if i == n - 1 {
                // Close the queue when all fetchers have exited. This will cause the block
                // processor to end when it has processed the queue.
                self.queue.close();
            }
            let r = errc_rx.recv().await.expect("fetcher result");
            if let Err(e) = r {
                if !e.is(ErrKind::Canceled) {
                    err = Err(e);
                    break;
                }
            }
        }
        self.queue.close();
        self.cancel_and_wait().await;
        err
    }

    /// Go `cancel`: aborts all of the operations and resets the queue. However, cancel does
    /// not wait for the running download tasks to finish. This method should be used when
    /// cancelling the downloads from inside the downloader.
    pub(super) fn cancel(&self) {
        // Close the current cancel channel
        if let Some(s) = &self.cancel.lock().unwrap().signal {
            s.fire();
        }
    }

    async fn cancel_and_wait(&self) {
        self.cancel();
        self.cancel_wg.wait().await;
    }

    /// Go `Cancel`: aborts all of the operations and waits for all download tasks to finish
    /// before returning.
    pub async fn cancel_sync(&self) {
        self.cancel_and_wait().await;
    }

    /// Go `Terminate`: interrupts the downloader, canceling all pending operations. The
    /// downloader cannot be reused after calling Terminate.
    pub async fn terminate(&self) {
        // Close the termination channel (make sure double close is allowed)
        self.quit.fire();
        if let Some(b) = &self.state_bloom {
            b.close();
        }
        // Cancel any pending download requests
        self.cancel_and_wait().await;
    }

    fn spawn_request<F>(&self, p: &Arc<PeerConnection>, f: impl FnOnce(Arc<dyn Peer>) -> F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        tokio::spawn(f(p.peer.clone()));
    }

    /// Go `fetchHead`: retrieves the head header and prior pivot block (if available) from a
    /// remote peer.
    async fn fetch_head(&self, p: &Arc<PeerConnection>) -> Result<(Arc<Header>, Option<Arc<Header>>)> {
        quorum_log::debug!("Retrieving remote chain head", "peer" => short(&p.id));
        let mode = self.get_mode();

        // Request the advertised remote head block and wait for the response
        let (latest, _) = p.peer.head();
        let fetch = if mode == SyncMode::FAST_SYNC { 2 } else { 1 }; // head + pivot headers
        self.spawn_request(p, move |peer| async move {
            let _ = peer.request_headers_by_hash(latest, fetch, (FS_MIN_FULL_BLOCKS - 1) as usize, true).await;
        });

        let ttl = self.request_ttl();
        let cancel = self.cancel_signal();
        let timeout = sleep(ttl);
        tokio::pin!(timeout);
        loop {
            tokio::select! {
                _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                packet = self.recv_header() => {
                    let Some(packet) = packet else { return Err(Error::new(ErrKind::Canceled)) };
                    // Discard anything not from the origin peer
                    if packet.peer_id() != p.id {
                        quorum_log::debug!("Received headers from incorrect peer", "peer" => packet.peer_id());
                        continue;
                    }
                    // Make sure the peer gave us at least one and at most the requested headers
                    let DataPack::Headers { headers, .. } = packet else { unreachable!() };
                    if headers.is_empty() || headers.len() > fetch {
                        return Err(Error::wrap(ErrKind::BadPeer, format!("returned headers {} != requested {}", headers.len(), fetch)));
                    }
                    // The first header needs to be the head, validate against the checkpoint
                    // and request. If only 1 header was returned, make sure there's no pivot
                    // or there was not one requested.
                    let head = headers[0].clone();
                    if (mode == SyncMode::FAST_SYNC || mode == SyncMode::LIGHT_SYNC) && header_number(&head) < self.checkpoint {
                        return Err(Error::wrap(ErrKind::UnsyncedPeer, format!("remote head {} below checkpoint {}", head.number, self.checkpoint)));
                    }
                    if headers.len() == 1 {
                        if mode == SyncMode::FAST_SYNC && header_number(&head) > FS_MIN_FULL_BLOCKS {
                            return Err(Error::wrap(ErrKind::BadPeer, "no pivot included along head header"));
                        }
                        quorum_log::debug!("Remote head identified, no pivot", "peer" => short(&p.id), "number" => head.number.to_string(), "hash" => format!("{:x}", head.hash()));
                        return Ok((head, None));
                    }
                    // At this point we have 2 headers in total and the first is the validated
                    // head of the chian. Check the pivot number and return,
                    let pivot = headers[1].clone();
                    if header_number(&pivot) != header_number(&head).wrapping_sub(FS_MIN_FULL_BLOCKS) {
                        return Err(Error::wrap(ErrKind::InvalidChain, format!("remote pivot {} != requested {}", pivot.number, header_number(&head).wrapping_sub(FS_MIN_FULL_BLOCKS))));
                    }
                    return Ok((head, Some(pivot)));
                }
                _ = &mut timeout => {
                    quorum_log::debug!("Waiting for head header timed out", "peer" => short(&p.id), "elapsed" => format!("{ttl:?}"));
                    return Err(Error::new(ErrKind::Timeout));
                }
                _ = self.recv_body() => {}
                _ = self.recv_receipt() => {
                    // Out of bounds delivery, ignore
                }
            }
        }
    }

    async fn recv_header(&self) -> Option<DataPack> {
        self.header_rx.lock().await.recv().await
    }

    async fn recv_body(&self) -> Option<DataPack> {
        self.body_rx.lock().await.recv().await
    }

    async fn recv_receipt(&self) -> Option<DataPack> {
        self.receipt_rx.lock().await.recv().await
    }

    /// Go `findAncestor`: tries to locate the common ancestor link of the local chain and a
    /// remote peers blockchain. In the general case when our node was in sync and on the
    /// correct chain, checking the top N links should already get us a match. In the rare
    /// scenario when we ended up on a long reorganisation (i.e. none of the head links
    /// match), we do a binary search to find the common ancestor.
    async fn find_ancestor(&self, p: &Arc<PeerConnection>, remote_header: &Arc<Header>) -> Result<u64> {
        // Figure out the valid ancestor range to prevent rewrite attacks
        let mut floor: i64 = -1;
        let remote_height = header_number(remote_header);
        let mode = self.get_mode();
        let local_height = match mode {
            SyncMode::FULL_SYNC => self.blockchain.current_block().number_u64(),
            SyncMode::FAST_SYNC => self.blockchain.current_fast_block().number_u64(),
            _ => header_number(&self.blockchain.current_header()),
        };
        quorum_log::debug!("Looking for common ancestor", "peer" => short(&p.id), "local" => local_height, "remote" => remote_height);

        // Recap floor value for binary search
        let max_fork_ancestry = if mode == SyncMode::LIGHT_SYNC { LIGHT_MAX_FORK_ANCESTRY } else { self.full_max_fork_ancestry };
        if local_height >= max_fork_ancestry {
            // We're above the max reorg threshold, find the earliest fork point
            floor = (local_height - max_fork_ancestry) as i64;
        }
        match self.find_ancestor_span_search(p, mode, remote_height, local_height, floor).await {
            Ok(a) => return Ok(a),
            // If the error returned does not reflect that a common ancestor was not found,
            // return it. If the error reflects that a common ancestor was not found,
            // continue to binary search, where the error value will be reassigned.
            Err(e) if !e.is(ErrKind::NoAncestorFound) => return Err(e),
            Err(_) => {}
        }
        self.find_ancestor_binary_search(p, mode, remote_height, floor).await
    }

    fn is_known(&self, mode: SyncMode, h: &Hash, n: u64) -> bool {
        match mode {
            SyncMode::FULL_SYNC => self.blockchain.has_block(h, n),
            SyncMode::FAST_SYNC => self.blockchain.has_fast_block(h, n),
            _ => self.blockchain.has_header(h, n),
        }
    }

    async fn find_ancestor_span_search(&self, p: &Arc<PeerConnection>, mode: SyncMode, remote_height: u64, local_height: u64, floor: i64) -> Result<u64> {
        let (from, count, skip, max) = calculate_request_span(remote_height, local_height);

        quorum_log::trace!("Span searching for common ancestor", "peer" => short(&p.id), "count" => count, "from" => from, "skip" => skip);
        self.spawn_request(p, move |peer| async move {
            let _ = peer.request_headers_by_number(from as u64, count, skip, false).await;
        });

        // Wait for the remote response to the head fetch
        let (mut number, mut hash) = (0u64, Hash::default());

        let ttl = self.request_ttl();
        let cancel = self.cancel_signal();
        let timeout = sleep(ttl);
        tokio::pin!(timeout);

        let mut finished = false;
        while !finished {
            tokio::select! {
                _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                packet = self.recv_header() => {
                    let Some(packet) = packet else { return Err(Error::new(ErrKind::Canceled)) };
                    // Discard anything not from the origin peer
                    if packet.peer_id() != p.id {
                        quorum_log::debug!("Received headers from incorrect peer", "peer" => packet.peer_id());
                        continue;
                    }
                    // Make sure the peer actually gave something valid
                    let DataPack::Headers { headers, .. } = packet else { unreachable!() };
                    if headers.is_empty() {
                        quorum_log::warn!("Empty head header set", "peer" => short(&p.id));
                        return Err(Error::new(ErrKind::EmptyHeaderSet));
                    }
                    // Make sure the peer's reply conforms to the request
                    for (i, header) in headers.iter().enumerate() {
                        let expect_number = from + i as i64 * (skip as i64 + 1);
                        let number = header.number.as_limbs()[0] as i64;
                        if number != expect_number {
                            quorum_log::warn!("Head headers broke chain ordering", "peer" => short(&p.id), "index" => i, "requested" => expect_number, "received" => number);
                            return Err(Error::wrap(ErrKind::InvalidChain, "head headers broke chain ordering"));
                        }
                    }
                    // Check if a common ancestor was found
                    finished = true;
                    for header in headers.iter().rev() {
                        let n = header_number(header);
                        // Skip any headers that underflow/overflow our requested set
                        if (n as i64) < from || n > max {
                            continue;
                        }
                        // Otherwise check if we already know the header or not
                        let h = header.hash();
                        if self.is_known(mode, &h, n) {
                            number = n;
                            hash = h;
                            break;
                        }
                    }
                }
                _ = &mut timeout => {
                    quorum_log::debug!("Waiting for head header timed out", "peer" => short(&p.id), "elapsed" => format!("{ttl:?}"));
                    return Err(Error::new(ErrKind::Timeout));
                }
                _ = self.recv_body() => {}
                _ = self.recv_receipt() => {
                    // Out of bounds delivery, ignore
                }
            }
        }
        // If the head fetch already found an ancestor, return
        if hash != Hash::default() {
            if number as i64 <= floor {
                quorum_log::warn!("Ancestor below allowance", "peer" => short(&p.id), "number" => number, "hash" => format!("{hash:x}"), "allowance" => floor);
                return Err(Error::new(ErrKind::InvalidAncestor));
            }
            quorum_log::debug!("Found common ancestor", "peer" => short(&p.id), "number" => number, "hash" => format!("{hash:x}"));
            return Ok(number);
        }
        Err(Error::new(ErrKind::NoAncestorFound))
    }

    async fn find_ancestor_binary_search(&self, p: &Arc<PeerConnection>, mode: SyncMode, remote_height: u64, floor: i64) -> Result<u64> {
        let mut hash = Hash::default();

        // Ancestor not found, we need to binary search over our chain
        let (mut start, mut end) = (0u64, remote_height);
        if floor > 0 {
            start = floor as u64;
        }
        quorum_log::trace!("Binary searching for common ancestor", "peer" => short(&p.id), "start" => start, "end" => end);

        let cancel = self.cancel_signal();
        while start + 1 < end {
            // Split our chain interval in two, and request the hash to cross check
            let check = (start + end) / 2;

            let ttl = self.request_ttl();
            let timeout = sleep(ttl);
            tokio::pin!(timeout);

            self.spawn_request(p, move |peer| async move {
                let _ = peer.request_headers_by_number(check, 1, 0, false).await;
            });

            // Wait until a reply arrives to this request
            let mut arrived = false;
            while !arrived {
                tokio::select! {
                    _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                    packet = self.recv_header() => {
                        let Some(packet) = packet else { return Err(Error::new(ErrKind::Canceled)) };
                        // Discard anything not from the origin peer
                        if packet.peer_id() != p.id {
                            quorum_log::debug!("Received headers from incorrect peer", "peer" => packet.peer_id());
                            continue;
                        }
                        // Make sure the peer actually gave something valid
                        let DataPack::Headers { headers, .. } = packet else { unreachable!() };
                        if headers.len() != 1 {
                            quorum_log::warn!("Multiple headers for single request", "peer" => short(&p.id), "headers" => headers.len());
                            return Err(Error::wrap(ErrKind::BadPeer, format!("multiple headers ({}) for single request", headers.len())));
                        }
                        arrived = true;

                        // Modify the search interval based on the response
                        let h = headers[0].hash();
                        let n = header_number(&headers[0]);
                        if !self.is_known(mode, &h, n) {
                            end = check;
                            continue;
                        }
                        // Independent of sync mode, header surely exists
                        let header = self.blockchain.get_header_by_hash(&h).expect("known header exists");
                        if header_number(&header) != check {
                            quorum_log::warn!("Received non requested header", "peer" => short(&p.id), "number" => header.number.to_string(), "hash" => format!("{:x}", header.hash()), "request" => check);
                            return Err(Error::wrap(ErrKind::BadPeer, format!("non-requested header ({})", header.number)));
                        }
                        start = check;
                        hash = h;
                    }
                    _ = &mut timeout => {
                        quorum_log::debug!("Waiting for search header timed out", "peer" => short(&p.id), "elapsed" => format!("{ttl:?}"));
                        return Err(Error::new(ErrKind::Timeout));
                    }
                    _ = self.recv_body() => {}
                    _ = self.recv_receipt() => {
                        // Out of bounds delivery, ignore
                    }
                }
            }
        }
        // Ensure valid ancestry and return
        if start as i64 <= floor {
            quorum_log::warn!("Ancestor below allowance", "peer" => short(&p.id), "number" => start, "hash" => format!("{hash:x}"), "allowance" => floor);
            return Err(Error::new(ErrKind::InvalidAncestor));
        }
        quorum_log::debug!("Found common ancestor", "peer" => short(&p.id), "number" => start, "hash" => format!("{hash:x}"));
        Ok(start)
    }

    /// Go `fetchHeaders`: keeps retrieving headers concurrently from the number requested,
    /// until no more are returned, potentially throttling on the way. To facilitate
    /// concurrency but still protect against malicious nodes sending bad headers, we
    /// construct a header chain skeleton using the "origin" peer we are syncing with, and
    /// fill in the missing headers using anyone else. Headers from other peers are only
    /// accepted if they map cleanly to the skeleton. If no one can fill in the skeleton - not
    /// even the origin peer - it's assumed invalid and the origin is dropped.
    async fn fetch_headers(self: &Arc<Self>, p: &Arc<PeerConnection>, mut from: u64) -> Result<()> {
        quorum_log::debug!("Directing header downloads", "peer" => short(&p.id), "origin" => from);
        let _done = scopeguard({
            let id = p.id.clone();
            move || quorum_log::debug!("Header download terminated", "peer" => short(&id))
        });

        // Create a timeout timer, and the associated header fetcher
        let mut skeleton = true; // Skeleton assembly phase or finishing up
        let mut pivoting = false; // Whether the next request is pivot verification
        let mut request: Instant; // time of the last skeleton fetch request
        let mut timeout = Timer::stopped(); // timer to dump a non-responsive active peer
        let mut ttl;
        let cancel = self.cancel_signal();

        macro_rules! get_headers {
            ($from:expr) => {{
                let from: u64 = $from;
                request = Instant::now();
                ttl = self.request_ttl();
                timeout.reset(ttl);
                if skeleton {
                    quorum_log::trace!("Fetching skeleton headers", "peer" => short(&p.id), "count" => MAX_HEADER_FETCH, "from" => from);
                    self.spawn_request(p, move |peer| async move {
                        let _ = peer.request_headers_by_number(from + MAX_HEADER_FETCH as u64 - 1, MAX_SKELETON_SIZE, MAX_HEADER_FETCH - 1, false).await;
                    });
                } else {
                    quorum_log::trace!("Fetching full headers", "peer" => short(&p.id), "count" => MAX_HEADER_FETCH, "from" => from);
                    self.spawn_request(p, move |peer| async move {
                        let _ = peer.request_headers_by_number(from, MAX_HEADER_FETCH, 0, false).await;
                    });
                }
            }};
        }
        macro_rules! get_next_pivot {
            () => {{
                pivoting = true;
                request = Instant::now();
                ttl = self.request_ttl();
                timeout.reset(ttl);

                let pivot = self.pivot_number();
                quorum_log::trace!("Fetching next pivot header", "peer" => short(&p.id), "number" => pivot + FS_MIN_FULL_BLOCKS);
                self.spawn_request(p, move |peer| async move {
                    let _ = peer.request_headers_by_number(pivot + FS_MIN_FULL_BLOCKS, 2, (FS_MIN_FULL_BLOCKS - 9) as usize, false).await; // move +64 when it's 2x64-8 deep
                });
            }};
        }
        // Start pulling the header chain skeleton until all is done
        let ancestor = from;
        get_headers!(from);

        let mode = self.get_mode();
        loop {
            tokio::select! {
                _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                packet = self.recv_header() => {
                    let Some(packet) = packet else { return Err(Error::new(ErrKind::Canceled)) };
                    // Make sure the active peer is giving us the skeleton headers
                    if packet.peer_id() != p.id {
                        quorum_log::debug!("Received skeleton from incorrect peer", "peer" => packet.peer_id());
                        continue;
                    }
                    metrics().header_req.update_since(request);
                    timeout.stop();

                    // If the pivot is being checked, move if it became stale and run the real retrieval
                    let pivot: u64 = self.pivot_number();

                    if pivoting {
                        if packet.items() == 2 {
                            // Retrieve the headers and do some sanity checks, just in case
                            let DataPack::Headers { headers, .. } = &packet else { unreachable!() };
                            let (have, want) = (header_number(&headers[0]), pivot + FS_MIN_FULL_BLOCKS);
                            if have != want {
                                quorum_log::warn!("Peer sent invalid next pivot", "have" => have, "want" => want);
                                return Err(Error::wrap(ErrKind::InvalidChain, format!("next pivot number {have} != requested {want}")));
                            }
                            let (have, want) = (header_number(&headers[1]), pivot + 2 * FS_MIN_FULL_BLOCKS - 8);
                            if have != want {
                                quorum_log::warn!("Peer sent invalid pivot confirmer", "have" => have, "want" => want);
                                return Err(Error::wrap(ErrKind::InvalidChain, format!("next pivot confirmer number {have} != requested {want}")));
                            }
                            quorum_log::warn!("Pivot seemingly stale, moving", "old" => pivot, "new" => headers[0].number.to_string());
                            let new_pivot = header_number(&headers[0]);
                            *self.pivot_header.write().unwrap() = Some(headers[0].clone());

                            // Write out the pivot into the database so a rollback beyond it
                            // will reenable fast sync and update the state root that the
                            // state syncer will be downloading.
                            rawdb::write_last_pivot_number(&*self.state_db, new_pivot);
                        }
                        pivoting = false;
                        get_headers!(from);
                        continue;
                    }
                    // If the skeleton's finished, pull any remaining head headers directly
                    // from the origin
                    if skeleton && packet.items() == 0 {
                        skeleton = false;
                        get_headers!(from);
                        continue;
                    }
                    // If no more headers are inbound, notify the content fetchers and return
                    if packet.items() == 0 {
                        // Don't abort header fetches while the pivot is downloading
                        if self.committed.load(Ordering::SeqCst) == 0 && pivot <= from {
                            quorum_log::debug!("No headers, waiting for pivot commit", "peer" => short(&p.id));
                            tokio::select! {
                                _ = sleep(FS_HEADER_CONT_CHECK) => {
                                    get_headers!(from);
                                    continue;
                                }
                                _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                            }
                        }
                        // Pivot done (or not in fast sync) and no more headers, terminate the process
                        quorum_log::debug!("No more headers available", "peer" => short(&p.id));
                        tokio::select! {
                            r = self.header_proc_tx.send(Vec::new()) => {
                                let _ = r;
                                return Ok(());
                            }
                            _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                        }
                    }
                    let DataPack::Headers { headers, .. } = packet else { unreachable!() };
                    let mut headers = headers;

                    // If we received a skeleton batch, resolve internals concurrently
                    if skeleton {
                        let (filled, proced, err) = self.fill_header_skeleton(from, headers).await;
                        if let Some(err) = err {
                            quorum_log::debug!("Skeleton chain invalid", "peer" => short(&p.id), "err" => err.to_string());
                            return Err(Error::wrap(ErrKind::InvalidChain, err));
                        }
                        headers = filled.into_iter().skip(proced).map(|h| h.expect("filled header")).collect();
                        from += proced as u64;
                    } else {
                        // If we're closing in on the chain head, but haven't yet reached it,
                        // delay the last few headers so mini reorgs on the head don't cause
                        // invalid hash chain errors.
                        let n = headers.len();
                        if n > 0 {
                            // Retrieve the current head we're at
                            let mut head = if mode == SyncMode::LIGHT_SYNC {
                                header_number(&self.blockchain.current_header())
                            } else {
                                let mut head = self.blockchain.current_fast_block().number_u64();
                                let full = self.blockchain.current_block().number_u64();
                                if head < full {
                                    head = full;
                                }
                                head
                            };
                            // If the head is below the common ancestor, we're actually
                            // deduplicating already existing chain segments, so use the
                            // ancestor as the fake head. Otherwise we might end up delaying
                            // header deliveries pointlessly.
                            if head < ancestor {
                                head = ancestor;
                            }
                            // If the head is way older than this batch, delay the last few headers
                            if head + REORG_PROT_THRESHOLD < header_number(&headers[n - 1]) {
                                let delay = REORG_PROT_HEADER_DELAY.min(n);
                                headers.truncate(n - delay);
                            }
                        }
                    }
                    // Insert all the new headers and fetch the next batch
                    if !headers.is_empty() {
                        quorum_log::trace!("Scheduling new headers", "peer" => short(&p.id), "count" => headers.len(), "from" => from);
                        let count = headers.len() as u64;
                        tokio::select! {
                            _ = self.header_proc_tx.send(headers) => {}
                            _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                        }
                        from += count;

                        // If we're still skeleton filling fast sync, check pivot staleness
                        // before continuing to the next skeleton filling
                        if skeleton && pivot > 0 {
                            get_next_pivot!();
                        } else {
                            get_headers!(from);
                        }
                    } else {
                        // No headers delivered, or all of them being delayed, sleep a bit and retry
                        quorum_log::trace!("All headers delayed, waiting", "peer" => short(&p.id));
                        tokio::select! {
                            _ = sleep(FS_HEADER_CONT_CHECK) => {
                                get_headers!(from);
                                continue;
                            }
                            _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                        }
                    }
                }
                _ = timeout.fired() => {
                    let Some(drop) = &self.drop_peer else {
                        // The dropPeer method is nil when `--copydb` is used for a local copy.
                        // Timeouts can occur if e.g. compaction hits at the wrong time, and can be ignored
                        quorum_log::warn!("Downloader wants to drop peer, but peerdrop-function is not set", "peer" => p.id.as_str());
                        timeout.stop();
                        continue;
                    };
                    // Header retrieval timed out, consider the peer bad and drop
                    quorum_log::debug!("Header request timed out", "peer" => short(&p.id), "elapsed" => format!("{ttl:?}"));
                    metrics().header_timeout.mark(1);
                    drop(&p.id);

                    // Finish the sync gracefully instead of dumping the gathered data though
                    for ch in [&self.body_wake_tx, &self.receipt_wake_tx] {
                        tokio::select! {
                            _ = ch.send(false) => {}
                            _ = cancel.wait() => {}
                        }
                    }
                    tokio::select! {
                        _ = self.header_proc_tx.send(Vec::new()) => {}
                        _ = cancel.wait() => {}
                    }
                    return Err(Error::wrap(ErrKind::BadPeer, "header request timed out"));
                }
            }
        }
    }

    /// Go `fillHeaderSkeleton`: concurrently retrieves headers from all our available peers
    /// and maps them to the provided skeleton header chain.
    ///
    /// Any partial results from the beginning of the skeleton is (if possible) forwarded
    /// immediately to the header processor to keep the rest of the pipeline full even in the
    /// case of header stalls.
    ///
    /// Returns the entire filled skeleton and also the number of headers already forwarded
    /// for processing.
    async fn fill_header_skeleton(self: &Arc<Self>, from: u64, skeleton: Vec<Arc<Header>>) -> (Vec<Option<Arc<Header>>>, usize, Option<Error>) {
        quorum_log::debug!("Filling up skeleton", "from" => from);
        let cont_rx = self.queue.schedule_skeleton(from, &skeleton);

        let err = self.fetch_parts(Part::Headers, tokio::sync::Mutex::new(cont_rx)).await.err();

        quorum_log::debug!("Skeleton fill terminated", "err" => err.as_ref().map(|e| e.to_string()).unwrap_or_else(|| "<nil>".into()));

        let (filled, proced) = self.queue.retrieve_headers();
        (filled, proced, err)
    }

    /// Go `fetchBodies`: iteratively downloads the scheduled block bodies, taking any
    /// available peers, reserving a chunk of blocks for each, waiting for delivery and also
    /// periodically checking for timeouts.
    async fn fetch_bodies(self: &Arc<Self>, from: u64) -> Result<()> {
        quorum_log::debug!("Downloading block bodies", "origin" => from);
        let r = self.fetch_parts_wake(Part::Bodies).await;
        quorum_log::debug!("Block body download terminated", "err" => r.as_ref().err().map(|e| e.to_string()).unwrap_or_else(|| "<nil>".into()));
        r
    }

    /// Go `fetchReceipts`: iteratively downloads the scheduled block receipts, taking any
    /// available peers, reserving a chunk of receipts for each, waiting for delivery and also
    /// periodically checking for timeouts.
    async fn fetch_receipts(self: &Arc<Self>, from: u64) -> Result<()> {
        quorum_log::debug!("Downloading transaction receipts", "origin" => from);
        let r = self.fetch_parts_wake(Part::Receipts).await;
        quorum_log::debug!("Transaction receipt download terminated", "err" => r.as_ref().err().map(|e| e.to_string()).unwrap_or_else(|| "<nil>".into()));
        r
    }

    async fn fetch_parts_wake(self: &Arc<Self>, part: Part) -> Result<()> {
        // The wake channels are owned by the downloader; borrow the receiver for the run.
        let wake = match part {
            Part::Bodies => &self.body_wake_rx,
            Part::Receipts => &self.receipt_wake_rx,
            Part::Headers => unreachable!("headers use the skeleton's own continuation channel"),
        };
        self.fetch_parts_with(part, wake).await
    }

    async fn fetch_parts(self: &Arc<Self>, part: Part, wake: tokio::sync::Mutex<mpsc::Receiver<bool>>) -> Result<()> {
        self.fetch_parts_with(part, &wake).await
    }

    fn delivery_rx(&self, part: Part) -> &tokio::sync::Mutex<mpsc::Receiver<DataPack>> {
        match part {
            Part::Headers => &self.header_rx,
            Part::Bodies => &self.body_rx,
            Part::Receipts => &self.receipt_rx,
        }
    }

    /// Go `fetchParts`: iteratively downloads scheduled block parts, taking any available
    /// peers, reserving a chunk of fetch requests for each, waiting for delivery and also
    /// periodically checking for timeouts.
    ///
    /// As the scheduling/timeout logic mostly is the same for all downloaded data types, this
    /// method is used by each for data gathering and is parameterised by the `part` for the
    /// slight differences between processing them. `wake` is the notification channel for
    /// waking the fetcher when new tasks are available (or sync completed).
    async fn fetch_parts_with(self: &Arc<Self>, part: Part, wake: &tokio::sync::Mutex<mpsc::Receiver<bool>>) -> Result<()> {
        let kind = part.kind();
        let cancel = self.cancel_signal();
        // Create a ticker to detect expired retrieval tasks
        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        // Prepare the queue and fetch block parts until the block header fetcher's done
        let mut finished = false;
        let delivery = self.delivery_rx(part);
        loop {
            tokio::select! {
                _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),

                packet = async { delivery.lock().await.recv().await } => {
                    let Some(packet) = packet else { return Err(Error::new(ErrKind::Canceled)) };
                    let delivery_time = Instant::now();
                    // If the peer was previously banned and failed to deliver its pack in a
                    // reasonable time frame, ignore its message.
                    if let Some(peer) = self.peers.peer(packet.peer_id()) {
                        // Deliver the received chunk of data and check chain validity
                        let (accepted, err) = self.deliver_pack(part, &packet);
                        if matches!(&err, Some(e) if e.is(ErrKind::InvalidChain)) {
                            return Err(err.unwrap());
                        }
                        // Unless a peer delivered something completely else than requested
                        // (usually caused by a timed out request which came through in the
                        // end), set it to idle. If the delivery's stale, the peer should have
                        // already been idled.
                        if !matches!(&err, Some(e) if e.is(ErrKind::StaleDelivery)) {
                            self.set_idle(part, &peer, accepted, delivery_time);
                        }
                        // Issue a log to the user to see what's going on
                        match &err {
                            None if packet.items() == 0 => quorum_log::trace!("Requested data not delivered", "peer" => short(&peer.id), "type" => kind),
                            None => quorum_log::trace!("Delivered new batch of data", "peer" => short(&peer.id), "type" => kind, "count" => packet.stats()),
                            Some(e) => quorum_log::debug!("Failed to deliver retrieved data", "peer" => short(&peer.id), "type" => kind, "err" => e.to_string()),
                        }
                    }
                    // Blocks assembled, try to update the progress
                }

                cont = async { wake.lock().await.recv().await } => {
                    // The header fetcher sent a continuation flag, check if it's done
                    if cont == Some(false) {
                        finished = true;
                    }
                    // Headers arrive, try to update the progress
                }

                _ = ticker.tick() => {
                    // Sanity check update the progress
                }
            }
            // Short circuit if we lost all our peers
            if self.peers.is_empty() {
                return Err(Error::new(ErrKind::NoPeers));
            }
            // Check for fetch request timeouts and demote the responsible peers
            for (pid, fails) in self.expire(part) {
                if let Some(peer) = self.peers.peer(&pid) {
                    // If a lot of retrieval elements expired, we might have overestimated the
                    // remote peer or perhaps ourselves. Only reset to minimal throughput but
                    // don't drop just yet. If even the minimal times out that sync wise we
                    // need to get rid of the peer.
                    //
                    // The reason the minimum threshold is 2 is because the downloader tries
                    // to estimate the bandwidth and latency of a peer separately, which
                    // requires pushing the measures capacity a bit and seeing how response
                    // times reacts, to it always requests one more than the minimum (i.e. min 2).
                    if fails > 2 {
                        quorum_log::trace!("Data delivery timed out", "peer" => short(&peer.id), "type" => kind);
                        self.set_idle(part, &peer, 0, Instant::now());
                    } else {
                        quorum_log::debug!("Stalling delivery, dropping", "peer" => short(&peer.id), "type" => kind);

                        match &self.drop_peer {
                            // The dropPeer method is nil when `--copydb` is used for a local
                            // copy. Timeouts can occur if e.g. compaction hits at the wrong
                            // time, and can be ignored
                            None => quorum_log::warn!("Downloader wants to drop peer, but peerdrop-function is not set", "peer" => pid.as_str()),
                            Some(drop) => {
                                drop(&pid);

                                // If this peer was the master peer, abort sync immediately
                                let master = self.cancel.lock().unwrap().peer == pid;
                                if master {
                                    self.cancel();
                                    return Err(Error::new(ErrKind::Timeout));
                                }
                            }
                        }
                    }
                }
            }
            // If there's nothing more to fetch, wait or terminate
            if self.pending(part) == 0 {
                if !self.in_flight(part) && finished {
                    quorum_log::debug!("Data fetching completed", "type" => kind);
                    return Ok(());
                }
                continue;
            }
            // Send a download request to all idle peers, until throttled
            let (mut progressed, mut throttled, mut running) = (false, false, self.in_flight(part));
            let (idles, total) = self.idle_peers(part);
            let mut pend_count = self.pending(part);
            for peer in &idles {
                // Short circuit if throttling activated
                if throttled {
                    break;
                }
                // Short circuit if there is no more available task.
                pend_count = self.pending(part);
                if pend_count == 0 {
                    break;
                }
                // Reserve a chunk of fetches for a peer. A nil can mean either that no more
                // headers are available, or that the peer is known not to have them.
                let (request, progress, throttle) = self.reserve(part, peer);
                if progress {
                    progressed = true;
                }
                if throttle {
                    throttled = true;
                    metrics().throttle.inc(1);
                }
                let Some(request) = request else { continue };
                if request.from > 0 {
                    quorum_log::trace!("Requesting new batch of data", "peer" => short(&peer.id), "type" => kind, "from" => request.from);
                } else {
                    quorum_log::trace!("Requesting new batch of data", "peer" => short(&peer.id), "type" => kind, "count" => request.headers.len(), "from" => request.headers[0].number.to_string());
                }
                // Fetch the chunk and make sure any errors return the hashes to the queue
                if let Err(e) = self.fetch(part, peer, &request) {
                    // Although we could try and make an attempt to fix this, this error
                    // really means that we've double allocated a fetch task to a peer. If
                    // that is the case, the internal state of the downloader and the queue
                    // is very wrong so better hard crash and note the error instead of
                    // silently accumulating into a much bigger issue.
                    panic!("{}: {} fetch assignment failed ({e})", peer.id, kind);
                }
                running = true;
            }
            // Make sure that we have peers available for fetching. If all peers have been
            // tried and all failed throw an error
            if !progressed && !throttled && !running && idles.len() == total && pend_count > 0 {
                return Err(Error::new(ErrKind::PeersUnavailable));
            }
        }
    }

    /// The `deliver` callback of `fetchParts`.
    fn deliver_pack(&self, part: Part, packet: &DataPack) -> (usize, Option<Error>) {
        let r = match (part, packet) {
            (Part::Headers, DataPack::Headers { peer_id, headers }) => self.queue.deliver_headers(peer_id, headers, &self.header_proc_tx).map_err(|e| (0, e)),
            (Part::Bodies, DataPack::Bodies { peer_id, transactions, uncles }) => self.queue.deliver_bodies(peer_id, transactions, uncles),
            (Part::Receipts, DataPack::Receipts { peer_id, receipts }) => self.queue.deliver_receipts(peer_id, receipts),
            _ => unreachable!("a pack of the wrong type was delivered"),
        };
        match r {
            Ok(n) => (n, None),
            Err((n, e)) => (n, Some(e)),
        }
    }

    fn expire(&self, part: Part) -> std::collections::HashMap<String, usize> {
        match part {
            Part::Headers => self.queue.expire_headers(self.request_ttl()),
            Part::Bodies => self.queue.expire_bodies(self.request_ttl()),
            Part::Receipts => self.queue.expire_receipts(self.request_ttl()),
        }
    }

    fn pending(&self, part: Part) -> usize {
        match part {
            Part::Headers => self.queue.pending_headers(),
            Part::Bodies => self.queue.pending_blocks(),
            Part::Receipts => self.queue.pending_receipts(),
        }
    }

    fn in_flight(&self, part: Part) -> bool {
        match part {
            Part::Headers => self.queue.in_flight_headers(),
            Part::Bodies => self.queue.in_flight_blocks(),
            Part::Receipts => self.queue.in_flight_receipts(),
        }
    }

    fn reserve(&self, part: Part, peer: &Arc<PeerConnection>) -> (Option<FetchRequest>, bool, bool) {
        match part {
            Part::Headers => (self.queue.reserve_headers(peer, peer.header_capacity(self.request_rtt())), false, false),
            Part::Bodies => self.queue.reserve_bodies(peer, peer.block_capacity(self.request_rtt())),
            Part::Receipts => self.queue.reserve_receipts(peer, peer.receipt_capacity(self.request_rtt())),
        }
    }

    fn fetch(&self, part: Part, peer: &Arc<PeerConnection>, req: &FetchRequest) -> Result<()> {
        match part {
            Part::Headers => peer.fetch_headers(req.from, MAX_HEADER_FETCH),
            Part::Bodies => peer.fetch_bodies(req),
            Part::Receipts => peer.fetch_receipts(req),
        }
    }

    fn idle_peers(&self, part: Part) -> (Vec<Arc<PeerConnection>>, usize) {
        match part {
            Part::Headers => self.peers.header_idle_peers(),
            Part::Bodies => self.peers.body_idle_peers(),
            Part::Receipts => self.peers.receipt_idle_peers(),
        }
    }

    fn set_idle(&self, part: Part, peer: &Arc<PeerConnection>, accepted: usize, t: Instant) {
        match part {
            Part::Headers => peer.set_headers_idle(accepted, t),
            Part::Bodies => peer.set_bodies_idle(accepted, t),
            Part::Receipts => peer.set_receipts_idle(accepted, t),
        }
    }

    /// Go `processHeaders`: takes batches of retrieved headers from an input channel and
    /// keeps processing and scheduling them into the header chain and downloader's queue
    /// until the stream ends or a failure occurs.
    async fn process_headers(self: &Arc<Self>, origin: u64, td: U256) -> Result<()> {
        // Keep a count of uncertain headers to roll back
        let mut rollback: u64 = 0; // Zero means no rollback (fine as you can't unroll the genesis)
        let mut rollback_err: Option<String> = None;
        let mode = self.get_mode();

        let res = self.process_headers_inner(origin, td, mode, &mut rollback, &mut rollback_err).await;
        if rollback > 0 {
            let last_header = header_number(&self.blockchain.current_header());
            let (last_fast_block, last_block) = (self.blockchain.current_fast_block().number_u64(), self.blockchain.current_block().number_u64());
            let bc = self.blockchain.clone();
            let target = rollback - 1; // -1 to target the parent of the first uncertain block
            let r = tokio::task::spawn_blocking(move || bc.set_head(target)).await.expect("set_head task");
            if let Err(e) = r {
                // We're already unwinding the stack, only print the error to make it more visible
                quorum_log::error!("Failed to roll back chain segment", "head" => target, "err" => e.to_string());
            }
            quorum_log::warn!(
                "Rolled back chain segment",
                "header" => format!("{}->{}", last_header, header_number(&self.blockchain.current_header())),
                "fast" => format!("{}->{}", last_fast_block, self.blockchain.current_fast_block().number_u64()),
                "block" => format!("{}->{}", last_block, self.blockchain.current_block().number_u64()),
                "reason" => rollback_err.unwrap_or_default()
            );
        }
        res
    }

    async fn process_headers_inner(self: &Arc<Self>, mut origin: u64, td: U256, mode: SyncMode, rollback: &mut u64, rollback_err: &mut Option<String>) -> Result<()> {
        // Wait for batches of headers to process
        let mut got_headers = false;
        let cancel = self.cancel_signal();

        loop {
            let headers = tokio::select! {
                _ = cancel.wait() => {
                    *rollback_err = Some(ErrKind::Canceled.text().to_string());
                    return Err(Error::new(ErrKind::Canceled));
                }
                h = async { self.header_proc_rx.lock().await.recv().await } => h.unwrap_or_default(),
            };
            // Terminate header processing if we synced up
            if headers.is_empty() {
                // Notify everyone that headers are fully processed
                for ch in [&self.body_wake_tx, &self.receipt_wake_tx] {
                    tokio::select! {
                        _ = ch.send(false) => {}
                        _ = cancel.wait() => {}
                    }
                }
                // If no headers were retrieved at all, the peer violated its TD promise that
                // it had a better chain compared to ours. The only exception is if its
                // promised blocks were already imported by other means (e.g. fetcher):
                //
                // R <remote peer>, L <local node>: Both at block 10
                // R: Mine block 11, and propagate it to L
                // L: Queue block 11 for import
                // L: Notice that R's head and TD increased compared to ours, start sync
                // L: Import of block 11 finishes
                // L: Sync begins, and finds common ancestor at 11
                // L: Request new headers up from 11 (R's TD was higher, it must have something)
                // R: Nothing to give
                if mode != SyncMode::LIGHT_SYNC {
                    let head = self.blockchain.current_block();
                    let local_td = self.blockchain.get_td(&head.hash(), head.number_u64()).unwrap_or_default();
                    if !got_headers && td > local_td {
                        return Err(Error::new(ErrKind::StallingPeer));
                    }
                }
                // If fast or light syncing, ensure promised headers are indeed delivered. This is
                // needed to detect scenarios where an attacker feeds a bad pivot and then
                // bails out of delivering the post-pivot blocks that would flag the invalid
                // content.
                //
                // This check cannot be executed "as is" for full imports, since blocks may
                // still be queued for processing when the header download completes. However,
                // as long as the peer gave us something useful, we're already happy/progressed
                // (above check).
                if mode == SyncMode::FAST_SYNC || mode == SyncMode::LIGHT_SYNC {
                    let head = self.blockchain.current_header();
                    if td > self.blockchain.get_td(&head.hash(), header_number(&head)).unwrap_or_default() {
                        return Err(Error::new(ErrKind::StallingPeer));
                    }
                }
                // Disable any rollback and return
                *rollback = 0;
                return Ok(());
            }
            // Otherwise split the chunk of headers into batches and process them
            got_headers = true;
            let mut headers = headers;
            while !headers.is_empty() {
                // Terminate if something failed in between processing chunks
                if cancel.is_fired() {
                    *rollback_err = Some(ErrKind::Canceled.text().to_string());
                    return Err(Error::new(ErrKind::Canceled));
                }
                // Select the next chunk of headers to import
                let limit = MAX_HEADERS_PROCESS.min(headers.len());
                let chunk: Vec<Arc<Header>> = headers[..limit].to_vec();

                // In case of header only syncing, validate the chunk immediately
                if mode == SyncMode::FAST_SYNC || mode == SyncMode::LIGHT_SYNC {
                    // If we're importing pure headers, verify based on their recentness
                    let pivot = self.pivot_number();

                    let mut frequency = FS_HEADER_CHECK_FREQUENCY;
                    if header_number(&chunk[chunk.len() - 1]) + FS_HEADER_FORCE_VERIFY > pivot {
                        frequency = 1;
                    }
                    let bc = self.blockchain.clone();
                    let c2 = chunk.clone();
                    let (n, res) = tokio::task::spawn_blocking(move || bc.insert_header_chain(&c2, frequency)).await.expect("insert_header_chain task");
                    if let Err(err) = res {
                        *rollback_err = Some(err.to_string());

                        // If some headers were inserted, track them as uncertain
                        if (mode == SyncMode::FAST_SYNC || frequency > 1) && n > 0 && *rollback == 0 {
                            *rollback = header_number(&chunk[0]);
                        }
                        let bad = &chunk[n.min(chunk.len() - 1)];
                        quorum_log::warn!("Invalid header encountered", "number" => bad.number.to_string(), "hash" => format!("{:x}", bad.hash()), "parent" => format!("{:x}", bad.parent_hash), "err" => err.to_string());
                        return Err(Error::wrap(ErrKind::InvalidChain, err));
                    }
                    // All verifications passed, track all headers within the alloted limits
                    if mode == SyncMode::FAST_SYNC {
                        let head = header_number(&chunk[chunk.len() - 1]);
                        if head.wrapping_sub(*rollback) > FS_HEADER_SAFETY_NET {
                            *rollback = head - FS_HEADER_SAFETY_NET;
                        } else {
                            *rollback = 1;
                        }
                    }
                }
                // Unless we're doing light chains, schedule the headers for associated
                // content retrieval
                if mode == SyncMode::FULL_SYNC || mode == SyncMode::FAST_SYNC || mode == SyncMode::BOUNDED_FULL_SYNC {
                    // If we've reached the allowed number of pending headers, stall a bit
                    while self.queue.pending_blocks() >= MAX_QUEUED_HEADERS || self.queue.pending_receipts() >= MAX_QUEUED_HEADERS {
                        tokio::select! {
                            _ = cancel.wait() => {
                                *rollback_err = Some(ErrKind::Canceled.text().to_string());
                                return Err(Error::new(ErrKind::Canceled));
                            }
                            _ = sleep(Duration::from_secs(1)) => {}
                        }
                    }
                    // Otherwise insert the headers for content retrieval
                    let inserts = self.queue.schedule(&chunk, origin);
                    if inserts.len() != chunk.len() {
                        *rollback_err = Some(format!("stale headers: len inserts {} len(chunk) {}", inserts.len(), chunk.len()));
                        return Err(Error::wrap(ErrKind::BadPeer, "stale headers"));
                    }
                }
                headers.drain(..limit);
                origin += limit as u64;
            }
            // Update the highest block number we know if a higher one is found.
            {
                let mut s = self.stats.write().unwrap();
                if s.chain_height < origin {
                    s.chain_height = origin - 1;
                }
            }
            // Signal the content downloaders of the availablility of new tasks
            for ch in [&self.body_wake_tx, &self.receipt_wake_tx] {
                let _ = ch.try_send(true);
            }
        }
    }

    /// Go `processFullSyncContent`: takes fetch results from the queue and imports them into
    /// the chain.
    async fn process_full_sync_content(self: &Arc<Self>) -> Result<()> {
        loop {
            let results = self.queue.results(true).await;
            if results.is_empty() {
                return Ok(());
            }
            self.import_block_results(results).await?;
        }
    }

    /// Go `processFastSyncContent`: takes fetch results from the queue and writes them to the
    /// database. It also controls the synchronisation of state nodes of the pivot block.
    async fn process_fast_sync_content(self: &Arc<Self>) -> Result<()> {
        // Start syncing state of the reported head block. This should get us most of the
        // state of the pivot block.
        let root = self.pivot_header.read().unwrap().as_ref().expect("pivot header set").root;
        let mut sync = self.sync_state(root).await;
        self.close_on_err(&sync);

        let r = self.fast_sync_content_loop(&mut sync).await;
        // The `sync` object is replaced every time the pivot moves; cancel the very last
        // active one (Go's deferred closure)
        let _ = sync.cancel().await;
        r
    }

    /// Go's `closeOnErr` closure: wakes up `Results` when the state sync failed.
    fn close_on_err(self: &Arc<Self>, s: &Arc<StateSync>) {
        let (this, s) = (self.clone(), s.clone());
        tokio::spawn(async move {
            if let Err(e) = s.wait().await {
                if !e.is(ErrKind::CancelStateFetch) && !e.is(ErrKind::Canceled) && !e.is(ErrKind::SnapCancelled) {
                    this.queue.close(); // wake up Results
                }
            }
        });
    }

    async fn fast_sync_content_loop(self: &Arc<Self>, sync: &mut Arc<StateSync>) -> Result<()> {
        // To cater for moving pivot points, track the pivot block and subsequently accumulated
        // download results separately.
        let mut old_pivot: Option<Arc<FetchResult>> = None; // Locked in pivot block, might change eventually
        let mut old_tail: Vec<Arc<FetchResult>> = Vec::new(); // Downloaded content after the pivot
        loop {
            // Wait for the next batch of downloaded data to be available, and if the pivot
            // block became stale, move the goalpost
            let mut results = self.queue.results(old_pivot.is_none()).await; // Block if we're not monitoring pivot staleness
            if results.is_empty() {
                // If pivot sync is done, stop
                if old_pivot.is_none() {
                    return sync.cancel().await;
                }
                // If sync failed, stop
                if self.cancel_signal().is_fired() {
                    let _ = sync.cancel().await;
                    return Err(Error::new(ErrKind::Canceled));
                }
            }
            // If we haven't downloaded the pivot block yet, check pivot staleness
            // notifications from the header downloader
            let mut pivot = self.pivot_header.read().unwrap().clone().expect("pivot header set");

            if old_pivot.is_none() {
                if pivot.root != sync.root {
                    let _ = sync.cancel().await;
                    *sync = self.sync_state(pivot.root).await;
                    self.close_on_err(sync);
                }
            } else {
                let mut all = vec![old_pivot.clone().unwrap()];
                all.extend(old_tail.iter().cloned());
                all.extend(results);
                results = all;
            }
            // Split around the pivot block and process the two sides via fast/full sync
            if self.committed.load(Ordering::SeqCst) == 0 {
                let latest = results[results.len() - 1].header.clone();
                // If the height is above the pivot block by 2 sets, it means the pivot become
                // stale in the network and it was garbage collected, move to a new pivot.
                //
                // Note, we have `reorgProtHeaderDelay` number of blocks withheld, Those need
                // to be taken into account, otherwise we're detecting the pivot move late
                // and will drop peers due to unavailable state!!!
                let height = header_number(&latest);
                if height + REORG_PROT_HEADER_DELAY as u64 >= header_number(&pivot) + 2 * FS_MIN_FULL_BLOCKS {
                    quorum_log::warn!("Pivot became stale, moving", "old" => header_number(&pivot), "new" => height - FS_MIN_FULL_BLOCKS + REORG_PROT_HEADER_DELAY as u64);
                    pivot = results[results.len() - 1 - FS_MIN_FULL_BLOCKS as usize + REORG_PROT_HEADER_DELAY].header.clone(); // must exist as lower old pivot is uncommitted

                    *self.pivot_header.write().unwrap() = Some(pivot.clone());

                    // Write out the pivot into the database so a rollback beyond it will
                    // reenable fast sync
                    rawdb::write_last_pivot_number(&*self.state_db, header_number(&pivot));
                }
            }
            let (p, before_p, after_p) = split_around_pivot(header_number(&pivot), results);
            self.commit_fast_sync_data(before_p, sync).await?;
            if let Some(p) = p {
                // If new pivot block found, cancel old state retrieval and restart
                if !old_pivot.as_ref().is_some_and(|o| Arc::ptr_eq(o, &p)) {
                    let _ = sync.cancel().await;
                    *sync = self.sync_state(p.header.root).await;
                    self.close_on_err(sync);
                    old_pivot = Some(p.clone());
                }
                // Wait for completion, occasionally checking for pivot staleness
                tokio::select! {
                    _ = sync.done.wait() => {
                        if let Some(e) = sync.err() {
                            return Err(e);
                        }
                        self.commit_pivot_block(&p).await?;
                        old_pivot = None;
                    }
                    _ = sleep(Duration::from_secs(1)) => {
                        old_tail = after_p;
                        continue;
                    }
                }
            }
            // Fast sync done, pivot commit done, full import
            self.import_block_results(after_p).await?;
        }
    }

    /// Go `commitFastSyncData`.
    async fn commit_fast_sync_data(self: &Arc<Self>, results: Vec<Arc<FetchResult>>, state_sync: &Arc<StateSync>) -> Result<()> {
        // Check for any early termination requests
        if results.is_empty() {
            return Ok(());
        }
        if self.quit.is_fired() {
            return Err(Error::new(ErrKind::CancelContentProcessing));
        }
        if state_sync.done.is_fired() {
            state_sync.wait().await?;
        }
        // Retrieve the a batch of results to import
        let (first, last) = (&results[0].header, &results[results.len() - 1].header);
        quorum_log::debug!(
            "Inserting fast-sync blocks",
            "items" => results.len(),
            "firstnum" => first.number.to_string(),
            "firsthash" => format!("{:x}", first.hash()),
            "lastnumn" => last.number.to_string(),
            "lasthash" => format!("{:x}", last.hash())
        );
        let (blocks, receipts) = fetch_results_to_blocks(&results);
        let (bc, limit) = (self.blockchain.clone(), self.ancient_limit.load(Ordering::SeqCst));
        let (index, res) = tokio::task::spawn_blocking(move || bc.insert_receipt_chain(&blocks, &receipts, limit)).await.expect("insert_receipt_chain task");
        if let Err(err) = res {
            let r = &results[index.min(results.len() - 1)];
            quorum_log::debug!("Downloaded item processing failed", "number" => r.header.number.to_string(), "hash" => format!("{:x}", r.header.hash()), "err" => err.to_string());
            return Err(Error::wrap(ErrKind::InvalidChain, err));
        }
        Ok(())
    }

    /// Go `commitPivotBlock`.
    async fn commit_pivot_block(self: &Arc<Self>, result: &Arc<FetchResult>) -> Result<()> {
        let (blocks, receipts) = fetch_results_to_blocks(std::slice::from_ref(result));
        let hash = blocks[0].hash();
        quorum_log::debug!("Committing fast sync pivot as new head", "number" => blocks[0].number_u64(), "hash" => format!("{hash:x}"));

        // Commit the pivot block as the new head, will require full sync from here on
        let (bc, limit) = (self.blockchain.clone(), self.ancient_limit.load(Ordering::SeqCst));
        let (_, res) = tokio::task::spawn_blocking(move || {
            let (_, r) = bc.insert_receipt_chain(&blocks, &receipts, limit);
            r?;
            bc.fast_sync_commit_head(&hash)
        })
        .await
        .map(|r| ((), r))
        .expect("commit pivot task");
        res.map_err(|e| Error::other(e.to_string()))?;
        self.committed.store(1, Ordering::SeqCst);

        // If we had a bloom filter for the state sync, deallocate it now. Note, we only
        // deallocate internally, but keep the empty wrapper. This ensures that if we do a
        // rollback after committing the pivot and restarting fast sync, we don't end up
        // using a nil bloom. Empty bloom is fine, it just returns that it does not have the
        // info we need, so reach down to the database instead.
        if let Some(b) = &self.state_bloom {
            b.close();
        }
        Ok(())
    }

    /// Go `importBlockResults`.
    async fn import_block_results(self: &Arc<Self>, results: Vec<Arc<FetchResult>>) -> Result<()> {
        // Check for any early termination requests
        if results.is_empty() {
            return Ok(());
        }
        if self.quit.is_fired() {
            return Err(Error::new(ErrKind::CancelContentProcessing));
        }
        // Retrieve the a batch of results to import
        let (first, last) = (&results[0].header, &results[results.len() - 1].header);
        quorum_log::debug!(
            "Inserting downloaded chain",
            "items" => results.len(),
            "firstnum" => first.number.to_string(),
            "firsthash" => format!("{:x}", first.hash()),
            "lastnum" => last.number.to_string(),
            "lasthash" => format!("{:x}", last.hash())
        );
        let blocks: Vec<Arc<Block>> = results
            .iter()
            .map(|r| {
                let d = r.data.lock().unwrap();
                Arc::new(Block::new_with_header(&r.header).with_body(&d.transactions, &d.uncles))
            })
            .collect();
        let bc = self.blockchain.clone();
        let (index, res) = tokio::task::spawn_blocking(move || bc.insert_chain(&blocks)).await.expect("insert_chain task");
        if let Err(err) = res {
            if index < results.len() {
                quorum_log::debug!("Downloaded item processing failed", "number" => results[index].header.number.to_string(), "hash" => format!("{:x}", results[index].header.hash()), "err" => err.to_string());
            } else {
                // The InsertChain method in blockchain.go will sometimes return an
                // out-of-bounds index, when it needs to preprocess blocks to import a
                // sidechain. The importer will put together a new list of blocks to import,
                // which is a superset of the blocks delivered from the downloader, and the
                // indexing will be off.
                quorum_log::debug!("Downloaded item processing failed on sidechain import", "index" => index, "err" => err.to_string());
            }
            return Err(Error::wrap(ErrKind::InvalidChain, err));
        }
        Ok(())
    }

    /// Go `DeliverHeaders`: injects a new batch of block headers received from a remote node
    /// into the download schedule.
    pub async fn deliver_headers(&self, id: &str, headers: Vec<Arc<Header>>) -> Result<()> {
        self.deliver(&self.header_tx, DataPack::Headers { peer_id: id.to_string(), headers }, &*metrics().header_in, &*metrics().header_drop).await
    }

    /// Go `DeliverBodies`: injects a new batch of block bodies received from a remote node.
    pub async fn deliver_bodies(&self, id: &str, transactions: Vec<Vec<Arc<quorum_types::Transaction>>>, uncles: Vec<Vec<Header>>) -> Result<()> {
        self.deliver(&self.body_tx, DataPack::Bodies { peer_id: id.to_string(), transactions, uncles }, &*metrics().body_in, &*metrics().body_drop).await
    }

    /// Go `DeliverReceipts`: injects a new batch of receipts received from a remote node.
    pub async fn deliver_receipts(&self, id: &str, receipts: Vec<Vec<quorum_types::Receipt>>) -> Result<()> {
        self.deliver(&self.receipt_tx, DataPack::Receipts { peer_id: id.to_string(), receipts }, &*metrics().receipt_in, &*metrics().receipt_drop).await
    }

    /// Go `DeliverNodeData`: injects a new batch of node state data received from a remote
    /// node.
    pub async fn deliver_node_data(&self, id: &str, data: Vec<Vec<u8>>) -> Result<()> {
        self.deliver(&self.state_ch_tx, DataPack::States { peer_id: id.to_string(), states: data }, &*metrics().state_in, &*metrics().state_drop).await
    }

    /// Go `deliver`: injects a new batch of data received from a remote node.
    async fn deliver(&self, dest: &mpsc::Sender<DataPack>, packet: DataPack, in_meter: &dyn quorum_metrics::Meter, drop_meter: &dyn quorum_metrics::Meter) -> Result<()> {
        // Update the delivery metrics for both good and failed deliveries
        let items = packet.items();
        in_meter.mark(items as i64);
        // Deliver or abort if the sync is canceled while queuing
        let cancel = self.cancel.lock().unwrap().signal.clone();
        let r = match cancel {
            None => Err(Error::new(ErrKind::NoSyncActive)),
            Some(cancel) => tokio::select! {
                r = dest.send(packet) => r.map_err(|_| Error::new(ErrKind::NoSyncActive)),
                _ = cancel.wait() => Err(Error::new(ErrKind::NoSyncActive)),
            },
        };
        if r.is_err() {
            drop_meter.mark(items as i64);
        }
        r
    }

    /// Go `qosTuner`: the quality of service tuning loop that occasionally gathers the peer
    /// latency statistics and updates the estimated request round trip time.
    async fn qos_tuner(this: std::sync::Weak<Downloader>) {
        loop {
            let Some(d) = this.upgrade() else { return };
            // Retrieve the current median RTT and integrate into the previoust target RTT
            let rtt = ((1.0 - QOS_TUNING_IMPACT) * d.rtt_estimate.load(Ordering::SeqCst) as f64 + QOS_TUNING_IMPACT * d.peers.median_rtt().as_nanos() as f64) as u64;
            d.rtt_estimate.store(rtt, Ordering::SeqCst);

            // A new RTT cycle passed, increase our confidence in the estimated RTT
            let mut conf = d.rtt_confidence.load(Ordering::SeqCst);
            conf += (ONE_MILLION - conf) / 2;
            d.rtt_confidence.store(conf, Ordering::SeqCst);

            // Log the new QoS values and sleep until the next RTT
            quorum_log::debug!("Recalculated downloader QoS values", "rtt" => format!("{:?}", Duration::from_nanos(rtt)), "confidence" => conf as f64 / 1_000_000.0, "ttl" => format!("{:?}", d.request_ttl()));
            let quit = d.quit.clone();
            drop(d);
            tokio::select! {
                _ = quit.wait() => return,
                _ = sleep(Duration::from_nanos(rtt)) => {}
            }
        }
    }

    /// Go `qosReduceConfidence`: meant to be called when a new peer joins the downloader's
    /// peer set, needing to reduce the confidence we have in out QoS estimates.
    fn qos_reduce_confidence(&self) {
        // If we have a single peer, confidence is always 1
        let peers = self.peers.len() as u64;
        if peers == 0 {
            // Ensure peer connectivity races don't catch us off guard
            return;
        }
        if peers == 1 {
            self.rtt_confidence.store(ONE_MILLION, Ordering::SeqCst);
            return;
        }
        // If we have a ton of peers, don't drop confidence)
        if peers >= QOS_CONFIDENCE_CAP {
            return;
        }
        // Otherwise drop the confidence factor
        let mut conf = self.rtt_confidence.load(Ordering::SeqCst) * (peers - 1) / peers;
        if (conf as f64) / 1_000_000.0 < RTT_MIN_CONFIDENCE {
            conf = (RTT_MIN_CONFIDENCE * 1_000_000.0) as u64;
        }
        self.rtt_confidence.store(conf, Ordering::SeqCst);

        let rtt = Duration::from_nanos(self.rtt_estimate.load(Ordering::SeqCst));
        quorum_log::debug!("Relaxed downloader QoS values", "rtt" => format!("{rtt:?}"), "confidence" => conf as f64 / 1_000_000.0, "ttl" => format!("{:?}", self.request_ttl()));
    }

    /// Go `requestRTT`: the current target round trip time for a download request to
    /// complete in.
    ///
    /// Note, the returned RTT is .9 of the actually estimated RTT. The reason is that the
    /// downloader tries to adapt queries to the RTT, so multiple RTT values can be adapted
    /// to, but smaller ones are preferred (stabler download stream).
    pub fn request_rtt(&self) -> Duration {
        Duration::from_nanos(self.rtt_estimate.load(Ordering::SeqCst)) * 9 / 10
    }

    /// Go `requestTTL`: the current timeout allowance for a single download request to
    /// finish under.
    pub fn request_ttl(&self) -> Duration {
        let rtt = Duration::from_nanos(self.rtt_estimate.load(Ordering::SeqCst));
        let conf = self.rtt_confidence.load(Ordering::SeqCst) as f64 / 1_000_000.0;
        let ttl = Duration::from_nanos((TTL_SCALING as u64) * ((rtt.as_nanos() as f64 / conf) as u64));
        ttl.min(TTL_LIMIT)
    }

    // Extra downloader functionality for non-proof-of-work consensus

    /// Go `syncWithPeerUntil`: synchronizes with a peer, but only up to the provided hash.
    async fn sync_with_peer_until(self: &Arc<Self>, p: &Arc<PeerConnection>, hash: Hash, td: U256) -> Result<()> {
        self.events.send(Event::Start);
        let r = self.sync_with_peer_until_body(p, hash, td).await;
        match &r {
            Err(e) => {
                self.events.send(Event::Failed { err: e.to_string() });
            }
            // Raft syncWithPeerUntil never use the latest field in DoneEvent therefore post
            // empty DoneEvent only
            Ok(()) => {
                self.events.send(Event::Done { latest: None });
            }
        }
        r
    }

    async fn sync_with_peer_until_body(self: &Arc<Self>, p: &Arc<PeerConnection>, hash: Hash, td: U256) -> Result<()> {
        if p.version < 62 {
            return Err(Error::new(ErrKind::TooOld));
        }
        quorum_log::info!("Synchronising with the network", "id" => p.id.as_str(), "version" => p.version);
        let start = Instant::now();
        let _terminated = scopeguard(move || quorum_log::info!("Synchronisation terminated", "duration" => format!("{:?}", start.elapsed())));

        let frozen = self.state_db.ancients().unwrap_or(0);
        let local_height = self.blockchain.current_block().number_u64();

        // check if recovering state db and only ancient db is present in this case its
        // possible that local hash is not the latest as per raft wal. change header to
        // remote header
        let remote_header = if local_height == 0 && frozen > 0 {
            // statedb was removed and is being recovered now we trust the peer height and
            // sync upto that
            self.fetch_head(p).await?.0
        } else {
            self.fetch_header(p, hash).await?
        };
        let remote_height = header_number(&remote_header);

        {
            let mut s = self.stats.write().unwrap();
            if s.chain_height <= local_height || s.chain_origin > local_height {
                s.chain_origin = local_height;
            }
            s.chain_height = remote_height;
        }
        self.queue.prepare(local_height + 1, self.get_mode());

        let this = self.clone();
        let p1 = p.clone();
        let from = local_height + 1;
        let fetchers: Vec<FetcherFn> = vec![
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.fetch_bounded_headers(&p1, from, remote_height).await })
            }),
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.fetch_bodies(from).await })
            }),
            // Receipts are only retrieved during fast sync
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.fetch_receipts(from).await })
            }),
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.process_headers(from, td).await })
            }),
            // This must be added to clear the buffer of downloaded content as it's being filled
            Box::new({
                let this = this.clone();
                move || Box::pin(async move { this.process_full_sync_content().await })
            }),
        ];
        self.spawn_sync(fetchers).await
    }

    /// Go `fetchHeader`: fetches a single header from a peer.
    async fn fetch_header(&self, p: &Arc<PeerConnection>, hash: Hash) -> Result<Arc<Header>> {
        quorum_log::info!("retrieving remote chain height", "peer" => p.id.as_str());

        self.spawn_request(p, move |peer| async move {
            let _ = peer.request_headers_by_hash(hash, 1, 0, false).await;
        });

        let cancel = self.cancel_signal();
        let timeout = sleep(self.request_ttl());
        tokio::pin!(timeout);
        loop {
            tokio::select! {
                _ = cancel.wait() => return Err(Error::new(ErrKind::CancelBlockFetch)),
                packet = self.recv_header() => {
                    let Some(packet) = packet else { return Err(Error::new(ErrKind::CancelBlockFetch)) };
                    // Discard anything not from the origin peer
                    if packet.peer_id() != p.id {
                        quorum_log::info!("Received headers from incorrect peer", "peer id" => packet.peer_id());
                        continue;
                    }
                    // Make sure the peer actually gave something valid
                    let DataPack::Headers { headers, .. } = packet else { unreachable!() };
                    if headers.len() != 1 {
                        quorum_log::info!("invalid number of head headers (!= 1)", "peer" => p.id.as_str(), "len(headers)" => headers.len());
                        return Err(Error::new(ErrKind::BadPeer));
                    }
                    return Ok(headers[0].clone());
                }
                _ = &mut timeout => {
                    quorum_log::info!("head header timeout", "peer" => p.id.as_str());
                    return Err(Error::new(ErrKind::Timeout));
                }
                _ = self.recv_body() => {}
                _ = self.recv_receipt() => {
                    // Out of bounds delivery, ignore
                }
            }
        }
    }

    /// Go `fetchBoundedHeaders`: fetches headers between `from` and `to`, inclusive. Assumes
    /// invariant: from <= to.
    async fn fetch_bounded_headers(self: &Arc<Self>, p: &Arc<PeerConnection>, mut from: u64, to: u64) -> Result<()> {
        quorum_log::info!("directing header downloads", "peer" => p.id.as_str(), "from" => from, "to" => to);
        let _done = scopeguard({
            let id = p.id.clone();
            move || quorum_log::info!("header download terminated", "peer" => id.as_str())
        });

        // Create a timeout timer, and the associated header fetcher
        let mut skeleton = true; // Skeleton assembly phase or finishing up
        let mut request: Instant; // time of the last skeleton fetch request
        let mut timeout = Timer::stopped(); // timer to dump a non-responsive active peer
        let cancel = self.cancel_signal();

        macro_rules! get_headers {
            ($from:expr) => {{
                let from: u64 = $from;
                request = Instant::now();
                timeout.reset(self.request_ttl());

                let skeleton_start = from + MAX_HEADER_FETCH as u64 - 1;
                if skeleton && skeleton_start > to {
                    skeleton = false;
                }
                if skeleton {
                    let num_skeleton_headers = MAX_SKELETON_SIZE.min(((to - from) as usize + 1) / MAX_HEADER_FETCH);
                    quorum_log::trace!("fetching skeleton headers", "peer" => p.id.as_str(), "num skeleton headers" => num_skeleton_headers, "from" => from);
                    self.spawn_request(p, move |peer| async move {
                        let _ = peer.request_headers_by_number(skeleton_start, num_skeleton_headers, MAX_HEADER_FETCH - 1, false).await;
                    });
                } else {
                    // There are not enough headers remaining to warrant a skeleton fetch.
                    // Grab all of the remaining headers.
                    let num_headers = (to - from) as usize + 1;
                    quorum_log::trace!("fetching full headers", "peer" => p.id.as_str(), "num headers" => num_headers, "from" => from);
                    self.spawn_request(p, move |peer| async move {
                        let _ = peer.request_headers_by_number(from, num_headers, 0, false).await;
                    });
                }
            }};
        }
        // Start pulling the header chain skeleton until all is done
        get_headers!(from);

        loop {
            tokio::select! {
                _ = cancel.wait() => return Err(Error::new(ErrKind::CancelHeaderFetch)),
                packet = self.recv_header() => {
                    let Some(packet) = packet else { return Err(Error::new(ErrKind::CancelHeaderFetch)) };
                    // Make sure the active peer is giving us the skeleton headers
                    if packet.peer_id() != p.id {
                        quorum_log::info!("Received headers from incorrect peer", "peer id" => packet.peer_id());
                        continue;
                    }
                    metrics().header_req.update_since(request);
                    timeout.stop();

                    let DataPack::Headers { headers, .. } = packet else { unreachable!() };
                    let mut headers = headers;

                    // If we received a skeleton batch, resolve internals concurrently
                    if skeleton {
                        let (filled, proced, err) = self.fill_header_skeleton(from, headers).await;
                        if let Some(err) = err {
                            quorum_log::debug!("skeleton chain invalid", "peer" => p.id.as_str(), "err" => err.to_string());
                            return Err(Error::new(ErrKind::InvalidChain));
                        }
                        headers = filled.into_iter().skip(proced).map(|h| h.expect("filled header")).collect();
                        from += proced as u64;
                    }
                    // Insert all the new headers and fetch the next batch
                    if !headers.is_empty() {
                        quorum_log::trace!("schedule headers", "peer" => p.id.as_str(), "num headers" => headers.len(), "from" => from);
                        let count = headers.len() as u64;
                        tokio::select! {
                            _ = self.header_proc_tx.send(headers) => {}
                            _ = cancel.wait() => return Err(Error::new(ErrKind::CancelHeaderFetch)),
                        }
                        from += count;
                    }
                    if from <= to {
                        get_headers!(from);
                    } else {
                        // Notify the content fetchers that no more headers are inbound and return.
                        tokio::select! {
                            _ = self.header_proc_tx.send(Vec::new()) => return Ok(()),
                            _ = cancel.wait() => return Err(Error::new(ErrKind::CancelHeaderFetch)),
                        }
                    }
                }
                _ = timeout.fired() => {
                    // Header retrieval timed out, consider the peer bad and drop
                    quorum_log::info!("header request timed out", "peer" => p.id.as_str());
                    metrics().header_timeout.mark(1);
                    if let Some(drop) = &self.drop_peer {
                        drop(&p.id);
                    }

                    // Finish the sync gracefully instead of dumping the gathered data though
                    for ch in [&self.body_wake_tx, &self.receipt_wake_tx] {
                        tokio::select! {
                            _ = ch.send(false) => {}
                            _ = cancel.wait() => {}
                        }
                    }
                    tokio::select! {
                        _ = self.header_proc_tx.send(Vec::new()) => {}
                        _ = cancel.wait() => {}
                    }
                    return Err(Error::new(ErrKind::BadPeer));
                }
            }
        }
    }
}

/// A fetcher run by `spawn_sync`.
type FetcherFn = Box<dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> + Send>;

/// Go `calculateRequestSpan`: calculates what headers to request from a peer when trying to
/// determine the common ancestor. It returns parameters to be used for
/// `peer.RequestHeadersByNumber`:
///
/// * from - starting block number
/// * count - number of headers to request
/// * skip - number of headers to skip
///
/// and also returns 'max', the last block which is expected to be returned by the remote
/// peers, given the (from, count, skip).
pub fn calculate_request_span(remote_height: u64, local_height: u64) -> (i64, usize, usize, u64) {
    let max_count = (MAX_HEADER_FETCH / 16) as i64;
    // requestHead is the highest block that we will ask for. If requestHead is not offset,
    // the highest block that we will get is 16 blocks back from head, which means we will
    // fetch 14 or 15 blocks unnecessarily in the case the height difference between us and
    // the peer is 1-2 blocks, which is most common
    let mut request_head = remote_height as i64 - 1;
    if request_head < 0 {
        request_head = 0;
    }
    // requestBottom is the lowest block we want included in the query. Ideally, we want to
    // include the one just below our own head
    let mut request_bottom = local_height as i64 - 1;
    if request_bottom < 0 {
        request_bottom = 0;
    }
    let total_span = request_head - request_bottom;
    let mut span = 1 + total_span / max_count;
    if span < 2 {
        span = 2;
    }
    if span > 16 {
        span = 16;
    }

    let mut count = 1 + total_span / span;
    if count > max_count {
        count = max_count;
    }
    if count < 2 {
        count = 2;
    }
    let mut from = request_head - (count - 1) * span;
    if from < 0 {
        from = 0;
    }
    let max = from + (count - 1) * span;
    (from, count as usize, (span - 1) as usize, max as u64)
}

/// Runs a closure when dropped (Go `defer`).
struct ScopeGuard<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for ScopeGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

fn scopeguard<F: FnOnce()>(f: F) -> ScopeGuard<F> {
    ScopeGuard(Some(f))
}

/// Like [`ScopeGuard`] for closures that spawn their work.
struct AsyncDefer(Option<Box<dyn FnOnce() + Send>>);

impl AsyncDefer {
    fn new(f: impl FnOnce() + Send + 'static) -> AsyncDefer {
        AsyncDefer(Some(Box::new(f)))
    }
}

impl Drop for AsyncDefer {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of `TestRemoteHeaderRequestSpan`.
    #[test]
    fn remote_header_request_span() {
        let cases: Vec<(u64, u64, Vec<i64>)> = vec![
            // Remote is way higher. We should ask for the remote head and go backwards
            (1500, 1000, vec![1323, 1339, 1355, 1371, 1387, 1403, 1419, 1435, 1451, 1467, 1483, 1499]),
            (15000, 13006, vec![14823, 14839, 14855, 14871, 14887, 14903, 14919, 14935, 14951, 14967, 14983, 14999]),
            // Remote is pretty close to us. We don't have to fetch as many
            (1200, 1150, vec![1149, 1154, 1159, 1164, 1169, 1174, 1179, 1184, 1189, 1194, 1199]),
            // Remote is equal to us (so on a fork with higher td). We should get the closest
            // couple of ancestors
            (1500, 1500, vec![1497, 1499]),
            // We're higher than the remote! Odd
            (1000, 1500, vec![997, 999]),
            // Check some weird edgecases that it behaves somewhat rationally
            (0, 1500, vec![0, 2]),
            (6000000, 0, vec![5999823, 5999839, 5999855, 5999871, 5999887, 5999903, 5999919, 5999935, 5999951, 5999967, 5999983, 5999999]),
            (0, 0, vec![0, 2]),
        ];
        for (i, (remote, local, expected)) in cases.iter().enumerate() {
            let (from, count, span, max) = calculate_request_span(*remote, *local);
            let data: Vec<i64> = (0..count).map(|k| from + k as i64 * (span as i64 + 1)).collect();
            assert_eq!(*data.last().unwrap() as u64, max, "test {i}: wrong last value");
            assert_eq!(&data, expected, "test {i}");
        }
    }

    #[test]
    fn short_ids() {
        assert_eq!(short("abc"), "abc");
        assert_eq!(short("0123456789abcdef0123"), "01234567");
    }
}

/// Go `splitAroundPivot`.
fn split_around_pivot(pivot: u64, results: Vec<Arc<FetchResult>>) -> (Option<Arc<FetchResult>>, Vec<Arc<FetchResult>>, Vec<Arc<FetchResult>>) {
    if results.is_empty() {
        return (None, Vec::new(), Vec::new());
    }
    if header_number(&results[results.len() - 1].header) < pivot {
        // the pivot is somewhere in the future
        return (None, results, Vec::new());
    }
    // This can also be optimized, but only happens very seldom
    let (mut p, mut before, mut after) = (None, Vec::new(), Vec::new());
    for result in results {
        let num = header_number(&result.header);
        if num < pivot {
            before.push(result);
        } else if num == pivot {
            p = Some(result);
        } else {
            after.push(result);
        }
    }
    (p, before, after)
}

/// The blocks and receipts of a batch of fetch results.
fn fetch_results_to_blocks(results: &[Arc<FetchResult>]) -> (Vec<Arc<Block>>, Vec<Vec<quorum_types::Receipt>>) {
    let mut blocks = Vec::with_capacity(results.len());
    let mut receipts = Vec::with_capacity(results.len());
    for r in results {
        let d = r.data.lock().unwrap();
        blocks.push(Arc::new(Block::new_with_header(&r.header).with_body(&d.transactions, &d.uncles)));
        receipts.push(d.receipts.clone());
    }
    (blocks, receipts)
}
