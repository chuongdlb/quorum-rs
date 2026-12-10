//! Port of `eth/downloader/queue.go`: the block download scheduler to collect download tasks
//! and schedule them in an ordered, and throttled way.

use super::error::{ErrKind, Error, Result};
use super::metrics::metrics;
use super::peer::PeerConnection;
use super::resultstore::ResultStore;
use super::modes::SyncMode;
use super::{MAX_HEADER_FETCH, MAX_RESULTS_PROCESS};
use crate::protocols::eth::header_number;
use quorum_common::prque::Prque;
use quorum_common::Hash;
use quorum_metrics::Timer;
use quorum_trie::StackTrie;
use quorum_types::{calc_uncle_hash, derive_sha, Header, Receipt, Transaction};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};

const BODY_TYPE: u32 = 0;
const RECEIPT_TYPE: u32 = 1;

/// Maximum number of blocks to cache before throttling the download
pub const BLOCK_CACHE_MAX_ITEMS: usize = 8192;
/// Initial number of blocks to start fetching, before we know the sizes of the blocks
pub const BLOCK_CACHE_INITIAL_ITEMS: usize = 2048;
/// Maximum amount of memory to use for block caching
pub const BLOCK_CACHE_MEMORY: f64 = 64.0 * 1024.0 * 1024.0;
/// Multiplier to approximate the average block size based on past ones
pub const BLOCK_CACHE_SIZE_WEIGHT: f64 = 0.1;

pub const ERR_INVALID_CHAIN: &str = "retrieved hash chain is invalid";

/// Go `fetchRequest`: a currently running data retrieval operation.
#[derive(Clone)]
pub struct FetchRequest {
    /// Peer to which the request was sent
    pub peer: Arc<PeerConnection>,
    /// [eth/62] Requested chain element index (used for skeleton fills only)
    pub from: u64,
    /// [eth/62] Requested headers, sorted by request order
    pub headers: Vec<Arc<Header>>,
    /// Time when the request was made
    pub time: Instant,
}

/// The content part of a [`FetchResult`].
#[derive(Default)]
pub struct FetchData {
    pub uncles: Vec<Header>,
    pub transactions: Vec<Arc<Transaction>>,
    pub receipts: Vec<Receipt>,
}

/// Go `fetchResult`: collects partial results from data fetchers until all outstanding pieces
/// complete and the result as a whole can be processed.
pub struct FetchResult {
    /// Flag telling what deliveries are outstanding
    pending: AtomicI32,
    pub header: Arc<Header>,
    pub data: Mutex<FetchData>,
}

impl FetchResult {
    /// Go `newFetchResult`.
    pub fn new(header: Arc<Header>, fast_sync: bool) -> FetchResult {
        let mut pending = 0;
        if !header.empty_body() {
            pending |= 1 << BODY_TYPE;
        }
        if fast_sync && !header.empty_receipts() {
            pending |= 1 << RECEIPT_TYPE;
        }
        FetchResult { pending: AtomicI32::new(pending), header, data: Mutex::new(FetchData::default()) }
    }

    /// Go `SetBodyDone`: flags the body as finished.
    pub fn set_body_done(&self) {
        if self.pending.load(Ordering::SeqCst) & (1 << BODY_TYPE) != 0 {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Go `AllDone`: checks if item is done.
    pub fn all_done(&self) -> bool {
        self.pending.load(Ordering::SeqCst) == 0
    }

    /// Go `SetReceiptsDone`: flags the receipts as finished.
    pub fn set_receipts_done(&self) {
        if self.pending.load(Ordering::SeqCst) & (1 << RECEIPT_TYPE) != 0 {
            self.pending.fetch_sub(2, Ordering::SeqCst);
        }
    }

    /// Go `Done`: checks if the given type is done already.
    pub fn done(&self, kind: u32) -> bool {
        self.pending.load(Ordering::SeqCst) & (1 << kind) == 0
    }
}

/// One of the data retrievals based on an already assembled header chain.
struct Pool {
    /// Pending retrieval tasks, mapping hashes to headers
    task_pool: HashMap<Hash, Arc<Header>>,
    /// Priority queue of the headers to fetch
    task_queue: Prque<Arc<Header>>,
    /// Currently pending retrieval operations
    pend_pool: HashMap<String, FetchRequest>,
}

impl Pool {
    fn new() -> Pool {
        Pool { task_pool: HashMap::new(), task_queue: Prque::new(None), pend_pool: HashMap::new() }
    }

    fn reset(&mut self) {
        self.task_pool = HashMap::new();
        self.task_queue.reset();
        self.pend_pool = HashMap::new();
    }
}

struct State {
    /// Synchronisation mode to decide on the block parts to schedule for fetching
    mode: SyncMode,

    // Headers are "special", they download in batches, supported by a skeleton chain
    /// Hash of the last queued header to verify order
    header_head: Hash,
    /// Pending header retrieval tasks, mapping starting indexes to skeleton headers
    header_task_pool: HashMap<u64, Arc<Header>>,
    /// Priority queue of the skeleton indexes to fetch the filling headers for
    header_task_queue: Prque<u64>,
    /// Set of per-peer header batches known to be unavailable
    header_peer_miss: HashMap<String, HashSet<u64>>,
    /// Currently pending header retrieval operations
    header_pend_pool: HashMap<String, FetchRequest>,
    /// Result cache accumulating the completed headers
    header_results: Option<Vec<Option<Arc<Header>>>>,
    /// Number of headers already processed from the results
    header_proced: usize,
    /// Number of the first header in the result cache
    header_offset: u64,
    /// Notifies when header download finishes
    header_cont: Option<mpsc::Sender<bool>>,

    block: Pool,
    receipt: Pool,

    /// Approximate size of a block (exponential moving average)
    result_size: f64,

    closed: bool,
    last_stat_log: Option<Instant>,
}

/// Go `queue`: hashes that either need fetching or are being fetched.
pub struct Queue {
    state: Mutex<State>,
    /// Downloaded but not yet delivered fetch results
    result_cache: ResultStore,
    /// Go's `active` condition variable
    active: Notify,
}

impl Queue {
    /// Go `newQueue`: creates a new download queue for scheduling block retrieval.
    pub fn new(block_cache_limit: usize, threshold_initial_size: usize) -> Queue {
        let q = Queue {
            state: Mutex::new(State {
                mode: SyncMode::FULL_SYNC,
                header_head: Hash::default(),
                header_task_pool: HashMap::new(),
                header_task_queue: Prque::new(None),
                header_peer_miss: HashMap::new(),
                header_pend_pool: HashMap::new(),
                header_results: None,
                header_proced: 0,
                header_offset: 0,
                header_cont: None,
                block: Pool::new(),
                receipt: Pool::new(),
                result_size: 0.0,
                closed: false,
                last_stat_log: None,
            }),
            result_cache: ResultStore::new(block_cache_limit),
            active: Notify::new(),
        };
        q.reset(block_cache_limit, threshold_initial_size);
        q
    }

    /// Go `Reset`: clears out the queue contents.
    pub fn reset(&self, block_cache_limit: usize, threshold_initial_size: usize) {
        let mut s = self.state.lock().unwrap();
        s.closed = false;
        s.mode = SyncMode::FULL_SYNC;

        s.header_head = Hash::default();
        s.header_pend_pool = HashMap::new();

        s.block.reset();
        s.receipt.reset();

        self.result_cache.reset(block_cache_limit);
        self.result_cache.set_throttle_threshold(threshold_initial_size as u64);
    }

    /// Go `Close`: marks the end of the sync, unblocking Results. It may be called even if the
    /// queue is already closed.
    pub fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.active.notify_one();
    }

    /// Go `PendingHeaders`: the number of header requests pending for retrieval.
    pub fn pending_headers(&self) -> usize {
        self.state.lock().unwrap().header_task_queue.len()
    }

    /// Go `PendingBlocks`: the number of block (body) requests pending for retrieval.
    pub fn pending_blocks(&self) -> usize {
        self.state.lock().unwrap().block.task_queue.len()
    }

    /// Go `PendingReceipts`: the number of block receipts pending for retrieval.
    pub fn pending_receipts(&self) -> usize {
        self.state.lock().unwrap().receipt.task_queue.len()
    }

    /// Go `InFlightHeaders`: whether there are header fetch requests currently in flight.
    pub fn in_flight_headers(&self) -> bool {
        !self.state.lock().unwrap().header_pend_pool.is_empty()
    }

    /// Go `InFlightBlocks`.
    pub fn in_flight_blocks(&self) -> bool {
        !self.state.lock().unwrap().block.pend_pool.is_empty()
    }

    /// Go `InFlightReceipts`.
    pub fn in_flight_receipts(&self) -> bool {
        !self.state.lock().unwrap().receipt.pend_pool.is_empty()
    }

    /// Go `Idle`: whether the queue is fully idle or has some data still inside.
    pub fn idle(&self) -> bool {
        let s = self.state.lock().unwrap();
        let queued = s.block.task_queue.len() + s.receipt.task_queue.len();
        let pending = s.block.pend_pool.len() + s.receipt.pend_pool.len();
        queued + pending == 0
    }

    /// Go `ScheduleSkeleton`: adds a batch of header retrieval tasks to the queue to fill up
    /// an already retrieved header skeleton. Returns the receiving end of the channel that
    /// notifies when the header download finishes (Go's `headerContCh`).
    pub fn schedule_skeleton(&self, from: u64, skeleton: &[Arc<Header>]) -> mpsc::Receiver<bool> {
        let mut s = self.state.lock().unwrap();

        // No skeleton retrieval can be in progress, fail hard if so (huge implementation bug)
        if s.header_results.is_some() {
            panic!("skeleton assembly already in progress");
        }
        // Schedule all the header retrieval tasks for the skeleton assembly
        s.header_task_pool = HashMap::new();
        s.header_task_queue = Prque::new(None);
        s.header_peer_miss = HashMap::new(); // Reset availability to correct invalid chains
        s.header_results = Some(vec![None; skeleton.len() * MAX_HEADER_FETCH]);
        s.header_proced = 0;
        s.header_offset = from;
        let (tx, rx) = mpsc::channel(1);
        s.header_cont = Some(tx);

        for (i, header) in skeleton.iter().enumerate() {
            let index = from + (i * MAX_HEADER_FETCH) as u64;

            s.header_task_pool.insert(index, header.clone());
            s.header_task_queue.push(index, -(index as i64));
        }
        rx
    }

    /// Go `RetrieveHeaders`: the header chain assembled based on the scheduled skeleton.
    pub fn retrieve_headers(&self) -> (Vec<Option<Arc<Header>>>, usize) {
        let mut s = self.state.lock().unwrap();
        let headers = s.header_results.take().unwrap_or_default();
        let proced = s.header_proced;
        s.header_proced = 0;
        (headers, proced)
    }

    /// Go `Schedule`: adds a set of headers for the download queue for scheduling, returning
    /// the new headers encountered.
    pub fn schedule(&self, headers: &[Arc<Header>], mut from: u64) -> Vec<Arc<Header>> {
        let mut s = self.state.lock().unwrap();

        // Insert all the headers prioritised by the contained block number
        let mut inserts = Vec::with_capacity(headers.len());
        for header in headers {
            // Make sure chain order is honoured and preserved throughout
            let hash = header.hash();
            if header_number(header) != from {
                quorum_log::warn!("Header broke chain ordering", "number" => header.number.to_string(), "hash" => format!("{hash:x}"), "expected" => from);
                break;
            }
            if s.header_head != Hash::default() && s.header_head != header.parent_hash {
                quorum_log::warn!("Header broke chain ancestry", "number" => header.number.to_string(), "hash" => format!("{hash:x}"));
                break;
            }
            // Make sure no duplicate requests are executed. We cannot skip this, even if the
            // block is empty, since this is what triggers the fetchResult creation.
            if s.block.task_pool.contains_key(&hash) {
                quorum_log::warn!("Header already scheduled for block fetch", "number" => header.number.to_string(), "hash" => format!("{hash:x}"));
            } else {
                s.block.task_pool.insert(hash, header.clone());
                s.block.task_queue.push(header.clone(), -(header_number(header) as i64));
            }
            // Queue for receipt retrieval
            if s.mode == SyncMode::FAST_SYNC && !header.empty_receipts() {
                if s.receipt.task_pool.contains_key(&hash) {
                    quorum_log::warn!("Header already scheduled for receipt fetch", "number" => header.number.to_string(), "hash" => format!("{hash:x}"));
                } else {
                    s.receipt.task_pool.insert(hash, header.clone());
                    s.receipt.task_queue.push(header.clone(), -(header_number(header) as i64));
                }
            }
            inserts.push(header.clone());
            s.header_head = hash;
            from += 1;
        }
        inserts
    }

    /// Go `Results`: retrieves and permanently removes a batch of fetch results from the
    /// cache. The result slice will be empty if the queue has been closed. Results can be
    /// called concurrently with Deliver and Schedule, but assumes that there are not two
    /// simultaneous callers to Results.
    pub async fn results(&self, block: bool) -> Vec<Arc<FetchResult>> {
        // Abort early if there are no items and non-blocking requested
        if !block && !self.result_cache.has_completed_items() {
            return Vec::new();
        }
        let mut closed = false;
        while !closed && !self.result_cache.has_completed_items() {
            // Register for the wake-up before the final check so none is missed.
            let notified = self.active.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let s = self.state.lock().unwrap();
                if self.result_cache.has_completed_items() || s.closed {
                    break;
                }
            }
            // No items available, and not closed
            notified.await;
            closed = self.state.lock().unwrap().closed;
        }
        // Regardless if closed or not, we can still deliver whatever we have
        let results = self.result_cache.get_completed(MAX_RESULTS_PROCESS);
        let mut s = self.state.lock().unwrap();
        for result in &results {
            // Recalculate the result item weights to prevent memory exhaustion
            let mut size = result.header.size();
            let d = result.data.lock().unwrap();
            for uncle in &d.uncles {
                size += uncle.size();
            }
            for receipt in &d.receipts {
                size += receipt.size();
            }
            for tx in &d.transactions {
                size += tx.size() as f64;
            }
            s.result_size = BLOCK_CACHE_SIZE_WEIGHT * size + (1.0 - BLOCK_CACHE_SIZE_WEIGHT) * s.result_size;
        }
        // Using the newly calibrated resultsize, figure out the new throttle limit on the
        // result cache
        let mut throttle_threshold = ((BLOCK_CACHE_MEMORY + s.result_size - 1.0) / s.result_size) as u64;
        throttle_threshold = self.result_cache.set_throttle_threshold(throttle_threshold);

        // Log some info at certain times
        if s.last_stat_log.map(|t| t.elapsed() > Duration::from_secs(60)).unwrap_or(true) {
            s.last_stat_log = Some(Instant::now());
            quorum_log::info!(
                "Downloader queue stats",
                "receiptTasks" => s.receipt.task_queue.len(),
                "blockTasks" => s.block.task_queue.len(),
                "itemSize" => s.result_size,
                "throttle" => throttle_threshold
            );
        }
        results
    }

    /// Go `Stats`: (receiptTasks, blockTasks, itemSize).
    pub fn stats(&self) -> (usize, usize, f64) {
        let s = self.state.lock().unwrap();
        (s.receipt.task_queue.len(), s.block.task_queue.len(), s.result_size)
    }

    /// Go `ReserveHeaders`: reserves a set of headers for the given peer, skipping any
    /// previously failed batches.
    pub fn reserve_headers(&self, p: &Arc<PeerConnection>, _count: usize) -> Option<FetchRequest> {
        let mut s = self.state.lock().unwrap();

        // Short circuit if the peer's already downloading something (sanity check to not
        // corrupt state)
        if s.header_pend_pool.contains_key(&p.id) {
            return None;
        }
        // Retrieve a batch of hashes, skipping previously failed ones
        let mut send = 0u64;
        let mut skip: Vec<u64> = Vec::new();
        while send == 0 && !s.header_task_queue.is_empty() {
            let from = s.header_task_queue.pop().0;
            if let Some(miss) = s.header_peer_miss.get(&p.id) {
                if miss.contains(&from) {
                    skip.push(from);
                    continue;
                }
            }
            send = from;
        }
        // Merge all the skipped batches back
        for from in skip {
            s.header_task_queue.push(from, -(from as i64));
        }
        // Assemble and return the block download request
        if send == 0 {
            return None;
        }
        let request = FetchRequest { peer: p.clone(), from: send, headers: Vec::new(), time: Instant::now() };
        s.header_pend_pool.insert(p.id.clone(), request.clone());
        Some(request)
    }

    /// Go `ReserveBodies`: reserves a set of body fetches for the given peer, skipping any
    /// previously failed downloads. Beside the next batch of needed fetches, it also returns
    /// a flag whether empty blocks were queued requiring processing.
    pub fn reserve_bodies(&self, p: &Arc<PeerConnection>, count: usize) -> (Option<FetchRequest>, bool, bool) {
        let mut guard = self.state.lock().unwrap();
        let mode = guard.mode;
        let r = reserve_headers(&self.result_cache, mode, p, count, &mut guard.block, BODY_TYPE);
        self.wake_if_completed();
        r
    }

    /// Go `ReserveReceipts`: reserves a set of receipt fetches for the given peer, skipping
    /// any previously failed downloads. Beside the next batch of needed fetches, it also
    /// returns a flag whether empty receipts were queued requiring importing.
    pub fn reserve_receipts(&self, p: &Arc<PeerConnection>, count: usize) -> (Option<FetchRequest>, bool, bool) {
        let mut guard = self.state.lock().unwrap();
        let mode = guard.mode;
        let r = reserve_headers(&self.result_cache, mode, p, count, &mut guard.receipt, RECEIPT_TYPE);
        self.wake_if_completed();
        r
    }

    fn wake_if_completed(&self) {
        if self.result_cache.has_completed_items() {
            // Wake Results, resultCache was modified
            self.active.notify_one();
        }
    }

    /// Go `CancelHeaders`: aborts a fetch request, returning all pending skeleton indexes to
    /// the queue.
    pub fn cancel_headers(&self, request: &FetchRequest) {
        let mut s = self.state.lock().unwrap();
        if request.from > 0 {
            s.header_task_queue.push(request.from, -(request.from as i64));
        }
        s.header_pend_pool.remove(&request.peer.id);
    }

    /// Go `CancelBodies`: aborts a body fetch request, returning all pending headers to the
    /// task queue.
    pub fn cancel_bodies(&self, request: &FetchRequest) {
        let mut s = self.state.lock().unwrap();
        cancel(request, &mut s.block);
    }

    /// Go `CancelReceipts`.
    pub fn cancel_receipts(&self, request: &FetchRequest) {
        let mut s = self.state.lock().unwrap();
        cancel(request, &mut s.receipt);
    }

    /// Go `Revoke`: cancels all pending requests belonging to a given peer. This method is
    /// meant to be called during a peer drop to quickly reassign owned data fetches to
    /// remaining nodes.
    pub fn revoke(&self, peer_id: &str) {
        let mut s = self.state.lock().unwrap();
        if let Some(request) = s.block.pend_pool.remove(peer_id) {
            for header in request.headers {
                s.block.task_queue.push(header.clone(), -(header_number(&header) as i64));
            }
        }
        if let Some(request) = s.receipt.pend_pool.remove(peer_id) {
            for header in request.headers {
                s.receipt.task_queue.push(header.clone(), -(header_number(&header) as i64));
            }
        }
    }

    /// Go `ExpireHeaders`: checks for in flight requests that exceeded a timeout allowance,
    /// canceling them and returning the responsible peers for penalisation.
    pub fn expire_headers(&self, timeout: Duration) -> HashMap<String, usize> {
        let mut s = self.state.lock().unwrap();
        let s = &mut *s;
        let mut expiries = HashMap::new();
        let ids: Vec<String> = s.header_pend_pool.iter().filter(|(_, r)| r.time.elapsed() > timeout).map(|(id, _)| id.clone()).collect();
        for id in ids {
            let request = s.header_pend_pool.remove(&id).unwrap();
            metrics().header_timeout.mark(1);
            if request.from > 0 {
                s.header_task_queue.push(request.from, -(request.from as i64));
            }
            expiries.insert(id, request.headers.len());
        }
        expiries
    }

    /// Go `ExpireBodies`: checks for in flight block body requests that exceeded a timeout
    /// allowance, canceling them and returning the responsible peers for penalisation.
    pub fn expire_bodies(&self, timeout: Duration) -> HashMap<String, usize> {
        let mut s = self.state.lock().unwrap();
        expire(timeout, &mut s.block, &*metrics().body_timeout)
    }

    /// Go `ExpireReceipts`.
    pub fn expire_receipts(&self, timeout: Duration) -> HashMap<String, usize> {
        let mut s = self.state.lock().unwrap();
        expire(timeout, &mut s.receipt, &*metrics().receipt_timeout)
    }

    /// Go `DeliverHeaders`: injects a header retrieval response into the header results
    /// cache. This method either accepts all headers it received, or none of them if they do
    /// not map correctly to the skeleton.
    ///
    /// If the headers are accepted, the method makes an attempt to deliver the set of ready
    /// headers to the processor to keep the pipeline full. However it will not block to
    /// prevent stalling other pending deliveries.
    pub fn deliver_headers(&self, id: &str, headers: &[Arc<Header>], header_proc_ch: &mpsc::Sender<Vec<Arc<Header>>>) -> Result<usize> {
        let mut s = self.state.lock().unwrap();
        let s = &mut *s;

        let logger_id = if id.len() < 16 { id.to_string() } else { id[..16].to_string() };
        // Short circuit if the data was never requested
        let Some(request) = s.header_pend_pool.remove(id) else {
            return Err(Error::new(ErrKind::NoFetchesPending));
        };
        metrics().header_req.update_since(request.time);

        // Ensure headers can be mapped onto the skeleton chain
        let target = s.header_task_pool.get(&request.from).expect("skeleton task").hash();

        let mut accepted = headers.len() == MAX_HEADER_FETCH;
        if accepted {
            if header_number(&headers[0]) != request.from {
                quorum_log::trace!("First header broke chain ordering", "peer" => logger_id.as_str(), "number" => headers[0].number.to_string(), "hash" => format!("{:x}", headers[0].hash()), "expected" => request.from);
                accepted = false;
            } else if headers[headers.len() - 1].hash() != target {
                let last = &headers[headers.len() - 1];
                quorum_log::trace!("Last header broke skeleton structure ", "peer" => logger_id.as_str(), "number" => last.number.to_string(), "hash" => format!("{:x}", last.hash()), "expected" => format!("{target:x}"));
                accepted = false;
            }
        }
        if accepted {
            let mut parent_hash = headers[0].hash();
            for (i, header) in headers[1..].iter().enumerate() {
                let hash = header.hash();
                let want = request.from + 1 + i as u64;
                if header_number(header) != want {
                    quorum_log::warn!("Header broke chain ordering", "peer" => logger_id.as_str(), "number" => header.number.to_string(), "hash" => format!("{hash:x}"), "expected" => want);
                    accepted = false;
                    break;
                }
                if parent_hash != header.parent_hash {
                    quorum_log::warn!("Header broke chain ancestry", "peer" => logger_id.as_str(), "number" => header.number.to_string(), "hash" => format!("{hash:x}"));
                    accepted = false;
                    break;
                }
                // Set-up parent hash for next round
                parent_hash = hash;
            }
        }
        // If the batch of headers wasn't accepted, mark as unavailable
        if !accepted {
            quorum_log::trace!("Skeleton filling not accepted", "peer" => logger_id.as_str(), "from" => request.from);

            s.header_peer_miss.entry(id.to_string()).or_default().insert(request.from);

            s.header_task_queue.push(request.from, -(request.from as i64));
            return Err(Error::other("delivery not accepted"));
        }
        // Clean up a successful fetch and try to deliver any sub-results
        let offset = (request.from - s.header_offset) as usize;
        let results = s.header_results.as_mut().expect("skeleton results");
        for (i, h) in headers.iter().enumerate() {
            results[offset + i] = Some(h.clone());
        }
        s.header_task_pool.remove(&request.from);

        let mut ready = 0;
        while s.header_proced + ready < results.len() && results[s.header_proced + ready].is_some() {
            ready += MAX_HEADER_FETCH;
        }
        if ready > 0 {
            // Headers are ready for delivery, gather them and push forward (non blocking)
            let process: Vec<Arc<Header>> = results[s.header_proced..s.header_proced + ready].iter().map(|h| h.clone().expect("ready header")).collect();
            let first = header_number(&process[0]);
            let count = process.len();
            if header_proc_ch.try_send(process).is_ok() {
                quorum_log::trace!("Pre-scheduled new headers", "peer" => logger_id.as_str(), "count" => count, "from" => first);
                s.header_proced += count;
            }
        }
        // Check for termination and return
        if s.header_task_pool.is_empty() {
            if let Some(c) = &s.header_cont {
                let _ = c.try_send(false);
            }
        }
        Ok(headers.len())
    }

    /// Go `DeliverBodies`: injects a block body retrieval response into the results queue.
    /// The method returns the number of blocks bodies accepted from the delivery and also
    /// wakes any threads waiting for data delivery.
    pub fn deliver_bodies(&self, id: &str, tx_lists: &[Vec<Arc<Transaction>>], uncle_lists: &[Vec<Header>]) -> std::result::Result<usize, (usize, Error)> {
        let mut guard = self.state.lock().unwrap();
        // (Go indexes uncleLists with the transaction list count: the same panics are avoided
        // by treating a missing list as an invalid body.)
        let validate = |index: usize, header: &Header| -> std::result::Result<(), ErrKind> {
            let Some(txs) = tx_lists.get(index) else { return Err(ErrKind::InvalidBody) };
            if derive_sha(txs, &mut StackTrie::new(None)) != header.tx_hash {
                return Err(ErrKind::InvalidBody);
            }
            let Some(uncles) = uncle_lists.get(index) else { return Err(ErrKind::InvalidBody) };
            if calc_uncle_hash(uncles) != header.uncle_hash {
                return Err(ErrKind::InvalidBody);
            }
            Ok(())
        };
        let reconstruct = |index: usize, result: &FetchResult| {
            {
                let mut d = result.data.lock().unwrap();
                d.transactions = tx_lists[index].clone();
                d.uncles = uncle_lists[index].clone();
            }
            result.set_body_done();
        };
        let r = deliver(&self.result_cache, id, &mut guard.block, &*metrics().body_req, tx_lists.len(), validate, reconstruct);
        if matches!(r, Ok(n) | Err((n, _)) if n > 0) {
            self.active.notify_one();
        }
        r
    }

    /// Go `DeliverReceipts`: injects a receipt retrieval response into the results queue. The
    /// method returns the number of transaction receipts accepted from the delivery and also
    /// wakes any threads waiting for data delivery.
    pub fn deliver_receipts(&self, id: &str, receipt_list: &[Vec<Receipt>]) -> std::result::Result<usize, (usize, Error)> {
        let mut guard = self.state.lock().unwrap();
        let validate = |index: usize, header: &Header| -> std::result::Result<(), ErrKind> {
            if derive_sha(&receipt_list[index], &mut StackTrie::new(None)) != header.receipt_hash {
                return Err(ErrKind::InvalidReceipt);
            }
            Ok(())
        };
        let reconstruct = |index: usize, result: &FetchResult| {
            result.data.lock().unwrap().receipts = receipt_list[index].clone();
            result.set_receipts_done();
        };
        let r = deliver(&self.result_cache, id, &mut guard.receipt, &*metrics().receipt_req, receipt_list.len(), validate, reconstruct);
        if matches!(r, Ok(n) | Err((n, _)) if n > 0) {
            self.active.notify_one();
        }
        r
    }

    /// Go `Prepare`: configures the result cache to allow accepting and caching inbound fetch
    /// results.
    pub fn prepare(&self, offset: u64, mode: SyncMode) {
        let mut s = self.state.lock().unwrap();
        // Prepare the queue for sync results
        self.result_cache.prepare(offset);
        s.mode = mode;
    }
}

/// Go `reserveHeaders`: reserves a set of data download operations for a given peer, skipping
/// any previously failed ones. Returns the fetch request, whether any progress was made, and
/// whether the caller should throttle for a while.
fn reserve_headers(result_cache: &ResultStore, mode: SyncMode, p: &Arc<PeerConnection>, count: usize, pool: &mut Pool, kind: u32) -> (Option<FetchRequest>, bool, bool) {
    // Short circuit if the pool has been depleted, or if the peer's already downloading
    // something (sanity check not to corrupt state)
    if pool.task_queue.is_empty() {
        return (None, false, true);
    }
    if pool.pend_pool.contains_key(&p.id) {
        return (None, false, false);
    }
    // Retrieve a batch of tasks, skipping previously failed ones
    let mut send: Vec<Arc<Header>> = Vec::with_capacity(count);
    let mut skip: Vec<Arc<Header>> = Vec::new();
    let mut progress = false;
    let mut throttled = false;
    while send.len() < count && !pool.task_queue.is_empty() {
        // the task queue will pop items in order, so the highest prio block is also the
        // lowest block number.
        let header = pool.task_queue.peek().0.clone();
        // we can ask the resultcache if this header is within the "prioritized" segment of
        // blocks. If it is not, we need to throttle

        let (stale, throttle, item, err) = result_cache.add_fetch(&header, mode == SyncMode::FAST_SYNC);
        if stale {
            // Don't put back in the task queue, this item has already been delivered upstream
            pool.task_queue.pop_item();
            progress = true;
            pool.task_pool.remove(&header.hash());
            quorum_log::error!("Fetch reservation already delivered", "number" => header_number(&header));
            continue;
        }
        if throttle {
            // There are no resultslots available. Leave it in the task queue. However, if
            // there are any left as 'skipped', we should not tell the caller to throttle,
            // since we still want some other peer to fetch those for us
            throttled = skip.is_empty();
            break;
        }
        if let Some(err) = err {
            // this most definitely should _not_ happen
            quorum_log::warn!("Failed to reserve headers", "err" => err.to_string());
            // There are no resultslots available. Leave it in the task queue
            break;
        }
        let item = item.expect("item present without error");
        if item.done(kind) {
            // If it's a noop, we can skip this task
            pool.task_pool.remove(&header.hash());
            pool.task_queue.pop_item();
            progress = true;
            continue;
        }
        // Remove it from the task queue
        pool.task_queue.pop_item();
        // Otherwise unless the peer is known not to have the data, add to the retrieve list
        if p.lacks(&header.hash()) {
            skip.push(header);
        } else {
            send.push(header);
        }
    }
    // Merge all the skipped headers back
    for header in skip {
        let n = header_number(&header);
        pool.task_queue.push(header, -(n as i64));
    }
    // Assemble and return the block download request
    if send.is_empty() {
        return (None, progress, throttled);
    }
    let request = FetchRequest { peer: p.clone(), from: 0, headers: send, time: Instant::now() };
    pool.pend_pool.insert(p.id.clone(), request.clone());
    (Some(request), progress, throttled)
}

/// Go `cancel`: aborts a fetch request, returning all pending hashes to the task queue.
fn cancel(request: &FetchRequest, pool: &mut Pool) {
    for header in &request.headers {
        pool.task_queue.push(header.clone(), -(header_number(header) as i64));
    }
    pool.pend_pool.remove(&request.peer.id);
}

/// Go `expire`: the generic check that move expired tasks from a pending pool back into a
/// task pool, returning all entities caught with expired tasks.
fn expire(timeout: Duration, pool: &mut Pool, timeout_meter: &dyn quorum_metrics::Meter) -> HashMap<String, usize> {
    // Iterate over the expired requests and return each to the queue
    let mut expiries = HashMap::new();
    let ids: Vec<String> = pool.pend_pool.iter().filter(|(_, r)| r.time.elapsed() > timeout).map(|(id, _)| id.clone()).collect();
    for id in ids {
        let request = pool.pend_pool.remove(&id).unwrap();
        // Update the metrics with the timeout
        timeout_meter.mark(1);

        // Return any non satisfied requests to the pool
        for header in &request.headers {
            pool.task_queue.push(header.clone(), -(header_number(header) as i64));
        }
        // Add the peer to the expiry report along the number of failed requests
        expiries.insert(id, request.headers.len());
    }
    expiries
}

/// Go `deliver`: injects a data retrieval response into the results queue. The error carries
/// the number of accepted items (Go returns both).
fn deliver(
    result_cache: &ResultStore,
    id: &str,
    pool: &mut Pool,
    req_timer: &dyn Timer,
    results: usize,
    validate: impl Fn(usize, &Header) -> std::result::Result<(), ErrKind>,
    reconstruct: impl Fn(usize, &FetchResult),
) -> std::result::Result<usize, (usize, Error)> {
    // Short circuit if the data was never requested
    let Some(request) = pool.pend_pool.remove(id) else {
        return Err((0, Error::new(ErrKind::NoFetchesPending)));
    };
    req_timer.update_since(request.time);

    // If no data items were retrieved, mark them as unavailable for the origin peer
    if results == 0 {
        for header in &request.headers {
            request.peer.mark_lacking(header.hash());
        }
    }
    // Assemble each of the results with their headers and retrieved data parts
    let mut accepted = 0usize;
    let mut failure: Option<Error> = None;
    let mut i = 0usize;
    let mut hashes: Vec<Hash> = Vec::new();
    for header in &request.headers {
        // Short circuit assembly if no more fetch results are found
        if i >= results {
            break;
        }
        // Validate the fields
        if let Err(kind) = validate(i, header) {
            failure = Some(Error::new(kind));
            break;
        }
        hashes.push(header.hash());
        i += 1;
    }

    for header in &request.headers[..i] {
        let (res, stale, err) = result_cache.get_delivery_slot(header_number(header));
        match (res, err) {
            (res, None) => {
                if let Some(res) = res {
                    reconstruct(accepted, &res);
                } else {
                    // (Go would dereference a nil result here)
                    quorum_log::error!("Delivery stale", "stale" => stale, "number" => header_number(header), "err" => "no result slot");
                    failure = Some(Error::new(ErrKind::StaleDelivery));
                }
            }
            (_, Some(err)) => {
                // else: betweeen here and above, some other peer filled this result, or it
                // was indeed a no-op. This should not happen, but if it does it's not
                // something to panic about
                quorum_log::error!("Delivery stale", "stale" => stale, "number" => header_number(header), "err" => err.to_string());
                failure = Some(Error::new(ErrKind::StaleDelivery));
            }
        }
        // Clean up a successful fetch
        pool.task_pool.remove(&hashes[accepted]);
        accepted += 1;
    }
    // Return all failed or missing fetches to the queue
    for header in &request.headers[accepted..] {
        pool.task_queue.push(header.clone(), -(header_number(header) as i64));
    }
    let Some(failure) = failure else { return Ok(accepted) };
    // If none of the data was good, it's a stale delivery
    if accepted > 0 {
        return Err((accepted, Error::other(format!("partial failure: {failure}"))));
    }
    Err((accepted, Error::wrap(failure.kind, ErrKind::StaleDelivery.text())))
}

#[cfg(test)]
mod tests {
    //! Port of `eth/downloader/queue_test.go` (TestBasics, TestEmptyBlocks).
    use super::*;
    use crate::downloader::peer::{LightPeer, Peer};
    use quorum_p2p::util::BoxFuture;
    use quorum_common::{keccak256, EMPTY_ROOT_HASH, U256};
    use quorum_types::EMPTY_UNCLE_HASH;

    struct Dummy;
    impl LightPeer for Dummy {
        fn head(&self) -> (Hash, U256) {
            (Hash::default(), U256::ZERO)
        }
        fn request_headers_by_hash(&self, _: Hash, _: usize, _: usize, _: bool) -> BoxFuture<'_, std::result::Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn request_headers_by_number(&self, _: u64, _: usize, _: usize, _: bool) -> BoxFuture<'_, std::result::Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }
    impl Peer for Dummy {
        fn request_bodies(&self, _: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn request_receipts(&self, _: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn request_node_data(&self, _: Vec<Hash>) -> BoxFuture<'_, std::result::Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn dummy_peer(id: &str) -> Arc<PeerConnection> {
        PeerConnection::new(id.to_string(), 66, Arc::new(Dummy))
    }

    /// A chain of `n` linked headers from number 1; like Go's `makeChain`, every second block
    /// (the 1st, 3rd, ...) carries a transaction (non-empty body and receipts) unless `empty`.
    fn make_headers(n: u64, empty: bool) -> Vec<Arc<Header>> {
        let mut parent = Hash::default();
        let mut out = Vec::new();
        for i in 0..n {
            let mut h = Header { parent_hash: parent, number: U256::from(i + 1), uncle_hash: EMPTY_UNCLE_HASH, tx_hash: EMPTY_ROOT_HASH, receipt_hash: EMPTY_ROOT_HASH, ..Default::default() };
            if !empty && i % 2 == 0 {
                h.tx_hash = keccak256(format!("tx{i}").as_bytes());
                h.receipt_hash = keccak256(format!("rc{i}").as_bytes());
            }
            parent = h.hash();
            out.push(Arc::new(h));
        }
        out
    }

    #[tokio::test]
    async fn basics() {
        let chain = make_headers(128, false);
        let num_blocks = chain.len();
        let num_receipts = chain.len() / 2;

        let q = Queue::new(10, 10);
        assert!(q.idle(), "new queue should be idle");
        q.prepare(1, SyncMode::FAST_SYNC);
        assert_eq!(0, q.results(false).await.len(), "new queue should have 0 results");

        // Schedule a batch of headers
        q.schedule(&chain, 1);
        assert!(!q.idle(), "queue should not be idle");
        assert_eq!(chain.len(), q.pending_blocks());
        // Only non-empty receipts get added to task-queue
        assert_eq!(64, q.pending_receipts());
        // Items are now queued for downloading, next step is that we tell the queue that a
        // certain peer will deliver them for us
        {
            let peer = dummy_peer("peer-1");
            let (req, _, throttle) = q.reserve_bodies(&peer, 50);
            assert!(throttle, "should throttle (queue size is only 10)");
            // But we should still get the first things to fetch
            let req = req.expect("fetch request");
            assert_eq!(5, req.headers.len());
            assert_eq!(1, header_number(&req.headers[0]));
        }
        assert_eq!(num_blocks - 10, q.state.lock().unwrap().block.task_queue.len());
        assert_eq!(num_receipts, q.state.lock().unwrap().receipt.task_queue.len());
        {
            let peer = dummy_peer("peer-2");
            let (req, _, throttle) = q.reserve_bodies(&peer, 50);
            // The second peer should hit throttling
            assert!(throttle);
            // And not get any fetches at all, since it was throttled to begin with
            assert!(req.is_none(), "should have no fetches");
        }
        assert_eq!(num_blocks - 10, q.state.lock().unwrap().block.task_queue.len());
        assert_eq!(num_receipts, q.state.lock().unwrap().receipt.task_queue.len());
        {
            // The receipt delivering peer should not be affected by the throttling of body
            // deliveries
            let peer = dummy_peer("peer-3");
            let (req, _, throttle) = q.reserve_receipts(&peer, 50);
            assert!(throttle, "should throttle");
            let req = req.expect("fetch request");
            assert_eq!(5, req.headers.len());
            assert_eq!(1, header_number(&req.headers[0]));
        }
        assert_eq!(num_blocks - 10, q.state.lock().unwrap().block.task_queue.len());
        assert_eq!(num_receipts - 5, q.state.lock().unwrap().receipt.task_queue.len());
        assert_eq!(0, q.result_cache.completed_count_for_test());
    }

    #[test]
    fn empty_blocks() {
        let chain = make_headers(128, true);
        let num_blocks = chain.len();

        let q = Queue::new(10, 10);
        q.prepare(1, SyncMode::FAST_SYNC);
        // Schedule a batch of headers
        q.schedule(&chain, 1);
        assert!(!q.idle(), "queue should not be idle");
        assert_eq!(chain.len(), q.pending_blocks());
        assert_eq!(0, q.pending_receipts());
        // They won't be processable, because the fetchresults haven't been created yet
        assert_eq!(0, q.result_cache.completed_count_for_test());

        // Items are now queued for downloading, next step is that we tell the queue that a
        // certain peer will deliver them for us. That should trigger all of them to suddenly
        // become 'done'
        {
            let peer = dummy_peer("peer-1");
            let (req, _, _) = q.reserve_bodies(&peer, 50);
            // there should be nothing to fetch, blocks are empty
            assert!(req.is_none(), "there should be no body fetch tasks remaining");
        }
        assert_eq!(num_blocks - 10, q.state.lock().unwrap().block.task_queue.len());
        assert_eq!(0, q.state.lock().unwrap().receipt.task_queue.len());
        {
            let peer = dummy_peer("peer-3");
            let (req, _, _) = q.reserve_receipts(&peer, 50);
            assert!(req.is_none(), "there should be no receipt fetch tasks remaining");
        }
        assert_eq!(num_blocks - 10, q.state.lock().unwrap().block.task_queue.len());
        assert_eq!(0, q.state.lock().unwrap().receipt.task_queue.len());
        assert_eq!(10, q.result_cache.completed_count_for_test());
    }
}
