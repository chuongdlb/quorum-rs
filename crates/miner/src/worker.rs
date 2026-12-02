//! Port of `miner/worker.go`: the worker takes care of submitting new work to the consensus
//! engine and gathering the sealing result.
//!
//! Go runs four goroutines (`mainLoop`, `newWorkLoop`, `resultLoop`, `taskLoop`) that share the
//! worker. The state objects of this port (`Rc<StateDb>`, the private state repositories) are
//! single-threaded, so everything that touches them runs on one thread, the worker thread
//! (`mainLoop` + `resultLoop`). `newWorkLoop` (timer, interrupts, recommit interval) and
//! `taskLoop` (the calls into `Engine::seal`) are threads of their own as in Go; they only ever
//! see blocks, hashes and the interrupt flags. Events of the pool and the chain are forwarded
//! to them by small relay threads.

use crate::unconfirmed::{short, ChainRetriever, UnconfirmedBlocks};
use crate::{Backend, Config};
use quorum_common::{Address, Hash, U256};
use quorum_consensus::{Engine, Handler, Istanbul, Signal};
use quorum_core::blockchain::BlockChain;
use quorum_core::error::Error as CoreError;
use quorum_core::events::{ChainHeadEvent, ChainSideEvent, NewMinedBlockEvent, NewTxsEvent};
use quorum_core::evm::ChainContext;
use quorum_core::feed::{Feed, Subscription};
use quorum_core::gaspool::GasPool;
use quorum_core::mps::PrivateStateRepository;
use quorum_core::state_processor::{apply_transaction, apply_transaction_on_mps, handle_private_receipt};
use quorum_core::tx_pool::TxPool;
use quorum_params::{ChainConfig, TX_GAS};
use quorum_state::StateDb;
use quorum_types::{make_signer, sender, Block, Header, Log, PrivateStateIdentifier, Receipt, Transaction, TransactionsByPriceAndNonce};
use quorum_vm::Config as VmConfig;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

type Repo = Rc<dyn PrivateStateRepository>;

/// resultQueueSize is the size of channel listening to sealing result.
pub const RESULT_QUEUE_SIZE: usize = 10;
/// miningLogAtDepth is the number of confirmations before logging successful mining.
pub const MINING_LOG_AT_DEPTH: u64 = 7;
/// minRecommitInterval is the minimal time interval to recreate the mining block with any
/// newly arrived transactions.
pub const MIN_RECOMMIT_INTERVAL: Duration = Duration::from_secs(1);
/// maxRecommitInterval is the maximum time interval to recreate the mining block with any
/// newly arrived transactions.
pub const MAX_RECOMMIT_INTERVAL: Duration = Duration::from_secs(15);
/// intervalAdjustRatio is the impact a single interval adjustment has on sealing work
/// resubmitting interval.
pub const INTERVAL_ADJUST_RATIO: f64 = 0.1;
/// intervalAdjustBias is applied during the new resubmit interval calculation in favor of
/// increasing upper limit or decreasing lower limit so that the limit can be reachable.
pub const INTERVAL_ADJUST_BIAS: f64 = 200.0 * 1000.0 * 1000.0;
/// staleThreshold is the maximum depth of the acceptable stale block.
pub const STALE_THRESHOLD: u64 = 7;

const COMMIT_INTERRUPT_NONE: i32 = 0;
const COMMIT_INTERRUPT_NEW_HEAD: i32 = 1;
const COMMIT_INTERRUPT_RESUBMIT: i32 = 2;

/// `task` contains all information for consensus engine sealing and result submitting.
pub struct Task {
    pub receipts: Vec<Receipt>,
    pub state: StateDb,
    pub block: Arc<Block>,
    pub created_at: Instant,

    // Quorum
    pub private_receipts: Vec<Receipt>,
    pub private_state_repo: Repo,
}

/// `environment` is the worker's current environment and holds all of the current state
/// information.
struct Environment {
    chain_config: Arc<ChainConfig>,
    state: Rc<StateDb>, // apply state changes here
    ancestors: HashSet<Hash>, // ancestor set (used for checking uncle parent validity)
    family: HashSet<Hash>, // family set (used for checking uncle invalidity)
    uncles: Vec<Hash>, // uncle set (in insertion order)
    tcount: usize,      // tx count in cycle
    gas_pool: Option<GasPool>, // available gas used to pack transactions
    used_gas: Rc<Cell<u64>>, // `&header.GasUsed` of Go

    header: Header,
    txs: Vec<Arc<Transaction>>,
    receipts: Vec<Receipt>,

    // Quorum
    private_receipts: Vec<Receipt>,
    private_state_repo: Repo,
}

impl Environment {
    fn signer(&self) -> Box<dyn quorum_types::Signer> {
        make_signer(&self.chain_config, &self.header.number)
    }
}

/// `newWorkReq` represents a request for new sealing work submitting with relative interrupt
/// notifier.
struct NewWorkReq {
    interrupt: Arc<AtomicI32>,
    noempty: bool,
    timestamp: i64,
    /// the pending tasks older than `number - staleThreshold` are dropped (Go's `clearPending`)
    clear_pending: Option<u64>,
}

/// Messages of the worker thread.
enum Msg {
    NewWork(NewWorkReq),
    ChainSide(ChainSideEvent),
    NewTxs(NewTxsEvent),
    Result(Arc<Block>),
    Pending(String, Sender<Option<(Arc<Block>, StateDb, StateDb)>>),
    /// run a function on the worker thread (tests)
    Call(Box<dyn FnOnce(&mut WorkerCore) + Send>),
    Exit,
}

/// Messages of the `newWorkLoop` thread.
enum NwMsg {
    Start,
    ChainHead(ChainHeadEvent),
    ResubmitInterval(Duration),
    Adjust { ratio: f64, inc: bool },
    Exit,
}

/// Test hooks (Go's `newTaskHook`, `skipSealHook`, `fullTaskHook`, `resubmitHook`).
#[derive(Default)]
pub struct Hooks {
    /// Method to call upon receiving a new sealing task.
    pub new_task: Option<Box<dyn Fn(&Task) + Send + Sync>>,
    /// Method to decide whether skipping the sealing.
    pub skip_seal: Option<Box<dyn Fn(&Task) -> bool + Send + Sync>>,
    /// Method to call before pushing the full sealing task.
    pub full_task: Option<Box<dyn Fn() + Send + Sync>>,
    /// Method to call upon updating resubmitting interval.
    pub resubmit: Option<Box<dyn Fn(Duration, Duration) + Send + Sync>>,
}

/// The engine and the optional capabilities the worker checks with Go type assertions.
#[derive(Clone)]
pub struct EngineSet {
    pub engine: Arc<dyn Engine>,
    /// `engine.(consensus.Istanbul)`
    pub istanbul: Option<Arc<dyn Istanbul>>,
    /// `engine.(consensus.Handler)`
    pub handler: Option<Arc<dyn Handler>>,
}

impl EngineSet {
    pub fn new(engine: Arc<dyn Engine>) -> EngineSet {
        EngineSet { engine, istanbul: None, handler: None }
    }
}

/// `isLocalBlock`: determines whether the specified block is mined by the local miner.
pub type IsLocalBlock = Arc<dyn Fn(&Block) -> bool + Send + Sync>;

struct Shared {
    config: Config,
    chain_config: Arc<ChainConfig>,
    engines: EngineSet,
    chain: Arc<BlockChain>,
    pool: Arc<TxPool>,
    is_local_block: Option<IsLocalBlock>,
    hooks: RwLock<Hooks>,

    pending_logs_feed: Feed<Vec<Log>>,
    /// `mux.Post(core.NewMinedBlockEvent{...})`
    mined_feed: Feed<NewMinedBlockEvent>,

    /// `mu` protects the coinbase and extra fields
    mu: Mutex<(Address, Vec<u8>)>,
    /// `snapshotMu` protects the block snapshot
    snapshot_block: Mutex<Option<Arc<Block>>>,
    /// The public state of the snapshot and copies of the private states of the PSIs in
    /// `snapshot_psis`, taken with it. Go's `pending` copies `w.snapshotState` under `snapshotMu`
    /// and never waits for the worker; here the private state repository belongs to the worker
    /// thread, so the snapshot keeps the copies for the PSIs asked for. This matters: the
    /// transaction pool validates a transaction with the permission service, which makes an
    /// `eth_call` at `pending` while the pool lock is held, and the worker loop may be waiting for
    /// that lock.
    snapshot_state: Mutex<Option<(StateDb, HashMap<String, StateDb>)>>,
    /// the PSIs of which `pending` was asked for (the default one is always taken)
    snapshot_psis: Mutex<std::collections::HashSet<String>>,

    // atomic status counters
    running: AtomicBool, // The indicator whether the consensus engine is running or not.
    new_txs: AtomicI32,  // New arrival transaction count since last sealing work submitting.
    /// noempty is the flag used to control whether the feature of pre-seal empty block is
    /// enabled. The default value is false (pre-seal is enabled by default).
    noempty: AtomicBool,

    unconfirmed: UnconfirmedBlocks,
}

struct ChainRet(Arc<BlockChain>);
impl ChainRetriever for ChainRet {
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        self.0.get_header_by_number(number)
    }
    fn get_block_by_number(&self, number: u64) -> Option<Arc<Block>> {
        self.0.get_block_by_number(number)
    }
}

/// `worker` is the main object which takes care of submitting new work to consensus engine and
/// gathering the sealing result.
pub struct Worker {
    shared: Arc<Shared>,
    msg_tx: Sender<Msg>,
    nw_tx: Sender<NwMsg>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    subs: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
    /// false when the worker was created for a raft chain, where no loops run
    active: bool,
}

thread_local! {
    /// set on the thread of the worker loop
    static IN_WORKER_LOOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The state that only the worker thread touches.
pub struct WorkerCore {
    shared: Arc<Shared>,
    msg_tx: Sender<Msg>,
    nw_tx: Sender<NwMsg>,
    task_tx: Sender<(Arc<Block>, Signal)>,
    result_tx: Sender<Arc<Block>>,

    current: Option<Environment>, // An environment for current running cycle.
    local_uncles: HashMap<Hash, Arc<Block>>, // A set of side blocks generated locally as the possible uncle blocks.
    remote_uncles: HashMap<Hash, Arc<Block>>, // A set of side blocks as the possible uncle blocks.

    pending_tasks: HashMap<Hash, Task>,
    snapshot_state: Option<StateDb>,
    /// the stop signal of the in-flight sealing task and the seal hash of the previous task
    seal_stop: Option<Signal>,
    prev_seal_hash: Hash,
}

impl Worker {
    /// `newWorker`
    pub fn new(
        config: Config,
        chain_config: Arc<ChainConfig>,
        engines: EngineSet,
        eth: &dyn Backend,
        is_local_block: Option<IsLocalBlock>,
        init: bool,
    ) -> Worker {
        let chain = eth.blockchain();
        let pool = eth.tx_pool();
        let initial_extra = config.extra_data.clone();
        let shared = Arc::new(Shared {
            config,
            chain_config: chain_config.clone(),
            engines,
            chain: chain.clone(),
            pool: pool.clone(),
            is_local_block,
            hooks: RwLock::new(Hooks::default()),
            pending_logs_feed: Feed::new(),
            mined_feed: Feed::new(),
            // the extra data is set before the first work is made (Go sets it right after `New`,
            // which races with the first commit)
            mu: Mutex::new((Address::default(), initial_extra)),
            snapshot_block: Mutex::new(None),
            snapshot_state: Mutex::new(None),
            snapshot_psis: Mutex::new(std::iter::once(PrivateStateIdentifier::default().0).collect()),
            running: AtomicBool::new(false),
            new_txs: AtomicI32::new(0),
            noempty: AtomicBool::new(false),
            unconfirmed: UnconfirmedBlocks::new(Arc::new(ChainRet(chain.clone())), MINING_LOG_AT_DEPTH),
        });
        let (msg_tx, msg_rx) = channel::<Msg>();
        let (nw_tx, nw_rx) = channel::<NwMsg>();
        let w = Worker { shared: shared.clone(), msg_tx: msg_tx.clone(), nw_tx: nw_tx.clone(), threads: Mutex::new(Vec::new()), subs: Mutex::new(Vec::new()), active: false };
        // Quorum: the worker only runs for istanbul, clique and non-Quorum (ethash) chains; raft
        // has its own minter
        if shared.engines.istanbul.is_some() || !chain_config.is_quorum || chain_config.clique.is_some() {
            let mut w = w;
            w.active = true;
            // Subscribe NewTxsEvent for tx pool
            let txs_sub = pool.subscribe_new_txs_event();
            // Subscribe events for blockchain
            let head_sub = chain.subscribe_chain_head_event();
            let side_sub = chain.subscribe_chain_side_event();
            // Sanitize recommit interval if the user-specified one is too short.
            let mut recommit = w.shared.config.recommit;
            if recommit < MIN_RECOMMIT_INTERVAL {
                log::warn!("Sanitizing miner recommit interval provided={:?} updated={:?}", recommit, MIN_RECOMMIT_INTERVAL);
                recommit = MIN_RECOMMIT_INTERVAL;
            }
            let mut threads = Vec::new();
            // relay threads of the subscriptions
            if let Some((rx, sub)) = txs_sub {
                let tx = msg_tx.clone();
                threads.push(std::thread::spawn(move || {
                    for ev in rx {
                        if tx.send(Msg::NewTxs(ev)).is_err() {
                            break;
                        }
                    }
                }));
                w.subs.lock().unwrap().push(unsub(sub));
            }
            if let Some((rx, sub)) = head_sub {
                let tx = nw_tx.clone();
                threads.push(std::thread::spawn(move || {
                    for ev in rx {
                        if tx.send(NwMsg::ChainHead(ev)).is_err() {
                            break;
                        }
                    }
                }));
                w.subs.lock().unwrap().push(unsub(sub));
            }
            if let Some((rx, sub)) = side_sub {
                let tx = msg_tx.clone();
                threads.push(std::thread::spawn(move || {
                    for ev in rx {
                        if tx.send(Msg::ChainSide(ev)).is_err() {
                            break;
                        }
                    }
                }));
                w.subs.lock().unwrap().push(unsub(sub));
            }
            // the sealing results of the engine
            let (result_tx, result_rx) = channel::<Arc<Block>>();
            {
                let tx = msg_tx.clone();
                threads.push(std::thread::spawn(move || {
                    for b in result_rx {
                        if tx.send(Msg::Result(b)).is_err() {
                            break;
                        }
                    }
                }));
            }
            // taskLoop: the calls into the engine's Seal
            let (task_tx, task_rx) = channel::<(Arc<Block>, Signal)>();
            {
                let shared = shared.clone();
                let result_tx = result_tx.clone();
                threads.push(std::thread::spawn(move || task_loop(shared, task_rx, result_tx)));
            }
            // newWorkLoop
            {
                let shared = shared.clone();
                let work_tx = msg_tx.clone();
                let nw_tx2 = nw_tx.clone();
                let _ = nw_tx2;
                threads.push(std::thread::spawn(move || new_work_loop(shared, nw_rx, work_tx, recommit)));
            }
            // mainLoop + resultLoop
            {
                let shared = shared.clone();
                let (msg_tx2, nw_tx2) = (msg_tx.clone(), nw_tx.clone());
                threads.push(std::thread::spawn(move || {
                    let mut core = WorkerCore {
                        shared,
                        msg_tx: msg_tx2,
                        nw_tx: nw_tx2,
                        task_tx,
                        result_tx,
                        current: None,
                        local_uncles: HashMap::new(),
                        remote_uncles: HashMap::new(),
                        pending_tasks: HashMap::new(),
                        snapshot_state: None,
                        seal_stop: None,
                        prev_seal_hash: Hash::default(),
                    };
                    core.main_loop(msg_rx);
                }));
            }
            *w.threads.lock().unwrap() = threads;
            // Submit first work to initialize pending state.
            if init {
                let _ = nw_tx.send(NwMsg::Start);
            }
            return w;
        }
        drop((msg_rx, nw_rx));
        w
    }

    /// Test hooks.
    pub fn hooks(&self) -> &RwLock<Hooks> {
        &self.shared.hooks
    }

    /// `setEtherbase` sets the etherbase used to initialize the block coinbase field.
    pub fn set_etherbase(&self, addr: Address) {
        self.shared.mu.lock().unwrap().0 = addr;
    }

    /// `setExtra` sets the content used to initialize the block extra field.
    pub fn set_extra(&self, extra: Vec<u8>) {
        self.shared.mu.lock().unwrap().1 = extra;
    }

    /// `setRecommitInterval` updates the interval for miner sealing work recommitting.
    pub fn set_recommit_interval(&self, interval: Duration) {
        let _ = self.nw_tx.send(NwMsg::ResubmitInterval(interval));
    }

    /// `disablePreseal` disables pre-sealing mining feature
    pub fn disable_preseal(&self) {
        self.shared.noempty.store(true, Ordering::SeqCst);
    }

    /// `enablePreseal` enables pre-sealing mining feature
    pub fn enable_preseal(&self) {
        self.shared.noempty.store(false, Ordering::SeqCst);
    }

    /// `pending` returns the pending state and corresponding block.
    pub fn pending(&self, psi: &PrivateStateIdentifier) -> Option<(Arc<Block>, Rc<StateDb>, Rc<StateDb>)> {
        if !self.active {
            return None;
        }
        {
            let snap = self.shared.snapshot_state.lock().unwrap();
            if let Some((state, privs)) = snap.as_ref() {
                if let Some(p) = privs.get(&psi.0) {
                    let block = self.shared.snapshot_block.lock().unwrap().clone()?;
                    return Some((block, Rc::new(state.copy()), Rc::new(p.copy())));
                }
            }
        }
        // Go: `if w.snapshotState == nil { return nil, nil, nil }`
        if self.shared.snapshot_state.lock().unwrap().is_none() {
            return None;
        }
        // the first request of a PSI goes through the worker; its snapshots keep the PSI from now on
        self.shared.snapshot_psis.lock().unwrap().insert(psi.0.clone());
        // the worker thread itself (the state processor's permission check does an `eth_call` at
        // `pending` while a block is being built) cannot wait for its own loop
        if IN_WORKER_LOOP.with(|f| f.get()) {
            return None;
        }
        let (tx, rx) = channel();
        self.msg_tx.send(Msg::Pending(psi.0.clone(), tx)).ok()?;
        let r = rx.recv().ok()??;
        let (b, s, p) = r;
        Some((b, Rc::new(s), Rc::new(p)))
    }

    /// `pendingBlock` returns pending block.
    pub fn pending_block(&self) -> Option<Arc<Block>> {
        self.shared.snapshot_block.lock().unwrap().clone()
    }

    /// `start` sets the running status as 1 and triggers new work submitting.
    pub fn start(&self) {
        self.shared.running.store(true, Ordering::SeqCst);
        if let Some(istanbul) = &self.shared.engines.istanbul {
            let chain = self.shared.chain.clone();
            let head_chain = self.shared.chain.clone();
            let db = self.shared.chain.db().clone();
            let r = istanbul.start(
                chain,
                Box::new(move || head_chain.current_block()),
                Box::new(move |_r, h| quorum_ethdb::rawdb::has_bad_block(&*db, h)),
            );
            if let Err(e) = r {
                log::error!("Failed to start the istanbul engine err={}", e);
            }
        } else {
            log::warn!("no start of engine");
        }
        let _ = self.nw_tx.send(NwMsg::Start);
    }

    /// `stop` sets the running status as 0.
    pub fn stop(&self) {
        if let Some(istanbul) = &self.shared.engines.istanbul {
            let _ = istanbul.stop();
        }
        self.shared.running.store(false, Ordering::SeqCst);
    }

    /// `isRunning` returns an indicator whether worker is running or not.
    pub fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::SeqCst)
    }

    /// `close` terminates all background threads maintained by the worker.
    /// Note the worker does not support being closed multiple times.
    pub fn close(&self) {
        self.shared.running.store(false, Ordering::SeqCst);
        let _ = self.msg_tx.send(Msg::Exit);
        let _ = self.nw_tx.send(NwMsg::Exit);
        for u in self.subs.lock().unwrap().drain(..) {
            u();
        }
        let threads: Vec<_> = self.threads.lock().unwrap().drain(..).collect();
        // the worker thread owns the task channel; once it has exited the task loop ends
        for t in threads {
            let _ = t.join();
        }
    }

    /// `pendingLogsFeed`
    pub fn pending_logs_feed(&self) -> &Feed<Vec<Log>> {
        &self.shared.pending_logs_feed
    }

    /// The feed of `NewMinedBlockEvent`s (Go posts them on the event mux).
    pub fn mined_block_feed(&self) -> &Feed<NewMinedBlockEvent> {
        &self.shared.mined_feed
    }

    /// `unconfirmed`
    pub fn unconfirmed(&self) -> &UnconfirmedBlocks {
        &self.shared.unconfirmed
    }

    /// `w.resubmitAdjustCh <- &intervalAdjust{...}`, only use it for testing.
    pub fn post_resubmit_adjust(&self, ratio: f64, inc: bool) {
        let _ = self.nw_tx.send(NwMsg::Adjust { ratio, inc });
    }

    /// `postSideBlock` fires a side chain event, only use it for testing.
    pub fn post_side_block(&self, ev: ChainSideEvent) {
        let _ = self.msg_tx.send(Msg::ChainSide(ev));
    }

    /// Runs `f` on the worker thread and waits for its result (tests).
    pub fn call<R: Send + 'static>(&self, f: impl FnOnce(&mut WorkerCore) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = channel();
        self.msg_tx.send(Msg::Call(Box::new(move |c| {
            let _ = tx.send(f(c));
        }))).ok()?;
        rx.recv().ok()
    }
}

fn unsub<T: Clone + Send + 'static>(sub: Subscription<T>) -> Box<dyn Fn() + Send + Sync> {
    let sub = Mutex::new(Some(sub));
    Box::new(move || {
        if let Some(s) = sub.lock().unwrap().take() {
            s.unsubscribe();
        }
    })
}

/// `recalcRecommit` recalculates the resubmitting interval upon feedback.
pub fn recalc_recommit(min_recommit: Duration, prev: Duration, target: f64, inc: bool) -> Duration {
    let prev_f = prev.as_nanos() as f64;
    let next;
    if inc {
        let mut n = prev_f * (1.0 - INTERVAL_ADJUST_RATIO) + INTERVAL_ADJUST_RATIO * (target + INTERVAL_ADJUST_BIAS);
        let max = MAX_RECOMMIT_INTERVAL.as_nanos() as f64;
        if n > max {
            n = max;
        }
        next = n;
    } else {
        let mut n = prev_f * (1.0 - INTERVAL_ADJUST_RATIO) + INTERVAL_ADJUST_RATIO * (target - INTERVAL_ADJUST_BIAS);
        let min = min_recommit.as_nanos() as f64;
        if n < min {
            n = min;
        }
        next = n;
    }
    Duration::from_nanos(next as i64 as u64)
}

/// `newWorkLoop` is a standalone goroutine to submit new mining work upon received events.
fn new_work_loop(shared: Arc<Shared>, rx: Receiver<NwMsg>, work_tx: Sender<Msg>, recommit: Duration) {
    let mut recommit = recommit;
    let mut min_recommit = recommit; // minimal resubmit interval specified by user.
    let mut interrupt: Option<Arc<AtomicI32>> = None;
    let mut timestamp: i64 = 0; // timestamp for each round of mining.
    // the timer: Go starts it and discards the initial tick, so it is stopped until a commit
    // resets it
    let mut deadline: Option<Instant> = None;

    // commit aborts in-flight transaction execution with given signal and resubmits a new one.
    macro_rules! commit {
        ($noempty:expr, $s:expr, $clear:expr) => {{
            if let Some(i) = &interrupt {
                i.store($s, Ordering::SeqCst);
            }
            let i = Arc::new(AtomicI32::new(0));
            interrupt = Some(i.clone());
            if work_tx.send(Msg::NewWork(NewWorkReq { interrupt: i, noempty: $noempty, timestamp, clear_pending: $clear })).is_err() {
                return;
            }
            deadline = Some(Instant::now() + recommit);
            shared.new_txs.store(0, Ordering::SeqCst);
        }};
    }

    loop {
        let msg = match deadline {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match msg {
            Ok(NwMsg::Start) => {
                let n = shared.chain.current_block().number_u64();
                timestamp = unix_now();
                commit!(false, COMMIT_INTERRUPT_NEW_HEAD, Some(n));
            }
            Ok(NwMsg::ChainHead(head)) => {
                if let Some(h) = &shared.engines.handler {
                    let _ = h.new_chain_head();
                }
                let n = head.block.number_u64();
                timestamp = unix_now();
                commit!(false, COMMIT_INTERRUPT_NEW_HEAD, Some(n));
            }
            Err(RecvTimeoutError::Timeout) => {
                deadline = None;
                // If mining is running resubmit a new work cycle periodically to pull in higher
                // priced transactions. Disable this overhead for pending blocks.
                if shared.running.load(Ordering::SeqCst) && shared.chain_config.clique.as_ref().map_or(true, |c| c.period > 0) {
                    // Short circuit if no new transaction arrives.
                    if shared.new_txs.load(Ordering::SeqCst) == 0 {
                        deadline = Some(Instant::now() + recommit);
                        continue;
                    }
                    commit!(true, COMMIT_INTERRUPT_RESUBMIT, None);
                }
            }
            Ok(NwMsg::ResubmitInterval(mut interval)) => {
                // Adjust resubmit interval explicitly by user.
                if interval < MIN_RECOMMIT_INTERVAL {
                    log::warn!("Sanitizing miner recommit interval provided={:?} updated={:?}", interval, MIN_RECOMMIT_INTERVAL);
                    interval = MIN_RECOMMIT_INTERVAL;
                }
                log::info!("Miner recommit interval update from={:?} to={:?}", min_recommit, interval);
                min_recommit = interval;
                recommit = interval;
                if let Some(h) = &shared.hooks.read().unwrap().resubmit {
                    h(min_recommit, recommit);
                }
            }
            Ok(NwMsg::Adjust { ratio, inc }) => {
                // Adjust resubmit interval by feedback.
                if inc {
                    let target = recommit.as_nanos() as f64 / ratio;
                    recommit = recalc_recommit(min_recommit, recommit, target, true);
                } else {
                    recommit = recalc_recommit(min_recommit, recommit, min_recommit.as_nanos() as f64, false);
                }
                if let Some(h) = &shared.hooks.read().unwrap().resubmit {
                    h(min_recommit, recommit);
                }
            }
            Ok(NwMsg::Exit) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `taskLoop` is a standalone goroutine to fetch sealing task from the generator and push them
/// to consensus engine.
fn task_loop(shared: Arc<Shared>, rx: Receiver<(Arc<Block>, Signal)>, results: Sender<Arc<Block>>) {
    for (block, stop) in rx {
        let chain: Arc<dyn quorum_consensus::ChainHeaderReader> = shared.chain.clone();
        if let Err(e) = shared.engines.engine.seal(chain, block, results.clone(), stop) {
            log::warn!("Block sealing failed err={}", e);
        }
    }
}

impl WorkerCore {
    fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::SeqCst)
    }

    /// `mainLoop` is a standalone goroutine to regenerate the sealing task based on the
    /// received event (and, here, `resultLoop`).
    fn main_loop(&mut self, rx: Receiver<Msg>) {
        IN_WORKER_LOOP.with(|f| f.set(true));
        loop {
            let msg = match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            };
            match msg {
                Msg::NewWork(req) => {
                    if let Some(n) = req.clear_pending {
                        self.clear_pending(n);
                    }
                    self.commit_new_work(Some(&req.interrupt), req.noempty, req.timestamp);
                }
                Msg::ChainSide(ev) => self.on_chain_side(ev),
                Msg::NewTxs(ev) => self.on_new_txs(ev),
                Msg::Result(block) => self.on_result(block),
                Msg::Pending(psi, reply) => {
                    let r = self.pending(&PrivateStateIdentifier(psi));
                    let _ = reply.send(r);
                }
                Msg::Call(f) => f(self),
                Msg::Exit => break,
            }
        }
        // `close`: terminates any leftover sealing
        if let Some(s) = self.seal_stop.take() {
            s.close();
        }
    }

    /// clearPending cleans the stale pending tasks.
    fn clear_pending(&mut self, number: u64) {
        self.pending_tasks.retain(|_, t| t.block.number_u64() + STALE_THRESHOLD > number);
    }

    fn on_chain_side(&mut self, ev: ChainSideEvent) {
        // Short circuit for duplicate side blocks
        let h = ev.block.hash();
        if self.local_uncles.contains_key(&h) || self.remote_uncles.contains_key(&h) {
            return;
        }
        // Add side block to possible uncle block set depending on the author.
        let local = self.shared.is_local_block.as_ref().map_or(false, |f| f(&ev.block));
        if local {
            self.local_uncles.insert(h, ev.block.clone());
        } else {
            self.remote_uncles.insert(h, ev.block.clone());
        }
        // If our mining block contains less than 2 uncle blocks, add the new uncle block if
        // valid and regenerate a mining block.
        if self.is_running() && self.current.as_ref().map_or(false, |c| c.uncles.len() < 2) {
            let start = Instant::now();
            let ok = {
                let env = self.current.as_mut().unwrap();
                Self::commit_uncle(env, &ev.block.header()).is_ok()
            };
            if ok {
                let uncles = self.current_uncles();
                let _ = self.commit(&uncles, false, true, start);
            }
        }
    }

    /// The uncle headers of the current environment (Go: `w.current.uncles.Each(...)`).
    fn current_uncles(&self) -> Vec<Header> {
        let mut uncles = Vec::new();
        if let Some(env) = &self.current {
            for hash in &env.uncles {
                let uncle = self.local_uncles.get(hash).or_else(|| self.remote_uncles.get(hash));
                if let Some(u) = uncle {
                    uncles.push(u.header());
                }
            }
        }
        uncles
    }

    fn on_new_txs(&mut self, ev: NewTxsEvent) {
        // Apply transactions to the pending state if we're not mining.
        //
        // Note all transactions received may not be continuous with transactions already
        // included in the current mining block. These transactions will be automatically
        // eliminated.
        let n = ev.txs.len() as i32;
        if !self.is_running() && self.current.is_some() {
            // If block is already full, abort
            let full = self.current.as_ref().and_then(|c| c.gas_pool).map_or(false, |gp| gp.gas() < TX_GAS);
            if full {
                return;
            }
            let coinbase = self.shared.mu.lock().unwrap().0;
            let signer_env = self.current.as_ref().unwrap();
            let mut txs: HashMap<Address, Vec<Arc<Transaction>>> = HashMap::new();
            for tx in &ev.txs {
                let acc = sender(&*signer_env.signer(), tx).unwrap_or_default();
                txs.entry(acc).or_default().push(tx.clone());
            }
            let mut txset = TransactionsByPriceAndNonce::new(signer_env.signer(), txs);
            let tcount = signer_env.tcount;
            self.commit_transactions(&mut txset, coinbase, None);
            // Only update the snapshot if any new transactons were added to the pending block
            if tcount != self.current.as_ref().unwrap().tcount {
                self.update_snapshot();
            }
        } else {
            // Special case, if the consensus engine is 0 period clique(dev mode), submit mining
            // work here since all empty submission will be rejected by clique. Of course the
            // advance sealing(empty submission) is disabled.
            if self.shared.chain_config.clique.as_ref().map_or(false, |c| c.period == 0) {
                let ts = unix_now();
                self.commit_new_work(None, true, ts);
            }
        }
        self.shared.new_txs.fetch_add(n, Ordering::SeqCst);
    }

    /// `resultLoop` handles a sealing result: submitting and flushing relative data to the
    /// database.
    fn on_result(&mut self, block: Arc<Block>) {
        // Short circuit when receiving duplicate result caused by resubmitting.
        if self.shared.chain.has_block(&block.hash(), block.number_u64()) {
            return;
        }
        let sealhash = self.shared.engines.engine.seal_hash(&block.header());
        let hash = block.hash();
        let task = match self.pending_tasks.get(&sealhash) {
            Some(t) => t,
            None => {
                log::error!("Block found but no relative pending task number={} sealhash={} hash={}", block.number(), short(&sealhash), short(&hash));
                return;
            }
        };
        // Different block could share same sealhash, deep copy here to prevent write-write
        // conflict.
        let mut pub_receipts: Vec<Receipt> = Vec::with_capacity(task.receipts.len());
        let mut prv_receipts: Vec<Receipt> = Vec::with_capacity(task.private_receipts.len());
        let mut logs: Vec<Log> = Vec::new();
        let offset = task.receipts.len();
        let number = block.number();
        for (i, receipt) in task.receipts.iter().enumerate() {
            let mut receipt = receipt.clone();
            // add block location fields
            receipt.block_hash = hash;
            receipt.block_number = Some(number);
            receipt.transaction_index = i as u64;

            // Update the block hash in all logs since it is now available and not when the
            // receipt/log of individual transactions were created.
            for l in receipt.logs.iter_mut() {
                l.block_hash = hash;
            }
            logs.extend(receipt.logs.iter().cloned());

            // If this was a public privacy marker transaction then there will be an associated
            // private receipt to handle.
            if receipt.ps_receipts.is_some() {
                let is_marker = block.transactions().iter().find(|t| t.hash() == receipt.tx_hash).map_or(false, |t| t.is_privacy_marker());
                if is_marker {
                    if let Some(m) = receipt.ps_receipts.as_mut() {
                        for marker_receipt in m.values_mut() {
                            marker_receipt.block_hash = hash;
                            marker_receipt.block_number = Some(number);
                            marker_receipt.transaction_index = i as u64;
                            for l in marker_receipt.logs.iter_mut() {
                                l.block_hash = hash;
                            }
                            // Note that we don't append logs here, else will get duplicates.
                        }
                    }
                }
            }
            pub_receipts.push(receipt);
        }

        for (i, receipt) in task.private_receipts.iter().enumerate() {
            let mut receipt = receipt.clone();
            // add block location fields
            receipt.block_hash = hash;
            receipt.block_number = Some(number);
            receipt.transaction_index = (i + offset) as u64;

            for l in receipt.logs.iter_mut() {
                l.block_hash = hash;
            }
            logs.extend(receipt.logs.iter().cloned());

            if let Some(m) = receipt.ps_receipts.as_mut() {
                for ps_receipt in m.values_mut() {
                    // if block location fields are already populated then this is a privacy
                    // marker receipt and it is already handled - skip processing it again
                    if ps_receipt.block_number.is_some() {
                        continue;
                    }
                    // add block location fields
                    ps_receipt.block_hash = hash;
                    ps_receipt.block_number = Some(number);
                    ps_receipt.transaction_index = (i + offset) as u64;
                    for l in ps_receipt.logs.iter_mut() {
                        l.block_hash = hash;
                    }
                    logs.extend(ps_receipt.logs.iter().cloned());
                }
            }
            prv_receipts.push(receipt);
        }

        let all_receipts = task.private_state_repo.merge_receipts(&pub_receipts, &prv_receipts);

        // Commit block and state to database.
        if let Err(e) = self.shared.chain.write_block_with_state(&block, &all_receipts, &logs, &task.state, &*task.private_state_repo, true) {
            log::error!("Failed writing block to chain err={}", e);
            return;
        }
        if let Err(e) = quorum_ethdb::rawdb::write_private_block_bloom(&**self.shared.chain.db(), block.number_u64(), &prv_receipts) {
            log::error!("Failed writing private block bloom err={}", e);
            return;
        }
        log::info!("Successfully sealed new block number={} sealhash={} hash={} elapsed={:?}", number, short(&sealhash), short(&hash), task.created_at.elapsed());

        // Broadcast the block and announce chain insertion event
        self.shared.mined_feed.send(NewMinedBlockEvent { block: block.clone() });

        // Insert the block into the set of pending ones to resultLoop for confirmations
        self.shared.unconfirmed.insert(block.number_u64(), block.hash());
    }

    /// `makeCurrent` creates a new environment for the current cycle.
    fn make_current(&mut self, parent: &Block, header: Header) -> Result<(), String> {
        // Retrieve the parent state to execute on top
        let (public_state, private_state_repo) = self.shared.chain.state_at(&parent.root()).map_err(|e| e.to_string())?;

        let mut env = Environment {
            chain_config: self.shared.chain_config.clone(),
            state: public_state,
            ancestors: HashSet::new(),
            family: HashSet::new(),
            uncles: Vec::new(),
            tcount: 0,
            gas_pool: None,
            used_gas: Rc::new(Cell::new(0)),
            header,
            txs: Vec::new(),
            receipts: Vec::new(),
            private_receipts: Vec::new(),
            private_state_repo,
        };
        // when 08 is processed ancestors contain 07 (quick block)
        for ancestor in self.shared.chain.get_blocks_from_hash(&parent.hash(), 7) {
            for uncle in ancestor.uncles() {
                env.family.insert(uncle.hash());
            }
            env.family.insert(ancestor.hash());
            env.ancestors.insert(ancestor.hash());
        }
        // Keep track of transactions which return errors so they can be removed
        env.tcount = 0;
        self.current = Some(env);
        Ok(())
    }

    /// `commitUncle` adds the given block to uncle block set, returns error if failed to add.
    fn commit_uncle(env: &mut Environment, uncle: &Header) -> Result<(), String> {
        let hash = uncle.hash();
        if env.uncles.contains(&hash) {
            return Err("uncle not unique".into());
        }
        if env.header.parent_hash == uncle.parent_hash {
            return Err("uncle is sibling".into());
        }
        if !env.ancestors.contains(&uncle.parent_hash) {
            return Err("uncle's parent unknown".into());
        }
        if env.family.contains(&hash) {
            return Err("uncle already included".into());
        }
        env.uncles.push(hash);
        Ok(())
    }

    /// `updateSnapshot` updates pending snapshot block and state.
    fn update_snapshot(&mut self) {
        let uncles = self.current_uncles();
        let env = match &self.current {
            Some(e) => e,
            None => return,
        };
        let mut h = env.header.clone();
        h.gas_used = env.used_gas.get();
        let block = Block::new(&h, &env.txs, &uncles, &env.receipts, &mut quorum_trie::StackTrie::new(None));
        self.snapshot_state = Some(env.state.copy());
        let mut privs = HashMap::new();
        for psi in self.shared.snapshot_psis.lock().unwrap().iter() {
            if let Ok(p) = env.private_state_repo.state_psi(&PrivateStateIdentifier(psi.clone())) {
                privs.insert(psi.clone(), p.copy());
            }
        }
        *self.shared.snapshot_state.lock().unwrap() = Some((env.state.copy(), privs));
        *self.shared.snapshot_block.lock().unwrap() = Some(Arc::new(block));
    }

    /// `pending` returns the pending state and corresponding block.
    fn pending(&self, psi: &PrivateStateIdentifier) -> Option<(Arc<Block>, StateDb, StateDb)> {
        // return a snapshot
        let state = self.snapshot_state.as_ref()?;
        let block = self.shared.snapshot_block.lock().unwrap().clone()?;
        let private_state = match self.current.as_ref()?.private_state_repo.state_psi(psi) {
            Ok(s) => s,
            Err(e) => {
                log::error!("Unable to retrieve private state psi={} err={}", psi, e);
                return None;
            }
        };
        Some((block, state.copy(), private_state.copy()))
    }

    fn commit_transaction(&mut self, tx: &Arc<Transaction>, coinbase: Address) -> Result<Vec<Log>, CoreError> {
        let chain = self.shared.chain.clone();
        let chain_ctx: Arc<dyn ChainContext> = chain.clone();
        let config = self.shared.chain_config.clone();
        let vm_config: VmConfig = chain.vm_config().clone();
        let env = self.current.as_mut().expect("current environment");
        let public_state_db = env.state.clone();
        let snap = public_state_db.snapshot();
        let private_state_repo = env.private_state_repo.clone();
        let txn_start = Instant::now();

        let mut private_state_snapshots: HashMap<PrivateStateIdentifier, i32> = HashMap::new();
        let mps_receipt = match handle_mps(env, &chain_ctx, &config, &vm_config, tx, coinbase, false, &mut private_state_snapshots) {
            Ok(r) => r,
            Err(e) => {
                revert_to_private_state_snapshots(&private_state_repo, &private_state_snapshots);
                return Err(e);
            }
        };
        let private_state_db = match private_state_repo.default_state() {
            Ok(s) => s,
            Err(e) => {
                revert_to_private_state_snapshots(&private_state_repo, &private_state_snapshots);
                return Err(CoreError::Other(e));
            }
        };
        private_state_db.prepare(tx.hash(), Hash::default(), env.tcount);
        public_state_db.prepare(tx.hash(), Hash::default(), env.tcount);
        private_state_snapshots.insert(private_state_repo.default_state_metadata().id.clone(), private_state_db.snapshot());
        env.header.gas_used = env.used_gas.get();
        let gp = env.gas_pool.as_mut().expect("gas pool");
        let (mut receipt, private_receipt) = match apply_transaction(
            &config,
            Some(&chain_ctx),
            Some(&coinbase),
            gp,
            &public_state_db,
            &private_state_db,
            &env.header,
            tx,
            &env.used_gas,
            &vm_config,
            private_state_repo.is_mps(),
            Some(&private_state_repo),
            false,
        ) {
            Ok(r) => r,
            Err(e) => {
                public_state_db.revert_to_snapshot(snap);
                revert_to_private_state_snapshots(&private_state_repo, &private_state_snapshots);
                return Err(e);
            }
        };
        env.header.gas_used = env.used_gas.get();
        env.txs.push(tx.clone());
        quorum_log::emit_checkpoint(
            quorum_log::TX_COMPLETED,
            vec![
                quorum_log::Value::Str("tx".into()),
                quorum_log::Value::Str(tx.hash().hex()),
                quorum_log::Value::Str("time".into()),
                quorum_log::ToLogValue::to_log_value(&txn_start.elapsed()),
            ],
        );
        log::debug!("Transaction completed tx={} time={:?}", short(&tx.hash()), txn_start.elapsed());

        // Quorum
        let mut logs = receipt.logs.clone();
        if let Some(pr) = private_receipt {
            let (new_private_receipt, private_logs) = handle_private_receipt(&mut receipt, pr, mps_receipt.as_ref(), tx, &private_state_db, Some(&private_state_repo), Some(&chain_ctx));
            env.private_receipts.push(new_private_receipt);
            logs.extend(private_logs);
        }
        // End Quorum
        env.receipts.push(receipt);
        // (Go appends the public receipt before handlePrivateReceipt, which modifies it in
        // place: the receipt pushed here is the modified one)
        Ok(logs)
    }

    /// `commitTransactions`: returns true when the work was discarded (new head interrupt).
    fn commit_transactions(&mut self, txs: &mut TransactionsByPriceAndNonce, coinbase: Address, interrupt: Option<&Arc<AtomicI32>>) -> bool {
        // Short circuit if current is nil
        if self.current.is_none() {
            return true;
        }
        {
            let env = self.current.as_mut().unwrap();
            if env.gas_pool.is_none() {
                let mut gp = GasPool::default();
                gp.add_gas(env.header.gas_limit);
                env.gas_pool = Some(gp);
            }
        }

        let mut coalesced_logs: Vec<Log> = Vec::new();

        let loop_start = Instant::now(); // Quorum
        loop {
            // In the following three cases, we will interrupt the execution of the transaction.
            // (1) new head block event arrival, the interrupt signal is 1
            // (2) worker start or restart, the interrupt signal is 1
            // (3) worker recreate the mining block with any newly arrived transactions, the
            //     interrupt signal is 2.
            // For the first two cases, the semi-finished work will be discarded. For the third
            // case, the semi-finished work will be submitted to the consensus engine.
            if let Some(i) = interrupt {
                let v = i.load(Ordering::SeqCst);
                if v != COMMIT_INTERRUPT_NONE {
                    log::info!("Aborting transaction processing due to 'commitInterruptNewHead', elapsed time={:?}", loop_start.elapsed()); // Quorum
                    // Notify resubmit loop to increase resubmitting interval due to too frequent
                    // commits.
                    if v == COMMIT_INTERRUPT_RESUBMIT {
                        let env = self.current.as_ref().unwrap();
                        let limit = env.header.gas_limit;
                        let mut ratio = (limit - env.gas_pool.unwrap().gas()) as f64 / limit as f64;
                        if ratio < 0.1 {
                            ratio = 0.1;
                        }
                        let _ = self.nw_tx.send(NwMsg::Adjust { ratio, inc: true });
                    }
                    return v == COMMIT_INTERRUPT_NEW_HEAD;
                }
            }
            // If we don't have enough gas for any further transactions then we're done
            if self.current.as_ref().unwrap().gas_pool.unwrap().gas() < TX_GAS {
                log::trace!("Not enough gas for further transactions");
                break;
            }
            // Retrieve the next transaction and abort if all done
            let tx = match txs.peek() {
                Some(t) => t.clone(),
                None => break,
            };
            // Error may be ignored here. The error has already been checked during transaction
            // acceptance is the transaction pool.
            //
            // We use the eip155 signer regardless of the current hf.
            let from = {
                let env = self.current.as_ref().unwrap();
                sender(&*env.signer(), &tx).unwrap_or_default()
            };
            // Check whether the tx is replay protected. If we're not in the EIP155 hf phase,
            // start ignoring the sender until we do.
            if tx.protected() && !self.shared.chain_config.is_eip155(&self.current.as_ref().unwrap().header.number) && !tx.is_private() {
                log::trace!("Ignoring reply protected transaction hash={}", short(&tx.hash()));
                txs.pop();
                continue;
            }
            // Start executing the transaction
            match self.commit_transaction(&tx, coinbase) {
                Err(CoreError::GasLimitReached) => {
                    // Pop the current out-of-gas transaction without shifting in the next from
                    // the account
                    log::trace!("Gas limit exceeded for current block sender={:x}", from);
                    txs.pop();
                }
                Err(CoreError::NonceTooLow) => {
                    // New head notification data race between the transaction pool and miner,
                    // shift
                    log::trace!("Skipping transaction with low nonce sender={:x} nonce={}", from, tx.nonce());
                    txs.shift();
                }
                Err(CoreError::NonceTooHigh) => {
                    // Reorg notification data race between the transaction pool and miner, skip
                    // account =
                    log::trace!("Skipping account with hight nonce sender={:x} nonce={}", from, tx.nonce());
                    txs.pop();
                }
                Ok(logs) => {
                    // Everything ok, collect the logs and shift in the next transaction from
                    // the same account
                    coalesced_logs.extend(logs);
                    self.current.as_mut().unwrap().tcount += 1;
                    txs.shift();
                }
                Err(CoreError::TxTypeNotSupported) => {
                    // Pop the unsupported transaction without shifting in the next from the
                    // account
                    log::trace!("Skipping unsupported transaction type sender={:x} type={}", from, tx.tx_type());
                    txs.pop();
                }
                Err(e) => {
                    // Strange error, discard the transaction and get the next in line (note,
                    // the nonce-too-high clause will prevent us from executing in vain).
                    log::debug!("Transaction failed, account skipped hash={} err={}", short(&tx.hash()), e);
                    txs.shift();
                }
            }
        }

        if !self.is_running() && !coalesced_logs.is_empty() {
            // We don't push the pendingLogsEvent while we are mining. The reason is that when
            // we are mining, the worker will regenerate a mining block every 3 seconds. In
            // order to avoid pushing the repeated pendingLog, we disable the pending log
            // pushing.
            //
            // make a copy, the state caches the logs and these logs get "upgraded" from
            // pending to mined logs by filling in the block hash when the block was mined by
            // the local miner. (the logs are values here, cloning is the copy)
            self.shared.pending_logs_feed.send(coalesced_logs.clone());
        }
        // Notify resubmit loop to decrease resubmitting interval if current interval is larger
        // than the user-specified one.
        if interrupt.is_some() {
            let _ = self.nw_tx.send(NwMsg::Adjust { ratio: 0.0, inc: false });
        }
        false
    }

    /// `commitNewWork` generates several new sealing tasks based on the parent block.
    fn commit_new_work(&mut self, interrupt: Option<&Arc<AtomicI32>>, noempty: bool, timestamp: i64) {
        let (coinbase, extra) = self.shared.mu.lock().unwrap().clone();

        let tstart = Instant::now();
        let parent = self.shared.chain.current_block();

        let mut timestamp = timestamp;
        if parent.time() >= timestamp as u64 {
            timestamp = parent.time() as i64 + 1;
        }
        let min_gas_limit = self.shared.chain_config.get_miner_min_gas_limit(&parent.number(), quorum_params::DEFAULT_MIN_GAS_LIMIT);
        let mut header = Header {
            parent_hash: parent.hash(),
            number: parent.number() + U256::from(1u64),
            gas_limit: quorum_core::block_validator::calc_gas_limit(&parent, min_gas_limit, self.shared.config.gas_floor, self.shared.config.gas_ceil),
            extra,
            time: timestamp as u64,
            ..Default::default()
        };
        // Only set the coinbase if our consensus engine is running (avoid spurious block rewards)
        if self.is_running() {
            if coinbase == Address::default() {
                log::error!("Refusing to mine without etherbase");
                return;
            }
            header.coinbase = coinbase;
        }
        if let Err(e) = self.shared.engines.engine.prepare(&*self.shared.chain, &mut header) {
            log::error!("Failed to prepare header for mining err={}", e);
            return;
        }
        // If we are care about TheDAO hard-fork check whether to override the extra-data or not
        if let Some(dao_block) = self.shared.chain_config.dao_fork_block {
            // Check whether the block is among the fork extra-override range
            let limit = dao_block + quorum_params::dao_fork_extra_range();
            if header.number >= dao_block && header.number < limit {
                // Depending whether we support or oppose the fork, override differently
                if self.shared.chain_config.dao_fork_support {
                    header.extra = quorum_params::dao_fork_block_extra();
                } else if header.extra == quorum_params::dao_fork_block_extra() {
                    header.extra = Vec::new(); // If miner opposes, don't let it use the reserved extra-data
                }
            }
        }
        // Could potentially happen if starting to mine in an odd state.
        let number = header.number;
        if let Err(e) = self.make_current(&parent, header) {
            log::error!("Failed to create mining context err={}", e);
            return;
        }
        // Create the current work task and check any fork transitions needed
        {
            let cc = &self.shared.chain_config;
            let env = self.current.as_ref().unwrap();
            if cc.dao_fork_support && cc.dao_fork_block == Some(number) {
                quorum_consensus::misc::apply_dao_hard_fork(&env.state);
            }
        }
        // Accumulate the uncles for the current block
        let mut uncles: Vec<Header> = Vec::with_capacity(2);
        for blocks in [&mut self.local_uncles, &mut self.remote_uncles] {
            // Clean up stale uncle blocks first
            let n = number.as_limbs()[0];
            blocks.retain(|_, u| u.number_u64() + STALE_THRESHOLD > n);
            for (hash, uncle) in blocks.iter() {
                if uncles.len() == 2 {
                    break;
                }
                match Self::commit_uncle(self.current.as_mut().unwrap(), &uncle.header()) {
                    Err(e) => log::trace!("Possible uncle rejected hash={} reason={}", short(hash), e),
                    Ok(()) => {
                        log::debug!("Committing new uncle to block hash={}", short(hash));
                        uncles.push(uncle.header());
                    }
                }
            }
        }

        // Create an empty block based on temporary copied state for sealing in advance without
        // waiting block execution finished.
        if !noempty && !self.shared.noempty.load(Ordering::SeqCst) {
            let _ = self.commit(&uncles, false, false, tstart);
        }

        // Fill the block with all available pending transactions.
        let pending = match self.shared.pool.pending() {
            Ok(p) => p,
            Err(e) => {
                log::error!("Failed to fetch pending transactions err={}", e);
                return;
            }
        };
        // Short circuit if there is no available pending transactions. But if we disable empty
        // precommit already, ignore it. Since empty block is necessary to keep the liveness of
        // the network.
        if pending.is_empty() && !self.shared.noempty.load(Ordering::SeqCst) {
            self.update_snapshot();
            return;
        }
        // Split the pending transactions into locals and remotes
        let mut local_txs: HashMap<Address, Vec<Arc<Transaction>>> = HashMap::new();
        let mut remote_txs = pending;
        for account in self.shared.pool.locals() {
            if let Some(txs) = remote_txs.get(&account) {
                if !txs.is_empty() {
                    let txs = remote_txs.remove(&account).unwrap();
                    local_txs.insert(account, txs);
                }
            }
        }
        if !local_txs.is_empty() {
            let signer = self.current.as_ref().unwrap().signer();
            let mut txs = TransactionsByPriceAndNonce::new(signer, local_txs);
            if self.commit_transactions(&mut txs, coinbase, interrupt) {
                return;
            }
        }
        if !remote_txs.is_empty() {
            let signer = self.current.as_ref().unwrap().signer();
            let mut txs = TransactionsByPriceAndNonce::new(signer, remote_txs);
            if self.commit_transactions(&mut txs, coinbase, interrupt) {
                return;
            }
        }
        let full = true;
        let _ = self.commit(&uncles, full, true, tstart);
    }

    /// `commit` runs any post-transaction state modifications, assembles the final block and
    /// commits new work if consensus engine is running. `full_hook` calls Go's `interval`
    /// (`fullTaskHook`).
    fn commit(&mut self, uncles: &[Header], full_hook: bool, update: bool, start: Instant) -> Result<(), String> {
        let running = self.is_running();
        let shared = self.shared.clone();
        let (receipts, private_receipts, s, psr_copy, block, tcount) = {
            let env = self.current.as_mut().ok_or("no environment")?;
            // Deep copy receipts here to avoid interaction between different tasks.
            let receipts = env.receipts.clone();
            let private_receipts = env.private_receipts.clone(); // Quorum

            let s = env.state.copy();
            let psr_copy: Repo = Rc::from(env.private_state_repo.copy());
            env.header.gas_used = env.used_gas.get();
            let block = match shared.engines.engine.finalize_and_assemble(&*shared.chain, &mut env.header, &s, &env.txs, uncles, &receipts) {
                Ok(b) => Arc::new(b),
                Err(e) => return Err(e.to_string()),
            };
            (receipts, private_receipts, s, psr_copy, block, env.tcount)
        };
        if running {
            if full_hook {
                if let Some(h) = &shared.hooks.read().unwrap().full_task {
                    h();
                }
            }
            let fees = total_fees(&block, &receipts);
            let task = Task { receipts, private_receipts, state: s, private_state_repo: psr_copy, block: block.clone(), created_at: Instant::now() };
            self.submit_task(task);
            shared.unconfirmed.shift(block.number_u64().wrapping_sub(1));
            log::info!(
                "Commit new mining work number={} sealhash={} uncles={} txs={} gas={} fees={:.18} elapsed={:?}",
                block.number(),
                short(&shared.engines.engine.seal_hash(&block.header())),
                uncles.len(),
                tcount,
                block.gas_used(),
                fees,
                start.elapsed()
            );
        }
        if update {
            self.update_snapshot();
        }
        Ok(())
    }

    /// The part of Go's `taskLoop` that handles a task: hooks, the duplicate check, the
    /// interruption of the previous sealing and the registration of the pending task. The call
    /// into `Engine::seal` itself is made by the task loop thread.
    fn submit_task(&mut self, task: Task) {
        let shared = self.shared.clone();
        if let Some(h) = &shared.hooks.read().unwrap().new_task {
            h(&task);
        }
        // Reject duplicate sealing work due to resubmitting.
        let seal_hash = shared.engines.engine.seal_hash(&task.block.header());
        if seal_hash == self.prev_seal_hash {
            return;
        }
        // Interrupt previous sealing operation
        if let Some(s) = self.seal_stop.take() {
            s.close();
        }
        let stop = Signal::new();
        self.seal_stop = Some(stop.clone());
        self.prev_seal_hash = seal_hash;

        if let Some(h) = &shared.hooks.read().unwrap().skip_seal {
            if h(&task) {
                return;
            }
        }
        let block = task.block.clone();
        self.pending_tasks.insert(seal_hash, task);
        if self.task_tx.send((block, stop)).is_err() {
            log::warn!("Block sealing failed err=worker closed");
        }
    }

    /// The pending tasks (tests).
    pub fn pending_task_count(&self) -> usize {
        self.pending_tasks.len()
    }

    /// The current environment's header, transactions and receipts count (tests).
    pub fn current_info(&self) -> Option<(Header, usize, usize)> {
        self.current.as_ref().map(|e| (e.header.clone(), e.txs.len(), e.receipts.len()))
    }

    /// Runs `commit_new_work` directly (tests).
    pub fn commit_new_work_for_test(&mut self, noempty: bool, timestamp: i64) {
        self.commit_new_work(None, noempty, timestamp);
    }
}

/// `totalFees` computes total consumed fees in ETH. Block transactions and receipts have to
/// have the same order.
pub fn total_fees(block: &Block, receipts: &[Receipt]) -> f64 {
    let mut fees_wei = 0f64;
    for (i, tx) in block.transactions().iter().enumerate() {
        if let Some(r) = receipts.get(i) {
            fees_wei += r.gas_used as f64 * u256_to_f64(&tx.gas_price());
        }
    }
    fees_wei / 1e18
}

fn u256_to_f64(v: &U256) -> f64 {
    v.as_limbs().iter().rev().fold(0f64, |acc, l| acc * 18446744073709551616.0 + *l as f64)
}

/// Quorum
///
/// revertToPrivateStateSnapshots attempts to revert all private states to the provided
/// snapshots
fn revert_to_private_state_snapshots(repo: &Repo, snapshots: &HashMap<PrivateStateIdentifier, i32>) {
    for (psi, snapshot) in snapshots {
        match repo.state_psi(psi) {
            Ok(private_state) => private_state.revert_to_snapshot(*snapshot),
            Err(e) => log::warn!("unable to revert to snapshot psi={} snapshot={} err={}", psi, snapshot, e),
        }
    }
}

/// Quorum
///
/// handling MPS scenario for a private transaction. It also captures the snapshot before
/// applying the transaction
///
/// handleMPS returns the auxiliary receipt and fills the non-nil snapshots.
///
/// Caller must check for error and reverts private states.
#[allow(clippy::too_many_arguments)]
fn handle_mps(
    env: &mut Environment,
    bc: &Arc<dyn ChainContext>,
    config: &Arc<ChainConfig>,
    vm_config: &VmConfig,
    tx: &Arc<Transaction>,
    coinbase: Address,
    apply_on_party_only: bool,
    snapshots: &mut HashMap<PrivateStateIdentifier, i32>,
) -> Result<Option<Receipt>, CoreError> {
    let private_state_repo = env.private_state_repo.clone();
    if !(tx.is_private() && private_state_repo.is_mps()) {
        return Ok(None);
    }
    let tcount = env.tcount;
    let state = env.state.clone();
    let snaps = RefCell::new(HashMap::new());
    let public_state_db_factory = || {
        let db = Rc::new(state.copy());
        db.prepare(tx.hash(), Hash::default(), tcount);
        db
    };
    let repo2 = private_state_repo.clone();
    let private_state_db_factory = |psi: &PrivateStateIdentifier| -> Result<Rc<StateDb>, CoreError> {
        let db = repo2.state_psi(psi).map_err(CoreError::Other)?;
        db.prepare(tx.hash(), Hash::default(), tcount);
        snaps.borrow_mut().insert(psi.clone(), db.snapshot());
        Ok(db)
    };
    env.header.gas_used = env.used_gas.get();
    let gp = env.gas_pool.expect("gas pool");
    let r = apply_transaction_on_mps(
        config,
        Some(bc),
        Some(&coinbase),
        &gp,
        &public_state_db_factory,
        &private_state_db_factory,
        &env.header,
        tx,
        &env.used_gas,
        vm_config,
        &private_state_repo,
        apply_on_party_only,
        false,
    );
    snapshots.extend(snaps.into_inner());
    r.map(Some)
}
