//! Port of `eth/downloader/statesync.go`: the eth/65-66 state trie download over `GetNodeData`
//! (fast sync). The Go goroutines are tokio tasks, the select statements `tokio::select!`.
//!
//! Layout as in Go: `Downloader::state_fetcher` is the one long running task, it accepts
//! `StateSync` jobs and runs them through `run_state_sync`, which tracks the in-flight
//! requests (timeouts, dropped peers) and hands finished ones to the job's own loop
//! (`StateSync::loop_`), which assigns work to idle peers and feeds the answers to the trie
//! sync scheduler.

use super::downloader::{short, Downloader};
use super::error::{ErrKind, Error, Result};
use super::peer::PeerConnection;
use super::types::DataPack;
use quorum_common::Hash;
use quorum_crypto::keccak256;
use quorum_ethdb::{rawdb, IDEAL_BATCH_SIZE};
use quorum_p2p::util::Signal;
use quorum_state::{new_state_sync, StateSync as StateScheduler};
use quorum_trie::{SyncError, SyncPath, SyncResult};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// Go `trieTask`: a single trie node download task, containing a set of peers already
/// attempted retrieval from to detect stalled syncs and abort.
struct TrieTask {
    path: SyncPath,
    attempts: HashSet<String>,
}

/// Go `codeTask`: a single byte code download task.
struct CodeTask {
    attempts: HashSet<String>,
}

/// Go `stateReq`: a batch of state fetch requests grouped together into a single data
/// retrieval network packet.
pub(super) struct StateReq {
    /// Number of items requested for download (max is 384, so u16 is sufficient)
    n_items: u16,
    /// Trie node download tasks to track previous attempts
    trie_tasks: HashMap<Hash, TrieTask>,
    /// Byte code download tasks to track previous attempts
    code_tasks: HashMap<Hash, CodeTask>,
    /// Maximum round trip time for this to complete
    timeout: Duration,
    /// Peer that we're requesting from
    peer: Arc<PeerConnection>,
    /// Time when the packet was delivered (independent when we process it)
    delivered: Instant,
    /// Response data of the peer (`None` for timeouts)
    response: Option<Vec<Vec<u8>>>,
    /// Flag whether the peer dropped off early
    dropped: bool,
    /// Ack fired by the fetcher once the request is tracked and put on the wire. The sync loop
    /// waits for it before assigning more tasks, as Go's unbuffered `trackStateReq` send does.
    ready: Option<tokio::sync::oneshot::Sender<()>>,
}

impl StateReq {
    /// Go `timedOut`.
    fn timed_out(&self) -> bool {
        self.response.is_none()
    }
}

/// Go `stateSync`: schedules requests for downloading a particular state trie defined by a
/// given state root.
pub(super) struct StateSync {
    d: Arc<Downloader>,
    /// State root currently being synced
    pub(super) root: Hash,
    /// The scheduler, taken by `run`
    sched: Mutex<Option<StateScheduler>>,
    /// Signalled once the sync loop starts
    started: Signal,
    /// Finished requests handed to the loop (Go's unbuffered `deliver`). Everything still in the
    /// queue when a job ends is made idle in `spindown_state_sync`, so nothing is lost.
    deliver: Mutex<VecDeque<StateReq>>,
    /// Wakes the loop when a finished request is queued for processing
    deliver_notify: tokio::sync::Notify,
    /// Signal a termination request
    cancel: Signal,
    /// Signalled when the sync has terminated
    pub(super) done: Signal,
    /// Any error hit during sync (set before completion)
    err: Mutex<Option<Error>>,
}

/// Go `Hash.TerminalString`.
fn terminal(h: &Hash) -> String {
    format!("{}…{}", hex::encode(&h.0[..3]), hex::encode(&h.0[29..]))
}

impl StateSync {
    /// Go `newStateSync`: creates a new state trie download scheduler. This method does not
    /// yet start the sync.
    pub(super) fn new(d: Arc<Downloader>, root: Hash) -> Arc<StateSync> {
        let db: Arc<dyn quorum_ethdb::KeyValueReader + Send + Sync> = d.state_db.clone();
        let sched = new_state_sync(root, db, d.state_bloom.clone(), None);
        Arc::new(StateSync {
            d,
            root,
            sched: Mutex::new(Some(sched)),
            started: Signal::new(),
            deliver: Mutex::new(VecDeque::new()),
            deliver_notify: tokio::sync::Notify::new(),
            cancel: Signal::new(),
            done: Signal::new(),
            err: Mutex::new(None),
        })
    }

    /// Go `run`: starts the task assignment and response processing loop, blocking until it
    /// finishes, and finally notifying any tasks waiting for the loop to finish.
    async fn run(self: Arc<Self>) {
        self.started.fire();
        // Go: `if s.d.snapSync { s.err = s.d.SnapSyncer.Sync(s.root, s.cancel) } else { s.loop() }`
        let r = if self.d.snap_sync.load(std::sync::atomic::Ordering::SeqCst) {
            self.d.snap_syncer.sync(self.root, self.cancel.clone()).await.map_err(|_| Error::new(ErrKind::SnapCancelled))
        } else {
            self.loop_().await
        };
        *self.err.lock().unwrap() = r.err();
        self.done.fire();
    }

    /// Go `Wait`: blocks until the sync is done or canceled.
    pub(super) async fn wait(&self) -> Result<()> {
        self.done.wait().await;
        match &*self.err.lock().unwrap() {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    /// The error of a finished sync.
    pub(super) fn err(&self) -> Option<Error> {
        self.err.lock().unwrap().clone()
    }

    /// Go `Cancel`: cancels the sync and waits until it has shut down.
    pub(super) async fn cancel(&self) -> Result<()> {
        self.cancel.fire();
        self.wait().await
    }

    /// Go `loop`: the main event loop of a state trie sync. It is responsible for the
    /// assignment of new tasks to peers (including sending it to them) as well as for the
    /// processing of inbound data. Note, that the loop does not directly receive data from
    /// peers, rather those are buffered up in the downloader and pushed here async. The
    /// reason is to decouple processing from data receipt and timeouts.
    async fn loop_(&self) -> Result<()> {
        // Listen for new peer events to assign tasks to them
        let (mut new_peer, _sub) = self.d.peers.subscribe_new_peers();
        let sched = self.sched.lock().unwrap().take().expect("state sync runs once");
        let mut st = Loop { s: self, sched, trie_tasks: HashMap::new(), code_tasks: HashMap::new(), num_uncommitted: 0, bytes_uncommitted: 0 };
        let r = st.run_loop(&mut new_peer).await;
        // Go's deferred final commit
        let cerr = st.commit(true);
        match r {
            Ok(()) => cerr,
            Err(e) => Err(e),
        }
    }
}

/// The state of the sync loop (the fields of Go's `stateSync` only the loop touches).
struct Loop<'a> {
    s: &'a StateSync,
    sched: StateScheduler,
    /// Set of trie node tasks currently queued for retrieval
    trie_tasks: HashMap<Hash, TrieTask>,
    /// Set of byte code tasks currently queued for retrieval
    code_tasks: HashMap<Hash, CodeTask>,
    num_uncommitted: usize,
    bytes_uncommitted: usize,
}

impl Loop<'_> {
    async fn run_loop(&mut self, new_peer: &mut mpsc::UnboundedReceiver<Arc<PeerConnection>>) -> Result<()> {
        let d = &self.s.d;
        // Keep assigning new tasks until the sync completes or aborts
        while self.sched.pending() > 0 {
            self.commit(false)?;
            self.assign_tasks().await;
            // Take a delivered response, or wait for something to happen. The queue is checked
            // before waiting so a notification that was already consumed never delays a response.
            let queued = { self.s.deliver.lock().unwrap().pop_front() };
            let req = if let Some(req) = queued {
                req
            } else {
                let cancel = d.cancel_signal();
                tokio::select! {
                    _ = new_peer.recv() => {
                        // New peer arrived, try to assign it download tasks
                        continue;
                    }
                    _ = self.s.cancel.wait() => return Err(Error::new(ErrKind::CancelStateFetch)),
                    _ = cancel.wait() => return Err(Error::new(ErrKind::Canceled)),
                    _ = self.s.deliver_notify.notified() => {}
                }
                match { self.s.deliver.lock().unwrap().pop_front() } {
                    Some(req) => req,
                    None => continue,
                }
            };
            self.process_delivery(req)?;
        }
        Ok(())
    }

    /// Go's `case req := <-s.deliver` body: processes one response, disconnect or timeout.
    fn process_delivery(&mut self, req: StateReq) -> Result<()> {
        let d = &self.s.d;
        // Response, disconnect or timeout triggered, drop the peer if stalling
        quorum_log::trace!("Received node data response", "peer" => req.peer.id.as_str(), "count" => req.response.as_ref().map_or(0, |r| r.len()), "dropped" => req.dropped, "timeout" => (!req.dropped && req.timed_out()));
        if req.n_items <= 2 && !req.dropped && req.timed_out() {
            // 2 items are the minimum requested, if even that times out, we've no use of
            // this peer at the moment.
            quorum_log::warn!("Stalling state sync, dropping peer", "peer" => req.peer.id.as_str());
            match &d.drop_peer {
                None => {
                    // The dropPeer method is nil when `--copydb` is used for a local copy.
                    // Timeouts can occur if e.g. compaction hits at the wrong time, and can be ignored
                    quorum_log::warn!("Downloader wants to drop peer, but peerdrop-function is not set", "peer" => req.peer.id.as_str());
                }
                Some(f) => {
                    f(&req.peer.id);
                    // If this peer was the master peer, abort sync immediately
                    let master = req.peer.id == d.cancel_peer();
                    if master {
                        d.cancel();
                        return Err(Error::new(ErrKind::Timeout));
                    }
                }
            }
        }
        // Process all the received blobs and check for stale delivery
        let delivered_at = req.delivered;
        let peer = req.peer.clone();
        let (delivered, err) = self.process(req);
        peer.set_node_data_idle(delivered, delivered_at);
        if let Err(err) = err {
            quorum_log::warn!("Node data write error", "err" => err.to_string());
            return Err(err);
        }
        Ok(())
    }

    /// Go `commit`.
    fn commit(&mut self, force: bool) -> Result<()> {
        if !force && self.bytes_uncommitted < IDEAL_BATCH_SIZE {
            return Ok(());
        }
        let start = Instant::now();
        let b = self.s.d.state_db.new_batch();
        self.sched.commit_batch(&*b).map_err(|e| Error::other(e.to_string()))?;
        b.write().map_err(|e| Error::other(format!("DB write error: {e}")))?;
        self.update_stats(self.num_uncommitted, 0, 0, start.elapsed());
        self.num_uncommitted = 0;
        self.bytes_uncommitted = 0;
        Ok(())
    }

    /// Go `assignTasks`: attempts to assign new tasks to all idle peers, either from the
    /// batch currently being retried, or fetching new data from the trie sync itself.
    async fn assign_tasks(&mut self) {
        let d = self.s.d.clone();
        // Iterate over all idle peers and try to assign them state fetches
        let (peers, _) = d.peers.node_data_idle_peers();
        for p in peers {
            // Assign a batch of fetches proportional to the estimated latency/bandwidth
            let cap = p.node_data_capacity(d.request_rtt());
            let mut req = StateReq {
                n_items: 0,
                trie_tasks: HashMap::new(),
                code_tasks: HashMap::new(),
                timeout: d.request_ttl(),
                peer: p.clone(),
                delivered: Instant::now(),
                response: None,
                dropped: false,
                ready: None,
            };
            let (nodes, _paths, codes) = self.fill_tasks(cap, &mut req);

            // If the peer was assigned tasks to fetch, hand the request to the state fetcher,
            // which registers it and sends it (as Go's unbuffered trackStateReq makes sure the
            // request is tracked before it goes on the wire).
            if nodes.len() + codes.len() > 0 {
                quorum_log::trace!("Requesting batch of state data", "peer" => short(&p.id), "nodes" => nodes.len(), "codes" => codes.len(), "root" => format!("{:x}", self.s.root));
                let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
                req.ready = Some(ready_tx);
                let cancel = d.cancel_signal();
                let sent = tokio::select! {
                    r = d.track_state_req_tx.send(req) => r.is_ok(),
                    _ = self.s.cancel.wait() => false,
                    _ = cancel.wait() => false,
                };
                if sent {
                    // Wait until the fetcher has registered the request and marked the peer busy.
                    // Without this the loop could come back, still see the peer as idle and
                    // assign it a second request before the first one is tracked and sent.
                    tokio::select! {
                        _ = ready_rx => {}
                        _ = self.s.cancel.wait() => {}
                        _ = cancel.wait() => {}
                    }
                }
            }
        }
    }

    /// Go `fillTasks`: fills the given request object with a maximum of n state download
    /// tasks to send to the remote peer.
    fn fill_tasks(&mut self, n: usize, req: &mut StateReq) -> (Vec<Hash>, Vec<SyncPath>, Vec<Hash>) {
        // Refill available tasks from the scheduler.
        let queued = self.trie_tasks.len() + self.code_tasks.len();
        if n > queued {
            let (nodes, paths, codes) = self.sched.missing(n - queued);
            for (hash, path) in nodes.into_iter().zip(paths) {
                self.trie_tasks.insert(hash, TrieTask { path, attempts: HashSet::new() });
            }
            for hash in codes {
                self.code_tasks.insert(hash, CodeTask { attempts: HashSet::new() });
            }
        }
        // Find tasks that haven't been tried with the request's peer. Prefer code over trie
        // nodes as those can be written to disk and forgotten about.
        let mut nodes = Vec::with_capacity(n);
        let mut paths = Vec::with_capacity(n);
        let mut codes = Vec::with_capacity(n);

        let id = req.peer.id.clone();
        let hashes: Vec<Hash> = self.code_tasks.keys().cloned().collect();
        for hash in hashes {
            // Stop when we've gathered enough requests
            if nodes.len() + codes.len() == n {
                break;
            }
            // Skip any requests we've already tried from this peer
            if self.code_tasks[&hash].attempts.contains(&id) {
                continue;
            }
            // Assign the request to this peer
            let mut t = self.code_tasks.remove(&hash).unwrap();
            t.attempts.insert(id.clone());
            codes.push(hash);
            req.code_tasks.insert(hash, t);
        }
        let hashes: Vec<Hash> = self.trie_tasks.keys().cloned().collect();
        for hash in hashes {
            if nodes.len() + codes.len() == n {
                break;
            }
            if self.trie_tasks[&hash].attempts.contains(&id) {
                continue;
            }
            let mut t = self.trie_tasks.remove(&hash).unwrap();
            t.attempts.insert(id.clone());
            nodes.push(hash);
            paths.push(t.path.clone());
            req.trie_tasks.insert(hash, t);
        }
        req.n_items = (nodes.len() + codes.len()) as u16;
        (nodes, paths, codes)
    }

    /// Go `process`: iterates over a batch of delivered state data, injecting each item into
    /// a running state sync, re-queuing any items that were requested but not delivered.
    /// Returns whether the peer actually managed to deliver anything of value, and any error
    /// that occurred.
    fn process(&mut self, mut req: StateReq) -> (usize, Result<()>) {
        // Collect processing stats and update progress if valid data was received
        let (mut duplicate, mut unexpected, mut successful) = (0, 0, 0);
        let start = Instant::now();
        let r = self.process_inner(&mut req, &mut duplicate, &mut unexpected, &mut successful);
        if duplicate > 0 || unexpected > 0 {
            self.update_stats(0, duplicate, unexpected, start.elapsed());
        }
        (successful, r)
    }

    fn process_inner(&mut self, req: &mut StateReq, duplicate: &mut usize, unexpected: &mut usize, successful: &mut usize) -> Result<()> {
        // Iterate over all the delivered data and inject one-by-one into the trie
        let response = req.response.clone().unwrap_or_default();
        for blob in &response {
            let (hash, r) = self.process_node_data(blob);
            match r {
                Ok(()) => {
                    self.num_uncommitted += 1;
                    self.bytes_uncommitted += blob.len();
                    *successful += 1;
                }
                Err(SyncError::NotRequested) => *unexpected += 1,
                Err(SyncError::AlreadyProcessed) => *duplicate += 1,
                Err(e) => return Err(Error::other(format!("invalid state node {}: {}", terminal(&hash), e))),
            }
            // Delete from both queues (one delivery is enough for the syncer)
            req.trie_tasks.remove(&hash);
            req.code_tasks.remove(&hash);
        }
        // Put unfulfilled tasks back into the retry queue
        let npeers = self.s.d.peers.len();
        let id = req.peer.id.clone();
        let delivered_something = !response.is_empty() || req.timed_out();
        for (hash, mut task) in std::mem::take(&mut req.trie_tasks) {
            // If the node did deliver something, missing items may be due to a protocol
            // limit or a previous timeout + delayed delivery. Both cases should permit
            // the node to retry the missing items (to avoid single-peer stalls).
            if delivered_something {
                task.attempts.remove(&id);
            }
            // If we've requested the node too many times already, it may be a malicious
            // sync where nobody has the right data. Abort.
            if task.attempts.len() >= npeers {
                return Err(Error::other(format!("trie node {} failed with all peers ({} tries, {} peers)", terminal(&hash), task.attempts.len(), npeers)));
            }
            // Missing item, place into the retry queue.
            self.trie_tasks.insert(hash, task);
        }
        for (hash, mut task) in std::mem::take(&mut req.code_tasks) {
            if delivered_something {
                task.attempts.remove(&id);
            }
            if task.attempts.len() >= npeers {
                return Err(Error::other(format!("byte code {} failed with all peers ({} tries, {} peers)", terminal(&hash), task.attempts.len(), npeers)));
            }
            self.code_tasks.insert(hash, task);
        }
        Ok(())
    }

    /// Go `processNodeData`: tries to inject a trie node data blob delivered from a remote
    /// peer into the state trie, returning whether anything useful was written or any error
    /// occurred.
    fn process_node_data(&mut self, blob: &[u8]) -> (Hash, std::result::Result<(), SyncError>) {
        let hash = keccak256(blob);
        let r = self.sched.process(SyncResult { hash, data: blob.to_vec() });
        (hash, r)
    }

    /// Go `updateStats`: bumps the various state sync progress counters and displays a log
    /// message for the user to see.
    fn update_stats(&self, written: usize, duplicate: usize, unexpected: usize, duration: Duration) {
        let d = &self.s.d;
        let mut stats = d.stats.write().unwrap();
        stats.state_pending = self.sched.pending() as u64;
        stats.state_processed += written as u64;
        stats.state_duplicate += duplicate as u64;
        stats.state_unexpected += unexpected as u64;

        if written > 0 || duplicate > 0 || unexpected > 0 {
            quorum_log::info!(
                "Imported new state entries",
                "count" => written,
                "elapsed" => format!("{duration:?}"),
                "processed" => stats.state_processed,
                "pending" => stats.state_pending,
                "trieretry" => self.trie_tasks.len(),
                "coderetry" => self.code_tasks.len(),
                "duplicate" => stats.state_duplicate,
                "unexpected" => stats.state_unexpected
            );
        }
        if written > 0 {
            rawdb::write_fast_trie_progress(&*d.state_db, stats.state_processed);
        }
    }
}

/// An in-flight request with its timer.
struct Active {
    id: u64,
    req: StateReq,
    timer: AbortHandle,
}

/// The body of Go's `case req := <-d.trackStateReq` of `runStateSync`: registers the request as
/// active and starts its timeout.
fn track_request(active: &mut HashMap<String, Active>, finished: &mut VecDeque<StateReq>, next_id: &mut u64, timeout_tx: &mpsc::UnboundedSender<(String, u64)>, req: StateReq) {
    // If an active request already exists for this peer, we have a problem.
    // In theory the trie node schedule must never assign two requests to the
    // same peer. In practice however, a peer might receive a request,
    // disconnect and immediately reconnect before the previous times out. In
    // this case the first request is never honored, alas we must not
    // silently overwrite it, as that causes valid requests to go missing and
    // sync to get stuck.
    if let Some(old) = active.remove(&req.peer.id) {
        quorum_log::warn!("Busy peer assigned new state fetch", "peer" => old.req.peer.id.as_str());
        // Move the previous request to the finished set
        old.timer.abort();
        let mut o = old.req;
        o.dropped = true;
        o.delivered = Instant::now();
        finished.push_back(o);
    }
    // Start a timer to notify the sync loop if the peer stalled.
    let id = *next_id;
    *next_id += 1;
    let (tx, peer_id, d) = (timeout_tx.clone(), req.peer.id.clone(), req.timeout);
    let timer = tokio::spawn(async move {
        tokio::time::sleep(d).await;
        let _ = tx.send((peer_id, id));
    })
    .abort_handle();
    active.insert(req.peer.id.clone(), Active { id, req, timer });
}

impl Downloader {
    /// Go `syncState`: starts downloading state with the given root hash.
    pub(super) async fn sync_state(self: &Arc<Self>, root: Hash) -> Arc<StateSync> {
        // Create the state sync
        self.state_syncs_started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let s = StateSync::new(self.clone(), root);
        let quit = self.quit.clone();
        tokio::select! {
            r = self.state_sync_start_tx.send(s.clone()) => {
                if r.is_ok() {
                    // If we tell the statesync to restart with a new root, we also need to
                    // wait for it to actually also start -- when old requests have timed out
                    // or been delivered
                    tokio::select! {
                        _ = s.started.wait() => {}
                        _ = quit.wait() => {
                            *s.err.lock().unwrap() = Some(Error::new(ErrKind::CancelStateFetch));
                            s.done.fire();
                        }
                    }
                } else {
                    *s.err.lock().unwrap() = Some(Error::new(ErrKind::CancelStateFetch));
                    s.done.fire();
                }
            }
            _ = quit.wait() => {
                *s.err.lock().unwrap() = Some(Error::new(ErrKind::CancelStateFetch));
                s.done.fire();
            }
        }
        s
    }

    /// Go `stateFetcher`: manages the active state sync and accepts requests on its behalf.
    pub(super) async fn state_fetcher(
        this: std::sync::Weak<Downloader>,
        quit: Signal,
        mut start_rx: mpsc::Receiver<Arc<StateSync>>,
        mut state_rx: mpsc::Receiver<DataPack>,
        mut track_rx: mpsc::Receiver<StateReq>,
    ) {
        loop {
            tokio::select! {
                s = start_rx.recv() => {
                    let Some(s) = s else { return };
                    let Some(d) = this.upgrade() else { return };
                    let mut next = Some(s);
                    while let Some(n) = next {
                        next = d.run_state_sync(n, &mut start_rx, &mut state_rx, &mut track_rx).await;
                    }
                }
                _ = state_rx.recv() => {
                    // Ignore state responses while no sync is running.
                }
                _ = quit.wait() => return,
            }
        }
    }

    /// Go `runStateSync`: runs a state synchronisation until it completes or another root
    /// hash is requested to be switched over to.
    async fn run_state_sync(
        self: &Arc<Self>,
        s: Arc<StateSync>,
        start_rx: &mut mpsc::Receiver<Arc<StateSync>>,
        state_rx: &mut mpsc::Receiver<DataPack>,
        track_rx: &mut mpsc::Receiver<StateReq>,
    ) -> Option<Arc<StateSync>> {
        let mut active: HashMap<String, Active> = HashMap::new(); // Currently in-flight requests
        let mut finished: VecDeque<StateReq> = VecDeque::new(); // Completed or failed requests
        let (timeout_tx, mut timeout_rx) = mpsc::unbounded_channel::<(String, u64)>(); // Timed out active requests
        let mut next_id = 0u64;
        quorum_log::trace!("State sync starting", "root" => format!("{:x}", s.root));

        tokio::spawn(s.clone().run());

        // Listen for peer departure events to cancel assigned tasks
        let (mut peer_drop, _sub) = self.peers.subscribe_peer_drops();
        let quit = self.quit.clone();

        let next = loop {
            // Hand all finished requests to the sync loop's queue (Go's unbuffered `s.deliver`).
            // Unlike a channel send, queuing never blocks: the loop may be busy assigning tasks
            // or the fetcher may be about to spindown, which drains the queue and idles peers.
            if !finished.is_empty() {
                s.deliver.lock().unwrap().extend(finished.drain(..));
                s.deliver_notify.notify_one();
            }
            tokio::select! {
                // The stateSync lifecycle:
                next = start_rx.recv() => {
                    while track_rx.try_recv().is_ok() {}
                    self.spindown_state_sync(&s, &mut active, &mut finished, state_rx, &mut timeout_rx, &mut peer_drop).await;
                    break next;
                }
                _ = s.done.wait() => {
                    // Requests queued but not yet tracked were never sent to a peer.
                    while track_rx.try_recv().is_ok() {}
                    self.spindown_state_sync(&s, &mut active, &mut finished, state_rx, &mut timeout_rx, &mut peer_drop).await;
                    break None;
                }
                _ = quit.wait() => {
                    // Go's quitCh is only observed by the outer fetcher loop; make the job
                    // end so nothing waits for it.
                    s.cancel.fire();
                    while track_rx.try_recv().is_ok() {}
                    self.spindown_state_sync(&s, &mut active, &mut finished, state_rx, &mut timeout_rx, &mut peer_drop).await;
                    break None;
                }

                // Handle incoming state packs:
                pack = state_rx.recv() => {
                    let Some(pack) = pack else { break None };
                    // Discard any data not requested (or previously timed out). A request is
                    // tracked and sent in the same step, so an answer can only match an active
                    // request (or a stale answer to a timed-out one).
                    let found = active.remove(pack.peer_id());
                    let Some(a) = found else {
                        quorum_log::debug!("Unrequested node data", "peer" => pack.peer_id(), "len" => pack.items());
                        continue;
                    };
                    // Finalize the request and queue up for processing
                    a.timer.abort();
                    let mut req = a.req;
                    let DataPack::States { states, .. } = pack else { unreachable!() };
                    req.response = Some(states);
                    req.delivered = Instant::now();
                    finished.push_back(req);
                }

                // Handle dropped peer connections:
                p = peer_drop.recv() => {
                    let Some(p) = p else { continue };
                    // Skip if no request is currently pending
                    let Some(a) = active.remove(&p.id) else { continue };
                    // Finalize the request and queue up for processing
                    a.timer.abort();
                    let mut req = a.req;
                    req.dropped = true;
                    req.delivered = Instant::now();
                    finished.push_back(req);
                }

                // Handle timed-out requests:
                t = timeout_rx.recv() => {
                    let Some((peer_id, id)) = t else { continue };
                    // If the peer is already requesting something else, ignore the stale
                    // timeout. This can happen when the timeout and the delivery happens
                    // simultaneously, causing both pathways to trigger.
                    if active.get(&peer_id).map(|a| a.id) != Some(id) {
                        continue;
                    }
                    let a = active.remove(&peer_id).unwrap();
                    let mut req = a.req;
                    req.delivered = Instant::now();
                    // Move the timed out data back into the download queue
                    finished.push_back(req);
                }

                // Track outgoing state requests and send them on the wire right after tracking
                // (Go: the unbuffered `d.trackStateReq <- req` in assignTasks is received here,
                // then assignTasks calls fetchNodeData; doing both here closes the window where
                // a cancellation could leave a sent request untracked).
                req = track_rx.recv() => {
                    let Some(mut req) = req else { break None };
                    let ready = req.ready.take();
                    let mut hashes: Vec<Hash> = req.trie_tasks.keys().cloned().collect();
                    hashes.extend(req.code_tasks.keys().cloned());
                    let peer = req.peer.clone();
                    track_request(&mut active, &mut finished, &mut next_id, &timeout_tx, req);
                    let _ = peer.fetch_node_data(hashes);
                    // The peer is registered as busy now; let the loop assign more tasks.
                    if let Some(ready) = ready {
                        let _ = ready.send(());
                    }
                }
            }
        };
        // Cancel active request timers on exit. Also set peers to idle so they're available
        // for the next sync.
        for (_, a) in active.drain() {
            a.timer.abort();
            a.req.peer.set_node_data_idle(a.req.n_items as usize, Instant::now());
        }
        // Go's `defer s.Cancel()`
        let _ = s.cancel().await;
        next
    }

    /// Go `spindownStateSync`: 'drains' the outstanding requests; some will be delivered and
    /// other will time out. This is to ensure that when the next stateSync starts working,
    /// all peers are marked as idle and de facto _are_ idle.
    async fn spindown_state_sync(
        &self,
        s: &StateSync,
        active: &mut HashMap<String, Active>,
        finished: &mut VecDeque<StateReq>,
        state_rx: &mut mpsc::Receiver<DataPack>,
        timeout_rx: &mut mpsc::UnboundedReceiver<(String, u64)>,
        peer_drop: &mut mpsc::UnboundedReceiver<Arc<PeerConnection>>,
    ) {
        quorum_log::trace!("State sync spinning down", "active" => active.len(), "finished" => finished.len());
        let quit = self.quit.clone();
        while !active.is_empty() {
            let (key, reason): (Option<String>, &str) = tokio::select! {
                // Handle (drop) incoming state packs:
                pack = state_rx.recv() => match pack {
                    Some(p) => (Some(p.peer_id().to_string()), "delivered"),
                    None => return,
                },
                // Handle dropped peer connections:
                p = peer_drop.recv() => match p {
                    Some(p) => (Some(p.id.clone()), "peerdrop"),
                    None => return,
                },
                // Handle timed-out requests:
                t = timeout_rx.recv() => match t {
                    Some((peer, id)) if active.get(&peer).map(|a| a.id) == Some(id) => (Some(peer), "timeout"),
                    Some(_) => (None, ""),
                    None => return,
                },
                _ = quit.wait() => return,
            };
            let Some(key) = key else { continue };
            let Some(a) = active.remove(&key) else { continue };
            quorum_log::trace!("State peer marked idle (spindown)", "peer" => short(&key), "req.items" => a.req.n_items as usize, "reason" => reason);
            a.timer.abort();
            a.req.peer.set_node_data_idle(a.req.n_items as usize, Instant::now());
        }
        // The 'finished' set and the delivered queue contain responses that we were going to
        // pass to processing. Those are now moot, but we still need to set those peers as
        // idle, which would otherwise have been done after processing.
        for req in finished.drain(..).chain(s.deliver.lock().unwrap().drain(..)) {
            req.peer.set_node_data_idle(req.n_items as usize, Instant::now());
        }
    }
}
