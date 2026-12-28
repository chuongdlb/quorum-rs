//! Port of `eth/filters`: `Filter` (log matching over a block range), the `EventSystem` and
//! `PublicFilterAPI` (`eth_newFilter`, `eth_getLogs`, `eth_subscribe` of `newHeads`, `logs` and
//! `newPendingTransactions`, ...).
//!
//! The range filter uses the bloom bit index (`quorum_core::bloombits::Matcher`, built by
//! `quorum_core::bloom_indexer`) for the sections that `Backend::bloom_status` reports as
//! indexed and scans the headers above them, as `eth/filters/filter.go` does. The matcher's
//! retrieval requests are served from the chain database by [`service_filter`] (Go
//! `EthAPIBackend.ServiceFilter` plus `eth/bloombits.go` `startBloomHandlers`).
//!
//! Differences from Go that do not change results: the retrieval servicing threads belong to
//! the filter (Go shares 16 threads of the node); the event system dispatches to the
//! subscribers from the pump threads directly instead of through an install/uninstall
//! channel.

use crate::backend::Backend;
use crate::eth_api::err;
use quorum_common::bitutil::decompress_bytes;
use quorum_common::hexutil;
use quorum_common::{Address, Hash};
use quorum_core::bloombits::{Matcher, MatcherSession, Retrieval};
use quorum_ethdb::Database;
use quorum_rpc::json::{object_members, skip_ws, unquote};
use quorum_rpc::types::{LATEST_BLOCK_NUMBER, PENDING_BLOCK_NUMBER};
use quorum_rpc::{BlockNumber, CallContext, Error, RpcArg, Service};
use quorum_types::{bloom_lookup, Bloom, Header, Log, PrivateStateIdentifier};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// `ethereum.FilterQuery` with the Quorum PSI.
#[derive(Clone, Debug, Default)]
pub struct FilterCriteria {
    pub block_hash: Option<Hash>,
    pub from_block: Option<i64>,
    pub to_block: Option<i64>,
    pub addresses: Vec<Address>,
    pub topics: Vec<Vec<Hash>>,
    pub psi: PrivateStateIdentifier,
}

fn decode_address(s: &str) -> Result<Address, String> {
    let b = hexutil::decode(s).map_err(|e| e.to_string())?;
    if b.len() != 20 {
        return Err(format!("hex has invalid length {} after decoding; expected 20 for address", b.len()));
    }
    Ok(Address::from_slice(&b))
}

fn decode_topic(s: &str) -> Result<Hash, String> {
    let b = hexutil::decode(s).map_err(|e| e.to_string())?;
    if b.len() != 32 {
        return Err(format!("hex has invalid length {} after decoding; expected 32 for topic", b.len()));
    }
    Ok(Hash::from_slice(&b))
}

impl RpcArg for FilterCriteria {
    /// `FilterCriteria.UnmarshalJSON`
    fn decode(raw: &[u8]) -> Result<Self, String> {
        let mut args = FilterCriteria::default();
        let i = skip_ws(raw, 0);
        match raw.get(i) {
            Some(b'n') | None => return Ok(args),
            Some(b'{') => {}
            Some(_) => return Err("json: cannot unmarshal into Go value of type filters.input".into()),
        }
        let mut block_hash = None;
        let (mut from, mut to) = (None, None);
        let mut addresses: Option<Value> = None;
        let mut topics: Option<Vec<Value>> = None;
        for (k, v) in object_members(raw) {
            let key = unquote(k).to_lowercase();
            let null = v == b"null";
            match key.as_str() {
                "blockhash" => block_hash = if null { None } else { Some(Hash::decode(v)?) },
                "fromblock" => from = if null { None } else { Some(BlockNumber::decode(v)?) },
                "toblock" => to = if null { None } else { Some(BlockNumber::decode(v)?) },
                "address" => addresses = if null { None } else { Some(serde_json::from_slice(v).map_err(|e| e.to_string())?) },
                "topics" => {
                    topics = if null {
                        None
                    } else {
                        match serde_json::from_slice::<Value>(v).map_err(|e| e.to_string())? {
                            Value::Array(a) => Some(a),
                            _ => return Err("json: cannot unmarshal into Go struct field input.topics of type []interface {}".into()),
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(h) = block_hash {
            if from.is_some() || to.is_some() {
                return Err("cannot specify both BlockHash and FromBlock/ToBlock, choose one or the other".into());
            }
            args.block_hash = Some(h);
        } else {
            args.from_block = from.map(|b| b.0);
            args.to_block = to.map(|b| b.0);
        }

        args.addresses = Vec::new();
        match addresses {
            None => {}
            Some(Value::Array(a)) => {
                for (i, addr) in a.iter().enumerate() {
                    match addr {
                        Value::String(s) => args.addresses.push(decode_address(s).map_err(|e| format!("invalid address at index {}: {}", i, e))?),
                        _ => return Err(format!("non-string address at index {}", i)),
                    }
                }
            }
            Some(Value::String(s)) => args.addresses = vec![decode_address(&s).map_err(|e| format!("invalid address: {}", e))?],
            Some(_) => return Err("invalid addresses in query".into()),
        }

        if let Some(topics) = topics {
            if !topics.is_empty() {
                args.topics = vec![Vec::new(); topics.len()];
                for (i, t) in topics.iter().enumerate() {
                    match t {
                        Value::Null => {} // ignore topic when matching logs
                        Value::String(s) => args.topics[i] = vec![decode_topic(s)?],
                        Value::Array(a) => {
                            for raw_topic in a {
                                match raw_topic {
                                    Value::Null => {
                                        // null component, match all
                                        args.topics[i] = Vec::new();
                                        break;
                                    }
                                    Value::String(s) => args.topics[i].push(decode_topic(s)?),
                                    _ => return Err("invalid topic(s)".into()),
                                }
                            }
                        }
                        _ => return Err("invalid topic(s)".into()),
                    }
                }
            }
        }
        Ok(args)
    }
    fn go_type() -> String {
        "filters.FilterCriteria".into()
    }
}

/// `includes`
fn includes(addresses: &[Address], a: &Address) -> bool {
    addresses.iter().any(|x| x == a)
}

/// `filterLogs` creates a slice of logs matching the given criteria.
pub fn filter_logs(logs: &[Log], from_block: Option<i64>, to_block: Option<i64>, addresses: &[Address], topics: &[Vec<Hash>], psi: &PrivateStateIdentifier) -> Vec<Log> {
    let mut ret = Vec::new();
    'logs: for log in logs {
        if let Some(f) = from_block {
            if f >= 0 && (f as u64) > log.block_number {
                continue;
            }
        }
        if let Some(t) = to_block {
            if t >= 0 && (t as u64) < log.block_number {
                continue;
            }
        }
        if !addresses.is_empty() && !includes(addresses, &log.address) {
            continue;
        }
        // a log of a private state is only visible to that state's PSI
        if !log.psi.0.is_empty() && log.psi != *psi {
            continue;
        }
        // If the to filtered topics is greater than the amount of topics in logs, skip.
        if topics.len() > log.topics.len() {
            continue;
        }
        for (i, sub) in topics.iter().enumerate() {
            let mut matched = sub.is_empty(); // empty rule set == wildcard
            for topic in sub {
                if log.topics[i] == *topic {
                    matched = true;
                    break;
                }
            }
            if !matched {
                continue 'logs;
            }
        }
        ret.push(log.clone());
    }
    ret
}

/// `bloomFilter`
pub fn bloom_filter(bloom: &Bloom, addresses: &[Address], topics: &[Vec<Hash>]) -> bool {
    if !addresses.is_empty() {
        if !addresses.iter().any(|a| bloom_lookup(bloom, a)) {
            return false;
        }
    }
    for sub in topics {
        let mut included = sub.is_empty(); // empty rule set == wildcard
        for topic in sub {
            if bloom_lookup(bloom, topic) {
                included = true;
                break;
            }
        }
        if !included {
            return false;
        }
    }
    true
}

/// Closes a matcher session when the filter is done with it (Go `defer session.Close()`).
struct CloseSession(Arc<MatcherSession>);

impl Drop for CloseSession {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// `bloomFilterThreads`: the threads per filter multiplexing requests onto the servicing threads.
const BLOOM_FILTER_THREADS: usize = 3;
/// The servicing threads per filter (Go: `bloomServiceThreads` = 16 shared by the node).
const BLOOM_SERVICE_THREADS: usize = 4;
/// `bloomRetrievalBatch`: the maximum number of bloom bit retrievals to service in a single batch.
const BLOOM_RETRIEVAL_BATCH: usize = 16;
/// `bloomRetrievalWait`: the maximum time to wait for enough bloom bit requests to accumulate
/// a batch.
const BLOOM_RETRIEVAL_WAIT: Duration = Duration::ZERO;

/// Go `EthAPIBackend.ServiceFilter` with `eth/bloombits.go` `startBloomHandlers`: starts the
/// threads that multiplex the session's retrieval requests and serve them from the chain
/// database. The threads end with the session.
fn service_filter(db: Arc<dyn Database>, session: &Arc<MatcherSession>, section_size: u64) {
    let (mux, requests) = channel::<(Retrieval, Sender<Retrieval>)>();
    let requests = Arc::new(Mutex::new(requests));
    for _ in 0..BLOOM_FILTER_THREADS {
        let (s, m) = (session.clone(), mux.clone());
        std::thread::spawn(move || s.multiplex(BLOOM_RETRIEVAL_BATCH, BLOOM_RETRIEVAL_WAIT, &m));
    }
    drop(mux);
    for _ in 0..BLOOM_SERVICE_THREADS {
        let (db, requests) = (db.clone(), requests.clone());
        std::thread::spawn(move || loop {
            let got = requests.lock().unwrap().recv();
            let (mut task, reply) = match got {
                Ok(r) => r,
                Err(_) => return,
            };
            task.bitsets = vec![Vec::new(); task.sections.len()];
            for (i, section) in task.sections.clone().into_iter().enumerate() {
                let head = quorum_ethdb::rawdb::read_canonical_hash(&*db, (section + 1) * section_size - 1);
                match quorum_ethdb::rawdb::read_bloom_bits(&*db, task.bit as u32, section, &head) {
                    Ok(comp) => match decompress_bytes(&comp, (section_size / 8) as usize) {
                        Ok(blob) => task.bitsets[i] = blob,
                        Err(e) => task.error = Some(e.to_string()),
                    },
                    Err(e) => task.error = Some(e.to_string()),
                }
            }
            let _ = reply.send(task);
        });
    }
}

/// `Filter` can be used to retrieve and filter logs.
pub struct Filter<'a> {
    backend: &'a dyn Backend,
    addresses: Vec<Address>,
    topics: Vec<Vec<Hash>>,
    psi: PrivateStateIdentifier,
    /// Block hash if filtering a single block
    block: Hash,
    /// Range interval if filtering multiple blocks
    begin: i64,
    end: i64,
    /// The bloom bit matcher of a range filter
    matcher: Option<Arc<Matcher>>,
}

impl<'a> Filter<'a> {
    /// `NewRangeFilter` creates a new filter which uses a bloom filter on blocks to figure out
    /// whether a particular block is interesting or not.
    pub fn new_range(backend: &'a dyn Backend, begin: i64, end: i64, addresses: Vec<Address>, topics: Vec<Vec<Hash>>, psi: PrivateStateIdentifier) -> Filter<'a> {
        // Flatten the address and topic filter clauses into a single bloombits filter system.
        // Since the bloombits are not positional, empty topic lists are permitted, which the
        // matcher skips.
        let mut filters: Vec<Vec<Option<Vec<u8>>>> = Vec::new();
        if !addresses.is_empty() {
            filters.push(addresses.iter().map(|a| Some(a.0.to_vec())).collect());
        }
        for topic_list in &topics {
            filters.push(topic_list.iter().map(|t| Some(t.0.to_vec())).collect());
        }
        let (size, _) = backend.bloom_status();
        let matcher = Matcher::new(size, &filters);
        Filter { backend, addresses, topics, psi, block: Hash::default(), begin, end, matcher: Some(matcher) }
    }

    /// `NewBlockFilter` creates a new filter which directly inspects the contents of a block
    /// to figure out whether it is interesting or not.
    pub fn new_block(backend: &'a dyn Backend, block: Hash, addresses: Vec<Address>, topics: Vec<Vec<Hash>>, psi: PrivateStateIdentifier) -> Filter<'a> {
        Filter { backend, addresses, topics, psi, block, begin: 0, end: 0, matcher: None }
    }

    /// `Logs` searches the blockchain for matching log entries, returning all from the first
    /// block that contains matches, updating the start of the filter accordingly.
    pub fn logs(&mut self, ctx: &CallContext) -> Result<Vec<Log>, Error> {
        // If we're doing singleton block filtering, execute and return
        if self.block != Hash::default() {
            let header = self.backend.header_by_hash(ctx, &self.block)?.ok_or_else(|| err("unknown block"))?;
            return self.block_logs(ctx, &header);
        }
        // Figure out the limits of the filter range
        let header = match self.backend.header_by_number(ctx, LATEST_BLOCK_NUMBER) {
            Ok(Some(h)) => h,
            _ => return Ok(Vec::new()),
        };
        let head = header.number.as_limbs()[0];

        if self.begin == -1 {
            self.begin = head as i64;
        }
        let end = if self.end == -1 { head } else { self.end as u64 };

        // Gather all indexed logs, and finish with non indexed ones
        let mut logs = Vec::new();
        let (size, sections) = self.backend.bloom_status();
        let indexed = sections * size;
        if indexed > self.begin as u64 {
            logs = if indexed > end { self.indexed_logs(ctx, end)? } else { self.indexed_logs(ctx, indexed - 1)? };
        }
        let rest = self.unindexed_logs(ctx, end)?;
        logs.extend(rest);
        Ok(logs)
    }

    /// `indexedLogs` returns the logs matching the filter criteria based on the bloom bits of
    /// the indexed available chain.
    fn indexed_logs(&mut self, ctx: &CallContext, end: u64) -> Result<Vec<Log>, Error> {
        // Create a matcher session and request servicing from the backend
        let (tx, matches): (_, Receiver<u64>) = sync_channel(64);
        let matcher = self.matcher.clone().expect("a range filter has a matcher");
        let session = matcher.start(None, self.begin as u64, end, tx, 64).map_err(err)?;
        let _close = CloseSession(session.clone());

        service_filter(self.backend.chain_db(), &session, self.backend.bloom_status().0);

        // Iterate over the matches until exhausted
        let mut logs = Vec::new();
        loop {
            match matches.recv() {
                // Abort if all matches have been fulfilled
                Err(_) => {
                    return match session.error() {
                        None => {
                            self.begin = end as i64 + 1;
                            Ok(logs)
                        }
                        Some(e) => Err(err(e)),
                    };
                }
                Ok(number) => {
                    self.begin = number as i64 + 1;

                    // Retrieve the suggested block and pull any truly matching logs
                    let header = match self.backend.header_by_number(ctx, BlockNumber(number as i64)) {
                        Ok(Some(h)) => h,
                        Ok(None) => return Ok(logs),
                        Err(e) => return Err(e),
                    };
                    match self.check_matches(ctx, &header) {
                        Ok(found) => logs.extend(found),
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }

    /// `unindexedLogs` returns the logs matching the filter criteria based on raw block
    /// iteration and bloom matching.
    fn unindexed_logs(&mut self, ctx: &CallContext, end: u64) -> Result<Vec<Log>, Error> {
        let mut logs = Vec::new();
        while self.begin <= end as i64 {
            let header = match self.backend.header_by_number(ctx, BlockNumber(self.begin)) {
                Ok(Some(h)) => h,
                Ok(None) => return Ok(logs),
                Err(e) => return Err(e),
            };
            let found = self.block_logs(ctx, &header)?;
            logs.extend(found);
            self.begin += 1;
        }
        Ok(logs)
    }

    /// `blockLogs` returns the logs matching the filter criteria within a single block.
    fn block_logs(&self, ctx: &CallContext, header: &Header) -> Result<Vec<Log>, Error> {
        let private_bloom = quorum_ethdb::rawdb::get_private_block_bloom(&*self.backend.chain_db(), header.number.as_limbs()[0]);
        if bloom_filter(&header.bloom, &self.addresses, &self.topics) || bloom_filter(&private_bloom, &self.addresses, &self.topics) {
            return self.check_matches(ctx, header);
        }
        Ok(Vec::new())
    }

    /// `checkMatches` checks if the receipts belonging to the given header contain any log
    /// events that match the filter criteria.
    fn check_matches(&self, ctx: &CallContext, header: &Header) -> Result<Vec<Log>, Error> {
        let logs_list = self.backend.get_logs(ctx, &header.hash())?.unwrap_or_default();
        let unfiltered: Vec<Log> = logs_list.into_iter().flatten().collect();
        let logs = filter_logs(&unfiltered, None, None, &self.addresses, &self.topics, &self.psi);
        if !logs.is_empty() {
            // We have matching logs, check if we need to resolve full logs via the light client
            if logs[0].tx_hash == Hash::default() {
                let receipts = self.backend.get_receipts(ctx, &header.hash())?;
                let unfiltered: Vec<Log> = receipts.iter().flat_map(|r| r.logs.clone()).collect();
                return Ok(filter_logs(&unfiltered, None, None, &self.addresses, &self.topics, &self.psi));
            }
            return Ok(logs);
        }
        Ok(Vec::new())
    }
}

// ---------------------------------------------------------------------------------------
// event system
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubType {
    /// Subscribes to logs created in the canonical chain
    Logs,
    /// Subscribes to logs in pending blocks
    PendingLogs,
    /// Subscribes to the logs of the canonical chain and of the pending block
    MinedAndPendingLogs,
    /// Subscribes to new pending transactions arriving
    PendingTransactions,
    /// Subscribes to new block headers arriving
    Blocks,
}

enum Sink {
    Logs(Box<dyn Fn(Vec<Log>) + Send + Sync>),
    Hashes(Box<dyn Fn(Vec<Hash>) + Send + Sync>),
    Headers(Box<dyn Fn(Header) + Send + Sync>),
}

struct Subscriber {
    typ: SubType,
    crit: FilterCriteria,
    sink: Sink,
}

type Registry = Arc<Mutex<HashMap<String, Arc<Subscriber>>>>;

/// `EventSystem` creates subscriptions, processes events and broadcasts them to the
/// subscription which match the subscription criteria.
pub struct EventSystem {
    subs: Registry,
    quit: Arc<AtomicBool>,
    /// The pending-transaction event subscription. Its handler runs in the thread that sends
    /// the event (`TxPool::subscribe_new_txs_event_fn`), so a poll issued right after a send
    /// already sees the hashes regardless of thread scheduling.
    tx_sub: Option<quorum_core::feed::Subscription<quorum_core::events::NewTxsEvent>>,
}

impl Drop for EventSystem {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
    }
}

/// An installed subscription (Go `*filters.Subscription`).
pub struct FilterSubscription {
    pub id: String,
    subs: Registry,
}

impl FilterSubscription {
    /// `Unsubscribe` uninstalls the subscription from the event broadcast loop.
    pub fn unsubscribe(&self) {
        self.subs.lock().unwrap().remove(&self.id);
    }
}

fn pump<T: Clone + Send + 'static>(sub: Option<crate::backend::Sub<T>>, quit: Arc<AtomicBool>, f: impl Fn(T) + Send + 'static) {
    let Some((rx, subscription)) = sub else { return };
    std::thread::spawn(move || {
        let _keep = subscription;
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(ev) => f(ev),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if quit.load(Ordering::SeqCst) {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });
}

impl EventSystem {
    /// `NewEventSystem` creates a new manager that listens for event on the given backend.
    pub fn new(backend: Arc<dyn Backend>) -> EventSystem {
        let subs: Registry = Arc::new(Mutex::new(HashMap::new()));
        let quit = Arc::new(AtomicBool::new(false));

        let each = |subs: &Registry, typ: SubType| -> Vec<Arc<Subscriber>> { subs.lock().unwrap().values().filter(|s| s.typ == typ || (typ == SubType::Logs && s.typ == SubType::MinedAndPendingLogs) || (typ == SubType::PendingLogs && s.typ == SubType::MinedAndPendingLogs)).cloned().collect() };

        // handleTxsEvent: runs in the sending thread (see EventSystem::tx_sub).
        let s = subs.clone();
        let tx_sub = backend.subscribe_new_txs_event_fn(Box::new(move |ev: quorum_core::events::NewTxsEvent| {
            let hashes: Vec<Hash> = ev.txs.iter().map(|t| t.hash()).collect();
            for f in each(&s, SubType::PendingTransactions) {
                if let Sink::Hashes(cb) = &f.sink {
                    cb(hashes.clone());
                }
            }
        }));
        // handleLogs
        let s = subs.clone();
        pump(backend.subscribe_logs_event(), quit.clone(), move |ev: Vec<Log>| {
            if ev.is_empty() {
                return;
            }
            for f in each(&s, SubType::Logs) {
                let matched = filter_logs(&ev, f.crit.from_block, f.crit.to_block, &f.crit.addresses, &f.crit.topics, &f.crit.psi);
                if !matched.is_empty() {
                    if let Sink::Logs(cb) = &f.sink {
                        cb(matched);
                    }
                }
            }
        });
        // handleRemovedLogs
        let s = subs.clone();
        pump(backend.subscribe_removed_logs_event(), quit.clone(), move |ev: quorum_core::events::RemovedLogsEvent| {
            for f in each(&s, SubType::Logs) {
                let matched = filter_logs(&ev.logs, f.crit.from_block, f.crit.to_block, &f.crit.addresses, &f.crit.topics, &f.crit.psi);
                if !matched.is_empty() {
                    if let Sink::Logs(cb) = &f.sink {
                        cb(matched);
                    }
                }
            }
        });
        // handlePendingLogs
        let s = subs.clone();
        pump(backend.subscribe_pending_logs_event(), quit.clone(), move |ev: Vec<Log>| {
            if ev.is_empty() {
                return;
            }
            for f in each(&s, SubType::PendingLogs) {
                let matched = filter_logs(&ev, None, f.crit.to_block, &f.crit.addresses, &f.crit.topics, &f.crit.psi);
                if !matched.is_empty() {
                    if let Sink::Logs(cb) = &f.sink {
                        cb(matched);
                    }
                }
            }
        });
        // handleChainEvent
        let s = subs.clone();
        pump(backend.subscribe_chain_event(), quit.clone(), move |ev: quorum_core::events::ChainEvent| {
            for f in each(&s, SubType::Blocks) {
                if let Sink::Headers(cb) = &f.sink {
                    cb(ev.block.header());
                }
            }
        });
        EventSystem { subs, quit, tx_sub }
    }

    fn install(&self, typ: SubType, crit: FilterCriteria, sink: Sink) -> FilterSubscription {
        let id = quorum_rpc::subscription::new_id();
        self.subs.lock().unwrap().insert(id.clone(), Arc::new(Subscriber { typ, crit, sink }));
        FilterSubscription { id, subs: self.subs.clone() }
    }

    /// `SubscribeLogs` creates a subscription that will write all logs matching the given
    /// criteria to the given logs channel.
    pub fn subscribe_logs(&self, crit: FilterCriteria, cb: Box<dyn Fn(Vec<Log>) + Send + Sync>) -> Result<FilterSubscription, Error> {
        // `from` and `to` of the criteria; nil means latest
        let from = crit.from_block.map(BlockNumber).unwrap_or(LATEST_BLOCK_NUMBER);
        let to = crit.to_block.map(BlockNumber).unwrap_or(LATEST_BLOCK_NUMBER);

        // only interested in pending logs
        if from == PENDING_BLOCK_NUMBER && to == PENDING_BLOCK_NUMBER {
            return Ok(self.install(SubType::PendingLogs, crit, Sink::Logs(cb)));
        }
        // only interested in new mined logs
        if from == LATEST_BLOCK_NUMBER && to == LATEST_BLOCK_NUMBER {
            return Ok(self.install(SubType::Logs, crit, Sink::Logs(cb)));
        }
        // only interested in mined logs within a specific block range
        if from.0 >= 0 && to.0 >= 0 && to.0 >= from.0 {
            return Ok(self.install(SubType::Logs, crit, Sink::Logs(cb)));
        }
        // interested in mined logs from a specific block number, new logs and pending logs
        if from.0 >= LATEST_BLOCK_NUMBER.0 && to == PENDING_BLOCK_NUMBER {
            return Ok(self.install(SubType::MinedAndPendingLogs, crit, Sink::Logs(cb)));
        }
        // interested in logs from a specific block number to new mined blocks
        if from.0 >= 0 && to == LATEST_BLOCK_NUMBER {
            return Ok(self.install(SubType::Logs, crit, Sink::Logs(cb)));
        }
        Err(err("invalid from and to block combination: from > to"))
    }

    /// `SubscribeNewHeads` creates a subscription that writes the header of a block that is
    /// imported in the chain.
    pub fn subscribe_new_heads(&self, cb: Box<dyn Fn(Header) + Send + Sync>) -> FilterSubscription {
        self.install(SubType::Blocks, FilterCriteria::default(), Sink::Headers(cb))
    }

    /// `SubscribePendingTxs` creates a subscription that writes transaction hashes for
    /// transactions that enter the transaction pool.
    pub fn subscribe_pending_txs(&self, cb: Box<dyn Fn(Vec<Hash>) + Send + Sync>) -> FilterSubscription {
        self.install(SubType::PendingTransactions, FilterCriteria::default(), Sink::Hashes(cb))
    }
}

// ---------------------------------------------------------------------------------------
// PublicFilterAPI
// ---------------------------------------------------------------------------------------

struct PolledFilter {
    typ: SubType,
    deadline: Instant,
    hashes: Vec<Hash>,
    crit: FilterCriteria,
    logs: Vec<Log>,
    s: FilterSubscription,
}

/// `PublicFilterAPI` offers support to create and manage filters. This will allow external
/// clients to retrieve various information related to the Ethereum protocol such as blocks,
/// transactions and logs.
#[derive(Clone)]
pub struct PublicFilterApi {
    backend: Arc<dyn Backend>,
    events: Arc<EventSystem>,
    filters: Arc<Mutex<HashMap<String, PolledFilter>>>,
    timeout: Duration,
}

fn return_logs(logs: Vec<Log>) -> Vec<Log> {
    logs
}

impl PublicFilterApi {
    /// `NewPublicFilterAPI` returns a new `PublicFilterAPI` instance. `timeout` is how long
    /// an idle polled filter lives.
    pub fn new(backend: Arc<dyn Backend>, timeout: Duration) -> PublicFilterApi {
        let events = Arc::new(EventSystem::new(backend.clone()));
        let api = PublicFilterApi { backend, events, filters: Arc::new(Mutex::new(HashMap::new())), timeout };
        // timeoutLoop runs at the interval set by 'timeout' and deletes filters that have not
        // been recently used. It is started when the API is created.
        let filters = Arc::downgrade(&api.filters);
        let interval = timeout;
        std::thread::spawn(move || loop {
            std::thread::sleep(interval.min(Duration::from_secs(60)));
            let Some(f) = filters.upgrade() else { return };
            let mut g = f.lock().unwrap();
            let now = Instant::now();
            let expired: Vec<String> = g.iter().filter(|(_, f)| f.deadline <= now).map(|(k, _)| k.clone()).collect();
            for id in expired {
                if let Some(f) = g.remove(&id) {
                    f.s.unsubscribe();
                }
            }
        });
        api
    }

    fn install_polled(&self, typ: SubType, crit: FilterCriteria, s: FilterSubscription) -> String {
        let id = s.id.clone();
        self.filters.lock().unwrap().insert(id.clone(), PolledFilter { typ, deadline: Instant::now() + self.timeout, hashes: Vec::new(), crit, logs: Vec::new(), s });
        id
    }

    /// `NewPendingTransactionFilter` creates a filter that fetches pending transaction hashes
    /// as transactions enter the pending state.
    pub fn new_pending_transaction_filter(&self) -> Result<String, Error> {
        let filters = Arc::downgrade(&self.filters);
        let id_cell: Arc<Mutex<String>> = Default::default();
        let ic = id_cell.clone();
        let sub = self.events.subscribe_pending_txs(Box::new(move |ph| {
            if let Some(f) = filters.upgrade() {
                if let Some(x) = f.lock().unwrap().get_mut(&*ic.lock().unwrap()) {
                    x.hashes.extend(ph);
                }
            }
        }));
        *id_cell.lock().unwrap() = sub.id.clone();
        Ok(self.install_polled(SubType::PendingTransactions, FilterCriteria::default(), sub))
    }

    /// `NewBlockFilter` creates a filter that fetches blocks that are imported into the chain.
    pub fn new_block_filter(&self) -> Result<String, Error> {
        let filters = Arc::downgrade(&self.filters);
        let id_cell: Arc<Mutex<String>> = Default::default();
        let ic = id_cell.clone();
        let sub = self.events.subscribe_new_heads(Box::new(move |h| {
            if let Some(f) = filters.upgrade() {
                if let Some(x) = f.lock().unwrap().get_mut(&*ic.lock().unwrap()) {
                    x.hashes.push(h.hash());
                }
            }
        }));
        *id_cell.lock().unwrap() = sub.id.clone();
        Ok(self.install_polled(SubType::Blocks, FilterCriteria::default(), sub))
    }

    /// `NewFilter` creates a new filter and returns the filter id. It can be used to retrieve
    /// logs when the state changes.
    pub fn new_filter(&self, ctx: &CallContext, mut crit: FilterCriteria) -> Result<String, Error> {
        let psm = self.backend.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        crit.psi = psm.id.clone();
        let filters = Arc::downgrade(&self.filters);
        let id_cell: Arc<Mutex<String>> = Default::default();
        let ic = id_cell.clone();
        let sub = self.events.subscribe_logs(
            crit.clone(),
            Box::new(move |l| {
                if let Some(f) = filters.upgrade() {
                    if let Some(x) = f.lock().unwrap().get_mut(&*ic.lock().unwrap()) {
                        x.logs.extend(l);
                    }
                }
            }),
        )?;
        *id_cell.lock().unwrap() = sub.id.clone();
        Ok(self.install_polled(SubType::Logs, crit, sub))
    }

    fn range_filter<'a>(&'a self, crit: &FilterCriteria, psi: PrivateStateIdentifier) -> Filter<'a> {
        match crit.block_hash {
            Some(h) => Filter::new_block(&*self.backend, h, crit.addresses.clone(), crit.topics.clone(), psi),
            None => {
                // Convert the RPC block numbers into internal representations
                let begin = crit.from_block.unwrap_or(LATEST_BLOCK_NUMBER.0);
                let end = crit.to_block.unwrap_or(LATEST_BLOCK_NUMBER.0);
                Filter::new_range(&*self.backend, begin, end, crit.addresses.clone(), crit.topics.clone(), psi)
            }
        }
    }

    /// `GetLogs` returns logs matching the given argument that are stored within the state.
    pub fn get_logs(&self, ctx: &CallContext, crit: FilterCriteria) -> Result<Vec<Log>, Error> {
        let psm = self.backend.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let mut filter = self.range_filter(&crit, psm.id.clone());
        let logs = filter.logs(ctx)?;
        Ok(return_logs(logs))
    }

    /// `UninstallFilter` removes the filter with the given filter id.
    pub fn uninstall_filter(&self, id: String) -> Result<bool, Error> {
        let f = self.filters.lock().unwrap().remove(&id);
        match f {
            Some(f) => {
                f.s.unsubscribe();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// `GetFilterLogs` returns the logs for the filter with the given id. If the filter could
    /// not be found an empty array of logs is returned.
    pub fn get_filter_logs(&self, ctx: &CallContext, id: String) -> Result<Vec<Log>, Error> {
        let psm = self.backend.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let crit = {
            let g = self.filters.lock().unwrap();
            match g.get(&id) {
                Some(f) if f.typ == SubType::Logs => f.crit.clone(),
                _ => return Err(err("filter not found")),
            }
        };
        if psm.id != crit.psi {
            return Err(err(format!("filter not found for {}", psm.id)));
        }
        let mut filter = self.range_filter(&crit, psm.id.clone());
        let logs = filter.logs(ctx)?;
        Ok(return_logs(logs))
    }

    /// `GetFilterChanges` returns the logs for the filter with the given id since last time it
    /// was called. This can be used for polling.
    pub fn get_filter_changes(&self, id: String) -> Result<Value, Error> {
        let mut g = self.filters.lock().unwrap();
        if let Some(f) = g.get_mut(&id) {
            // receive timer value and reset timer
            f.deadline = Instant::now() + self.timeout;
            match f.typ {
                SubType::PendingTransactions | SubType::Blocks => {
                    let hashes = std::mem::take(&mut f.hashes);
                    return Ok(serde_json::to_value(&hashes).expect("hashes"));
                }
                SubType::Logs | SubType::MinedAndPendingLogs => {
                    let logs = std::mem::take(&mut f.logs);
                    return Ok(serde_json::to_value(&logs).expect("logs"));
                }
                _ => {}
            }
        }
        Err(err("filter not found"))
    }

    /// `NewPendingTransactions` creates a subscription that is triggered each time a
    /// transaction enters the transaction pool and was signed from one of the transactions this
    /// nodes manages.
    pub async fn new_pending_transactions(&self, ctx: &CallContext) -> Result<quorum_rpc::Subscription, Error> {
        let notifier = ctx.notifier().ok_or(Error::NotificationsUnsupported)?;
        let rpc_sub = notifier.create_subscription().await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Hash>>();
        let sub = self.events.subscribe_pending_txs(Box::new(move |h| {
            let _ = tx.send(h);
        }));
        let (id, state) = (rpc_sub.id.clone(), rpc_sub.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(hashes) = rx.recv() => { for h in hashes { let _ = notifier.notify(&id, &h).await; } }
                    _ = state.err() => break,
                    _ = notifier.closed() => break,
                }
            }
            sub.unsubscribe();
        });
        Ok(rpc_sub)
    }

    /// `NewHeads` send a notification each time a new (header) block is appended to the chain.
    pub async fn new_heads(&self, ctx: &CallContext) -> Result<quorum_rpc::Subscription, Error> {
        let notifier = ctx.notifier().ok_or(Error::NotificationsUnsupported)?;
        let rpc_sub = notifier.create_subscription().await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Header>();
        let sub = self.events.subscribe_new_heads(Box::new(move |h| {
            let _ = tx.send(h);
        }));
        let (id, state) = (rpc_sub.id.clone(), rpc_sub.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(h) = rx.recv() => { let _ = notifier.notify(&id, &h).await; }
                    _ = state.err() => break,
                    _ = notifier.closed() => break,
                }
            }
            sub.unsubscribe();
        });
        Ok(rpc_sub)
    }

    /// `Logs` creates a subscription that fires for all new log that match the given filter
    /// criteria.
    pub async fn logs(&self, ctx: &CallContext, mut crit: FilterCriteria) -> Result<quorum_rpc::Subscription, Error> {
        let notifier = ctx.notifier().ok_or(Error::NotificationsUnsupported)?;
        let rpc_sub = notifier.create_subscription().await;
        let psm = self.backend.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        crit.psi = psm.id.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Log>>();
        let sub = self.events.subscribe_logs(
            crit,
            Box::new(move |l| {
                let _ = tx.send(l);
            }),
        )?;
        let (id, state) = (rpc_sub.id.clone(), rpc_sub.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(logs) = rx.recv() => { for l in logs { let _ = notifier.notify(&id, &l).await; } }
                    _ = state.err() => break,
                    _ = notifier.closed() => break,
                }
            }
            sub.unsubscribe();
        });
        Ok(rpc_sub)
    }

    pub fn service(self) -> Service {
        let mut s = Service::named("*filters.PublicFilterAPI");
        let a = self.clone();
        s = s.method("newPendingTransactionFilter", move || a.new_pending_transaction_filter());
        let a = self.clone();
        s = s.method("newBlockFilter", move || a.new_block_filter());
        let a = self.clone();
        s = s.method_ctx("newFilter", move |c: CallContext, crit: FilterCriteria| a.new_filter(&c, crit));
        let a = self.clone();
        s = s.method_ctx("getLogs", move |c: CallContext, crit: FilterCriteria| a.get_logs(&c, crit));
        let a = self.clone();
        s = s.method("uninstallFilter", move |id: String| a.uninstall_filter(id));
        let a = self.clone();
        s = s.method_ctx("getFilterLogs", move |c: CallContext, id: String| a.get_filter_logs(&c, id));
        let a = self.clone();
        s = s.method("getFilterChanges", move |id: String| a.get_filter_changes(id));
        let a = self.clone();
        s = s.subscription("newPendingTransactions", move |c: CallContext| {
            let a = a.clone();
            async move { a.new_pending_transactions(&c).await }
        });
        let a = self.clone();
        s = s.subscription("newHeads", move |c: CallContext| {
            let a = a.clone();
            async move { a.new_heads(&c).await }
        });
        let a = self;
        s.subscription("logs", move |c: CallContext, crit: FilterCriteria| {
            let a = a.clone();
            async move { a.logs(&c, crit).await }
        })
    }
}
