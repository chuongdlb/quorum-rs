//! Port of `core/bloombits/matcher.go` and `scheduler.go`.
//!
//! Differences from Go (concurrency only, results are the same):
//!  * Go builds a daisy-chain of goroutines and channels (source -> one sub-matcher per
//!    address/topic rule -> sink) plus one scheduler pipeline per bloom bit and a distributor
//!    goroutine. Here one worker thread per session walks the sections in windows of the result
//!    buffer size, running the sub-matchers one after the other over the whole window, so every
//!    window still hands the retrievers a batch of sections per bit. A sub-matcher only asks for
//!    the sections the previous ones matched, as in Go.
//!  * The distributor's channel selects are a `Mutex` + `Condvar` state machine (`State`); the
//!    per-bit schedulers' request deduplication/caching is the `pending` set and `cache`.
//!  * The `mux` channel of `Multiplex` carries the retrieval together with its reply sender
//!    instead of a channel of channels.
//!  * `Multiplex` delivers a failed retrieval before closing the session; Go closes first, which
//!    waits for that very delivery.

use quorum_common::bitutil::{and_bytes, or_bytes, test_bytes};
use quorum_common::keccak256;
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// bloomIndexes represents the bit indexes inside the bloom filter that belong to some key.
type BloomIndexes = [usize; 3];

/// calcBloomIndexes returns the bloom filter bit indexes belonging to the given key.
fn calc_bloom_indexes(b: &[u8]) -> BloomIndexes {
    let b = keccak256(b).0;
    let mut idxs = [0usize; 3];
    for (i, idx) in idxs.iter_mut().enumerate() {
        *idx = (((b[2 * i] as usize) << 8) & 2047) + b[2 * i + 1] as usize;
    }
    idxs
}

/// Retrieval represents a request for retrieval task assignments for a given bit with the given
/// number of fetch elements, or a response for such a request. It can also have the actual
/// results set to be used as a delivery data struct.
///
/// The context and error fields are used by the light client to terminate matching early if an
/// error is encountered on some path of the pipeline.
#[derive(Default)]
pub struct Retrieval {
    pub bit: usize,
    pub sections: Vec<u64>,
    pub bitsets: Vec<Vec<u8>>,

    pub context: Option<Arc<dyn Any + Send + Sync>>,
    pub error: Option<String>,
}

#[derive(Default)]
struct State {
    /// Delivered bit vectors, kept across sessions (the schedulers' cached responses).
    cache: HashMap<(usize, u64), Vec<u8>>,
    /// Requested but not yet delivered (the schedulers' responses without data).
    pending: HashSet<(usize, u64)>,
    /// Per-bit list of section requests, ordered by section number
    requests: HashMap<usize, Vec<u64>>,
    /// Bits with pending requests but not allocated to any retriever
    unallocs: HashSet<usize>,
    /// Number of active allocations to handle graceful shutdown requests
    allocs: usize,
}

/// Matcher is a pipelined system of schedulers and logic matchers which perform binary AND/OR
/// operations on the bit-streams, creating a stream of potential blocks to inspect for data
/// content.
pub struct Matcher {
    /// Size of the data batches to filter on
    section_size: u64,
    /// Filter the system is matching for
    filters: Vec<Vec<BloomIndexes>>,
    state: Mutex<State>,
    cv: Condvar,
    /// Atomic flag whether a session is starting
    running: AtomicBool,
}

impl Matcher {
    /// NewMatcher creates a new pipeline for retrieving bloom bit streams and doing address and
    /// topic filtering on them. Setting a filter component to `None` is allowed and will result
    /// in that filter rule being skipped (OR 0x11...1).
    pub fn new(section_size: u64, filters: &[Vec<Option<Vec<u8>>>]) -> Arc<Matcher> {
        // Calculate the bloom bit indexes for the groups we're interested in
        let mut out = Vec::new();
        for filter in filters {
            // Gather the bit indexes of the filter rule, special casing the nil filter
            if filter.is_empty() {
                continue;
            }
            let mut bloom_bits = Vec::with_capacity(filter.len());
            let mut skip = false;
            for clause in filter {
                match clause {
                    None => {
                        skip = true;
                        break;
                    }
                    Some(c) => bloom_bits.push(calc_bloom_indexes(c)),
                }
            }
            // Accumulate the filter rules if no nil rule was within
            if !skip {
                out.push(bloom_bits);
            }
        }
        Arc::new(Matcher { section_size, filters: out, state: Mutex::new(State::default()), cv: Condvar::new(), running: AtomicBool::new(false) })
    }

    /// Start starts the matching process and returns a stream of bloom matches in a given range
    /// of blocks. If there are no more matches in the range, the result channel is closed (its
    /// sender dropped). `buffer` is the capacity of the result channel (Go `cap(results)`).
    pub fn start(
        self: &Arc<Self>,
        ctx: Option<Arc<dyn Any + Send + Sync>>,
        begin: u64,
        end: u64,
        results: SyncSender<u64>,
        buffer: usize,
    ) -> Result<Arc<MatcherSession>, String> {
        // Make sure we're not creating concurrent sessions
        if self.running.swap(true, Ordering::SeqCst) {
            return Err("matcher already running".into());
        }
        let _guard = scopeguard(&self.running);

        // Initiate a new matching round
        let session = Arc::new(MatcherSession {
            matcher: self.clone(),
            quit: AtomicBool::new(false),
            closed: Mutex::new(false),
            workers: Mutex::new(Vec::new()),
            ctx,
            err: Mutex::new(None),
        });
        {
            // scheduler.reset: forget requests that were never delivered; a new distributor
            // starts without queued work.
            let mut st = self.state.lock().unwrap();
            st.pending.clear();
            st.requests.clear();
            st.unallocs.clear();
        }
        let s2 = session.clone();
        let h = std::thread::spawn(move || s2.matcher.clone().run(begin, end, buffer.max(1), &s2, results));
        session.workers.lock().unwrap().push(h);
        Ok(session)
    }

    /// run: the source feeding section indexes into the chain of sub-matchers, and the sink
    /// delivering the matching block numbers (Go `run` plus the goroutine in `Start`).
    fn run(&self, begin: u64, end: u64, window: usize, session: &MatcherSession, results: SyncSender<u64>) {
        let ss = self.section_size;
        let (first_sec, last_sec) = (begin / ss, end / ss);
        let mut next = first_sec;
        while next <= last_sec {
            let upto = (next as u128 + window as u128 - 1).min(last_sec as u128) as u64;
            let mut active: Vec<(u64, Vec<u8>)> = (next..=upto).map(|s| (s, vec![0xffu8; (ss / 8) as usize])).collect();
            next = upto + 1;
            for stage in &self.filters {
                match self.sub_match(session, stage, active) {
                    Some(a) => active = a,
                    None => return,
                }
                if active.is_empty() {
                    break;
                }
            }
            // Read the output from the result sink and deliver to the user
            for (section, bitset) in active {
                // Calculate the first and last blocks of the section
                let section_start = section * ss;

                let first = section_start.max(begin);
                let last = (section_start + ss - 1).min(end);
                // Iterate over all the blocks in the section and return the matching ones
                let mut i = first;
                while i <= last {
                    // Skip the entire byte if no matches are found inside (and we're processing an entire byte!)
                    let nxt = bitset[((i - section_start) / 8) as usize];
                    if nxt == 0 {
                        if i % 8 == 0 {
                            i += 7;
                        }
                        i += 1;
                        continue;
                    }
                    // Some bit it set, do the actual submatching
                    let bit = 7 - i % 8;
                    if nxt & (1 << bit) != 0 && !send_until_quit(&results, i, session) {
                        return;
                    }
                    i += 1;
                }
            }
        }
    }

    /// subMatch filters the given partial matches for a set of addresses or topics, binary
    /// OR-ing those matches, then binary AND-ing the result to the incoming vector. The matches
    /// of each address/topic are calculated by fetching the given sections of the three bloom
    /// bit indexes belonging to that address/topic, and binary AND-ing those vectors together.
    /// Returns `None` if the session was closed meanwhile.
    fn sub_match(&self, session: &MatcherSession, bloom: &[BloomIndexes], source: Vec<(u64, Vec<u8>)>) -> Option<Vec<(u64, Vec<u8>)>> {
        // Multiplex the section indexes to all bit-schedulers
        {
            let mut st = self.state.lock().unwrap();
            for (section, _) in &source {
                for bits in bloom {
                    for &bit in bits {
                        st.schedule(bit, *section);
                    }
                }
            }
            self.cv.notify_all();
        }
        let ss8 = (self.section_size / 8) as usize;
        let mut results = Vec::with_capacity(source.len());
        for (section, bitset) in source {
            // Gather all the sub-results and merge them together
            let mut or_vector: Option<Vec<u8>> = None;
            for bits in bloom {
                let mut and_vector: Option<Vec<u8>> = None;
                for &bit in bits {
                    let data = self.wait_delivery(session, bit, section)?;
                    match &mut and_vector {
                        None => {
                            let mut v = vec![0u8; ss8];
                            let n = data.len().min(ss8);
                            v[..n].copy_from_slice(&data[..n]);
                            and_vector = Some(v);
                        }
                        Some(v) => {
                            let a = v.clone();
                            and_bytes(v, &a, &data);
                        }
                    }
                }
                let and_vector = and_vector.unwrap();
                match &mut or_vector {
                    None => or_vector = Some(and_vector),
                    Some(v) => {
                        let a = v.clone();
                        or_bytes(v, &a, &and_vector);
                    }
                }
            }
            let mut or_vector = or_vector.unwrap_or_else(|| vec![0u8; ss8]);
            let a = or_vector.clone();
            and_bytes(&mut or_vector, &a, &bitset);
            if test_bytes(&or_vector) {
                results.push((section, or_vector));
            }
        }
        Some(results)
    }

    /// Waits until the bit vector of the section was delivered, or the session is closed.
    fn wait_delivery(&self, session: &MatcherSession, bit: usize, section: u64) -> Option<Vec<u8>> {
        let mut st = self.state.lock().unwrap();
        loop {
            if let Some(d) = st.cache.get(&(bit, section)) {
                return Some(d.clone());
            }
            if session.quit.load(Ordering::SeqCst) {
                return None;
            }
            st = self.cv.wait(st).unwrap();
        }
    }
}

impl State {
    /// scheduler.scheduleRequests + the distributor's handling of a new request: deduplicate and
    /// queue the section for retrieval.
    fn schedule(&mut self, bit: usize, section: u64) {
        if self.cache.contains_key(&(bit, section)) || !self.pending.insert((bit, section)) {
            return;
        }
        let queue = self.requests.entry(bit).or_default();
        let new_bit = queue.is_empty();
        let index = queue.partition_point(|&s| s < section);
        queue.insert(index, section);
        // If it's a new bit, make it available to the waiting fetchers
        if new_bit {
            self.unallocs.insert(bit);
        }
    }
}

/// Sends on the bounded result channel until the consumer takes the value; false if the
/// session was closed or the consumer is gone.
fn send_until_quit(results: &SyncSender<u64>, mut v: u64, session: &MatcherSession) -> bool {
    let mut spins = 0u32;
    loop {
        if session.quit.load(Ordering::SeqCst) {
            return false;
        }
        match results.try_send(v) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(x)) => {
                v = x;
                spins += 1;
                if spins < 64 {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_micros(500));
                }
            }
        }
    }
}

struct RunningGuard<'a>(&'a AtomicBool);
impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
fn scopeguard(f: &AtomicBool) -> RunningGuard<'_> {
    RunningGuard(f)
}

/// MatcherSession is returned by a started matcher to be used as a terminator for the actively
/// running matching operation.
pub struct MatcherSession {
    matcher: Arc<Matcher>,
    /// Quit flag to request pipeline termination
    quit: AtomicBool,
    /// Ensures we only ever close once
    closed: Mutex<bool>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    /// Context used by the light client to abort filtering
    ctx: Option<Arc<dyn Any + Send + Sync>>,
    /// Global error to track retrieval failures deep in the chain
    err: Mutex<Option<String>>,
}

impl MatcherSession {
    /// Close stops the matching process and waits for all subprocesses to terminate before
    /// returning. Retrievals already handed out are waited for (they have to be delivered, an
    /// empty delivery is fine).
    pub fn close(&self) {
        let mut done = self.closed.lock().unwrap();
        if *done {
            return;
        }
        *done = true;
        // Signal termination and wait for all goroutines to tear down
        {
            let _st = self.matcher.state.lock().unwrap();
            self.quit.store(true, Ordering::SeqCst);
            self.matcher.cv.notify_all();
        }
        let handles: Vec<_> = self.workers.lock().unwrap().drain(..).collect();
        for h in handles {
            let _ = h.join();
        }
        // The distributor only ends once every allocation has been delivered back.
        let mut st = self.matcher.state.lock().unwrap();
        while st.allocs > 0 {
            st = self.matcher.cv.wait(st).unwrap();
        }
    }

    /// Error returns any failure encountered during the matching session.
    pub fn error(&self) -> Option<String> {
        self.err.lock().unwrap().clone()
    }

    /// allocateRetrieval assigns a bloom bit index to a client process that can either
    /// immediately request and fetch the section contents assigned to this bit or wait a little
    /// while for more sections to be requested.
    fn allocate_retrieval(&self) -> Option<usize> {
        let m = &self.matcher;
        let mut st = m.state.lock().unwrap();
        loop {
            if self.quit.load(Ordering::SeqCst) {
                return None;
            }
            if !st.unallocs.is_empty() {
                // find the lowest section-ed bit to assign
                let (mut bit, mut best) = (0usize, u64::MAX);
                for idx in &st.unallocs {
                    if st.requests[idx][0] < best {
                        bit = *idx;
                        best = st.requests[idx][0];
                    }
                }
                st.unallocs.remove(&bit);
                st.allocs += 1;
                return Some(bit);
            }
            st = m.cv.wait(st).unwrap();
        }
    }

    /// pendingSections returns the number of pending section retrievals belonging to the given
    /// bloom bit index.
    fn pending_sections(&self, bit: usize) -> usize {
        if self.quit.load(Ordering::SeqCst) {
            return 0;
        }
        self.matcher.state.lock().unwrap().requests.get(&bit).map_or(0, |q| q.len())
    }

    /// allocateSections assigns all or part of an already allocated bit-task queue to the
    /// requesting process.
    fn allocate_sections(&self, bit: usize, count: usize) -> Vec<u64> {
        let mut st = self.matcher.state.lock().unwrap();
        let queue = st.requests.entry(bit).or_default();
        let task = if count >= queue.len() {
            std::mem::take(queue)
        } else {
            queue.drain(..count).collect()
        };
        let left = !queue.is_empty();
        if queue.is_empty() {
            st.requests.remove(&bit);
        }
        // If anything was left unallocated, try to assign to someone else
        if left {
            st.unallocs.insert(bit);
            self.matcher.cv.notify_all();
        }
        task
    }

    /// deliverSections delivers a batch of section bit-vectors for a specific bloom bit index
    /// to be injected into the processing pipeline.
    fn deliver_sections(&self, bit: usize, sections: Vec<u64>, bitsets: Vec<Vec<u8>>) {
        let mut st = self.matcher.state.lock().unwrap();
        // New retrieval task response from fetcher, split out missing sections and deliver
        // complete ones
        let mut missing = Vec::new();
        for (i, bitset) in bitsets.into_iter().enumerate() {
            if bitset.is_empty() {
                missing.push(sections[i]);
                continue;
            }
            // scheduler.deliver: avoid non-requests and double deliveries
            if st.pending.remove(&(bit, sections[i])) {
                st.cache.insert((bit, sections[i]), bitset);
            }
        }
        st.allocs -= 1;

        // Reschedule missing sections and allocate bit if newly available
        if !missing.is_empty() {
            let queue = st.requests.entry(bit).or_default();
            for section in &missing {
                let index = queue.partition_point(|&s| s < *section);
                queue.insert(index, *section);
            }
            if queue.len() == missing.len() {
                st.unallocs.insert(bit);
            }
        }
        self.matcher.cv.notify_all();
    }

    /// Waits for the throttling time; true if the session was closed meanwhile.
    fn wait_or_quit(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut st = self.matcher.state.lock().unwrap();
        loop {
            if self.quit.load(Ordering::SeqCst) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            st = self.matcher.cv.wait_timeout(st, deadline - now).unwrap().0;
        }
    }

    /// Multiplex polls the matcher session for retrieval tasks and multiplexes it into the
    /// requested retrieval queue to be serviced together with other sessions. A retrieval is
    /// sent as `(task, reply)`; the servicer answers on `reply`.
    ///
    /// This method will block for the lifetime of the session. Even after termination of the
    /// session, any request in-flight need to be responded to! Empty responses are fine though
    /// in that case.
    pub fn multiplex(&self, batch: usize, wait: Duration, mux: &Sender<(Retrieval, Sender<Retrieval>)>) {
        loop {
            // Allocate a new bloom bit index to retrieve data for, stopping when done
            let bit = match self.allocate_retrieval() {
                Some(b) => b,
                None => return,
            };
            // Bit allocated, throttle a bit if we're below our batch limit
            if self.pending_sections(bit) < batch && self.wait_or_quit(wait) {
                // Session terminating, we can't meaningfully service, abort
                self.allocate_sections(bit, 0);
                self.deliver_sections(bit, Vec::new(), Vec::new());
                return;
            }
            // Allocate as much as we can handle and request servicing
            let sections = self.allocate_sections(bit, batch);
            let (reply_tx, reply_rx) = channel();
            let abort = |sections: Vec<u64>| {
                // Session terminating, we can't meaningfully service, abort
                let n = sections.len();
                self.deliver_sections(bit, sections, vec![Vec::new(); n]);
            };
            if self.quit.load(Ordering::SeqCst) {
                abort(sections);
                return;
            }
            // Retrieval accepted, something must arrive before we're aborting
            let task = Retrieval { bit, sections: sections.clone(), bitsets: Vec::new(), context: self.ctx.clone(), error: None };
            if mux.send((task, reply_tx)).is_err() {
                abort(sections);
                return;
            }
            let result = match reply_rx.recv() {
                Ok(r) => r,
                Err(_) => {
                    abort(sections);
                    return;
                }
            };
            let failed = result.error.clone();
            self.deliver_sections(result.bit, result.sections, result.bitsets);
            if let Some(e) = failed {
                *self.err.lock().unwrap() = Some(e);
                self.close();
            }
        }
    }
}

#[cfg(test)]
#[path = "matcher_tests.rs"]
mod tests;
