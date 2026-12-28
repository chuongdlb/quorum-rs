//! Port of `core/tx_pool.go`.
//!
//! Differences from Go (concurrency, metrics):
//!  * Go guards the pool with a `sync.RWMutex`; here one `Mutex<Inner>` guards the same fields
//!    (the read-only entry points `GasPrice`, `Nonce`, `Stats` and `Status` therefore serialise
//!    with the writers). `StateDb` is not thread-safe, the pool's states live in [`StateCell`]s.
//!  * `scheduleReorgLoop` and `runReorg` run on one thread: Go's loop only hands a finished
//!    request set to a goroutine and waits for it to end before launching the next, requests
//!    that arrive meanwhile are merged exactly as before (they are recorded under `reorg.st`
//!    and are not lost while a run is in progress).
//!  * The main `loop` waits on the chain head channel with a timeout equal to the next ticker
//!    deadline; it ends when the chain head subscription is closed.
//!  * Metrics (meters and gauges) are not exported.
//!  * Quorum's permission check is the injectable hook of [`crate::permission`].

use crate::error::Error;
use crate::events::{ChainHeadEvent, NewTxsEvent};
use crate::feed::{Feed, Subscription};
use crate::blockchain::{BlockChain, Scope};
use crate::mps::PrivateStateRepository;
use crate::state_transition::intrinsic_gas;
use crate::tx_journal::TxJournal;
use crate::tx_list::{Tx, TxList, TxPricedList, TxSortedMap};
use crate::tx_noncer::{StateCell, TxNoncer};
use quorum_common::prque::Prque;
use quorum_common::{Address, Hash, U256};
use quorum_consensus::Signal;
use quorum_params::ChainConfig;
use quorum_state::StateDb;
use quorum_types::{latest_signer, sender, tx_difference, Block, Header, Signer, LEGACY_TX_TYPE};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// chainHeadChanSize is the size of channel listening to ChainHeadEvent.
pub const CHAIN_HEAD_CHAN_SIZE: usize = 10;

/// txSlotSize is used to calculate how many data slots a single transaction takes up based on
/// its size. The slots are used as DoS protection, ensuring that validating a new transaction
/// remains a constant operation (in reality O(maxslots), where max slots are 4 currently).
const TX_SLOT_SIZE: u64 = 32 * 1024;

// txMaxSize is the maximum size a single transaction can have. This field has non-trivial
// consequences: larger transactions are significantly harder and more expensive to propagate;
// larger transactions also take more resources to validate whether they fit into the pool or
// not.
// txMaxSize = 4 * txSlotSize // 128KB
// Quorum - value above is not used. instead, ChainConfig.TransactionSizeLimit is used

/// Time interval to check for evictable transactions (Go `evictionInterval`, a `var` there so
/// that the tests can shorten it).
static EVICTION_INTERVAL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(60_000);

fn eviction_interval() -> Duration {
    Duration::from_millis(EVICTION_INTERVAL_MS.load(std::sync::atomic::Ordering::Relaxed))
}
/// Time interval to report transaction pool stats
const STATS_REPORT_INTERVAL: Duration = Duration::from_secs(8);

/// TxStatus is the current status of a transaction as seen by the pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxStatus {
    Unknown,
    Queued,
    Pending,
    Included,
}

/// blockChain provides the state of blockchain and current gas limit to do some pre checks in
/// tx pool and event subscribers.
pub trait TxPoolChain: Send + Sync {
    fn current_block(&self) -> Arc<Block>;
    fn get_block(&self, hash: &Hash, number: u64) -> Option<Arc<Block>>;
    fn state_at(&self, root: &Hash) -> Result<(Rc<StateDb>, Rc<dyn PrivateStateRepository>), Error>;

    fn subscribe_chain_head_event(&self) -> Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)>;
}

impl TxPoolChain for BlockChain {
    fn current_block(&self) -> Arc<Block> {
        BlockChain::current_block(self)
    }

    fn get_block(&self, hash: &Hash, number: u64) -> Option<Arc<Block>> {
        BlockChain::get_block(self, hash, number)
    }

    fn state_at(&self, root: &Hash) -> Result<(Rc<StateDb>, Rc<dyn PrivateStateRepository>), Error> {
        BlockChain::state_at(self, root)
    }

    fn subscribe_chain_head_event(&self) -> Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)> {
        BlockChain::subscribe_chain_head_event(self)
    }
}

/// TxPoolConfig are the configuration parameters of the transaction pool.
#[derive(Clone, Debug)]
pub struct TxPoolConfig {
    /// Addresses that should be treated by default as local
    pub locals: Vec<Address>,
    /// Whether local transaction handling should be disabled
    pub no_locals: bool,
    /// Journal of local transactions to survive node restarts
    pub journal: String,
    /// Time interval to regenerate the local transaction journal
    pub rejournal: Duration,

    /// Minimum gas price to enforce for acceptance into the pool
    pub price_limit: u64,
    /// Minimum price bump percentage to replace an already existing transaction (nonce)
    pub price_bump: u64,

    /// Number of executable transaction slots guaranteed per account
    pub account_slots: u64,
    /// Maximum number of executable transaction slots for all accounts
    pub global_slots: u64,
    /// Maximum number of non-executable transaction slots permitted per account
    pub account_queue: u64,
    /// Maximum number of non-executable transaction slots for all accounts
    pub global_queue: u64,

    /// Maximum amount of time non-executable transaction are queued
    pub lifetime: Duration,
}

/// DefaultTxPoolConfig contains the default configurations for the transaction pool.
impl Default for TxPoolConfig {
    fn default() -> TxPoolConfig {
        TxPoolConfig {
            locals: Vec::new(),
            no_locals: false,
            journal: "transactions.rlp".to_string(),
            rejournal: Duration::from_secs(3600),

            price_limit: 1,
            price_bump: 10,

            account_slots: 16,
            global_slots: 4096,
            account_queue: 64,
            global_queue: 1024,

            lifetime: Duration::from_secs(3 * 3600),
        }
    }
}

impl TxPoolConfig {
    /// sanitize checks the provided user configurations and changes anything that's
    /// unreasonable or unworkable.
    pub fn sanitize(&self) -> TxPoolConfig {
        let mut conf = self.clone();
        let def = TxPoolConfig::default();
        if conf.rejournal < Duration::from_secs(1) {
            log::warn!("Sanitizing invalid txpool journal time provided={:?} updated={:?}", conf.rejournal, Duration::from_secs(1));
            conf.rejournal = Duration::from_secs(1);
        }
        if conf.price_limit < 1 {
            log::warn!("Sanitizing invalid txpool price limit provided={} updated={}", conf.price_limit, def.price_limit);
            conf.price_limit = def.price_limit;
        }
        if conf.price_bump < 1 {
            log::warn!("Sanitizing invalid txpool price bump provided={} updated={}", conf.price_bump, def.price_bump);
            conf.price_bump = def.price_bump;
        }
        if conf.account_slots < 1 {
            log::warn!("Sanitizing invalid txpool account slots provided={} updated={}", conf.account_slots, def.account_slots);
            conf.account_slots = def.account_slots;
        }
        if conf.global_slots < 1 {
            log::warn!("Sanitizing invalid txpool global slots provided={} updated={}", conf.global_slots, def.global_slots);
            conf.global_slots = def.global_slots;
        }
        if conf.account_queue < 1 {
            log::warn!("Sanitizing invalid txpool account queue provided={} updated={}", conf.account_queue, def.account_queue);
            conf.account_queue = def.account_queue;
        }
        if conf.global_queue < 1 {
            log::warn!("Sanitizing invalid txpool global queue provided={} updated={}", conf.global_queue, def.global_queue);
            conf.global_queue = def.global_queue;
        }
        if conf.lifetime < Duration::from_nanos(1) {
            log::warn!("Sanitizing invalid txpool lifetime provided={:?} updated={:?}", conf.lifetime, def.lifetime);
            conf.lifetime = def.lifetime;
        }
        conf
    }
}

/// The fields Go guards with `pool.mu`.
struct Inner {
    gas_price: U256,

    /// Fork indicator whether we are in the istanbul stage.
    istanbul: bool,
    /// Fork indicator whether we are using EIP-2718 type transactions.
    eip2718: bool,

    /// Current state in the blockchain head
    current_state: Option<StateCell>,
    /// Pending state tracking virtual nonces
    pending_nonces: Option<TxNoncer>,
    /// Current gas limit for transaction caps
    current_max_gas: u64,

    /// Set of local transaction to exempt from eviction rules
    locals: AccountSet,
    /// Journal of local transaction to back up to disk
    journal: Option<TxJournal>,

    /// All currently processable transactions
    pending: HashMap<Address, TxList>,
    /// Queued but non-processable transactions
    queue: HashMap<Address, TxList>,
    /// Last heartbeat from each known account
    beats: HashMap<Address, Instant>,
    /// All transactions sorted by price
    priced: TxPricedList,
}

struct ResetRequest {
    old_head: Option<Arc<Header>>,
    new_head: Option<Arc<Header>>,
}

struct ReorgState {
    reset: Option<ResetRequest>,
    dirty: Option<AccountSet>,
    queued_events: HashMap<Address, TxSortedMap>,
    launch_next: bool,
    /// Closed when the run that will handle the requests recorded so far has finished.
    next_done: Signal,
    /// Go `reorgShutdownCh`
    shutdown: bool,
}

/// TxPool contains all currently known transactions. Transactions enter the pool when they are
/// received from the network or submitted locally. They exit the pool when they are included
/// in the blockchain.
///
/// The pool separates processable transactions (which can be applied to the current state) and
/// future transactions. Transactions move between those two states over time as they are
/// received and processed.
pub struct TxPool {
    config: TxPoolConfig,
    chainconfig: Arc<ChainConfig>,
    chain: Arc<dyn TxPoolChain>,
    tx_feed: Feed<NewTxsEvent>,
    scope: Scope,
    signer: Arc<dyn Signer>,
    mu: Mutex<Inner>,
    /// All transactions to allow lookups
    all: Arc<TxLookup>,

    reorg: Mutex<ReorgState>,
    reorg_cv: Condvar,
    chain_head_sub: Mutex<Option<Subscription<ChainHeadEvent>>>,
    /// tracks loop, scheduleReorgLoop
    wg: Mutex<Vec<JoinHandle<()>>>,
}

impl TxPool {
    /// NewTxPool creates a new transaction pool to gather, sort and filter inbound
    /// transactions from the network.
    pub fn new(config: TxPoolConfig, chainconfig: Arc<ChainConfig>, chain: Arc<dyn TxPoolChain>) -> Arc<TxPool> {
        // Go registers its metrics at package initialisation
        let _ = crate::metrics::pool();
        // Sanitize the input to ensure no vulnerable gas prices are set
        let config = config.sanitize();

        // Create the transaction pool with its initial settings
        let signer: Arc<dyn Signer> = Arc::from(latest_signer(&chainconfig));
        let all = Arc::new(TxLookup::new());
        let mut locals = AccountSet::new(signer.clone());
        for addr in &config.locals {
            log::info!("Setting new local account address={:?}", addr);
            locals.add(*addr);
        }
        let inner = Inner {
            gas_price: U256::from(config.price_limit),
            istanbul: false,
            eip2718: false,
            current_state: None,
            pending_nonces: None,
            current_max_gas: 0,
            locals,
            journal: None,
            pending: HashMap::new(),
            queue: HashMap::new(),
            beats: HashMap::new(),
            priced: TxPricedList::new(all.clone()),
        };
        let pool = Arc::new(TxPool {
            config,
            chainconfig,
            chain,
            tx_feed: Feed::new(),
            scope: Scope::default(),
            signer,
            mu: Mutex::new(inner),
            all,
            reorg: Mutex::new(ReorgState { reset: None, dirty: None, queued_events: HashMap::new(), launch_next: false, next_done: Signal::new(), shutdown: false }),
            reorg_cv: Condvar::new(),
            chain_head_sub: Mutex::new(None),
            wg: Mutex::new(Vec::new()),
        });
        {
            let head = pool.chain.current_block().header();
            let mut g = pool.mu.lock().unwrap();
            pool.reset(&mut g, None, Some(Arc::new(head)));
        }

        // Start the reorg loop early so it can handle requests generated during journal loading.
        let p2 = pool.clone();
        pool.wg.lock().unwrap().push(std::thread::spawn(move || p2.schedule_reorg_loop()));

        // If local transactions and journaling is enabled, load from disk
        if !pool.config.no_locals && !pool.config.journal.is_empty() {
            let mut journal = TxJournal::new(&pool.config.journal);

            // (while loading, the pool has no journal: additions must not be written back)
            let p3 = pool.clone();
            if let Err(e) = journal.load(&mut |txs| p3.add_locals(txs)) {
                log::warn!("Failed to load transaction journal err={}", e);
            }
            let mut g = pool.mu.lock().unwrap();
            if let Err(e) = journal.rotate(&pool.local(&mut g)) {
                log::warn!("Failed to rotate transaction journal err={}", e);
            }
            g.journal = Some(journal);
        }

        // Subscribe events from blockchain and start the main event loop.
        if let Some((rx, sub)) = pool.chain.subscribe_chain_head_event() {
            *pool.chain_head_sub.lock().unwrap() = Some(sub);
            let p4 = pool.clone();
            pool.wg.lock().unwrap().push(std::thread::spawn(move || p4.run_loop(rx)));
        }

        pool
    }

    /// loop is the transaction pool's main event loop, waiting for and reacting to outside
    /// blockchain events as well as for various reporting and transaction eviction events.
    fn run_loop(&self, chain_head_ch: Receiver<ChainHeadEvent>) {
        let (mut prev_pending, mut prev_queued, mut prev_stales) = (0usize, 0usize, 0isize);
        // Start the stats reporting and transaction eviction tickers
        let now = Instant::now();
        let (mut next_report, mut next_evict, mut next_journal) = (now + STATS_REPORT_INTERVAL, now + eviction_interval(), now + self.config.rejournal);
        // Track the previous head headers for transaction reorgs
        let mut head = self.chain.current_block();

        loop {
            let deadline = next_report.min(next_evict).min(next_journal);
            let wait = deadline.saturating_duration_since(Instant::now());
            match chain_head_ch.recv_timeout(wait) {
                // Handle ChainHeadEvent
                Ok(ev) => {
                    self.request_reset(Some(Arc::new(head.header())), Some(Arc::new(ev.block.header())));
                    head = ev.block;
                    continue;
                }
                // System shutdown.
                Err(RecvTimeoutError::Disconnected) => {
                    let mut st = self.reorg.lock().unwrap();
                    st.shutdown = true;
                    self.reorg_cv.notify_all();
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            // Handle stats reporting ticks
            if now >= next_report {
                next_report = now + STATS_REPORT_INTERVAL;
                let (pending, queued, stales) = {
                    let g = self.mu.lock().unwrap();
                    let (p, q) = stats(&g);
                    (p, q, g.priced.stales)
                };
                if pending != prev_pending || queued != prev_queued || stales != prev_stales {
                    log::debug!("Transaction pool status report executable={} queued={} stales={}", pending, queued, stales);
                    prev_pending = pending;
                    prev_queued = queued;
                    prev_stales = stales;
                }
            }
            // Handle inactive account transaction eviction
            if now >= next_evict {
                next_evict = now + eviction_interval();
                let mut g = self.mu.lock().unwrap();
                let addrs: Vec<Address> = g.queue.keys().copied().collect();
                for addr in addrs {
                    // Skip local transactions from the eviction mechanism
                    if g.locals.contains(&addr) {
                        continue;
                    }
                    // Any non-locals old enough should be removed
                    let old = g.beats.get(&addr).map_or(true, |b| b.elapsed() > self.config.lifetime);
                    if old {
                        let list = match g.queue.get_mut(&addr) {
                            Some(l) => l.flatten(),
                            None => continue,
                        };
                        for tx in &list {
                            self.remove_tx(&mut g, &tx.hash(), true);
                        }
                        crate::metrics::pool().queued_eviction.mark(list.len() as i64);
                    }
                }
            }
            // Handle local transaction journal rotation
            if now >= next_journal {
                next_journal = now + self.config.rejournal;
                let mut g = self.mu.lock().unwrap();
                if g.journal.is_some() {
                    let local = self.local(&mut g);
                    if let Err(e) = g.journal.as_mut().unwrap().rotate(&local) {
                        log::warn!("Failed to rotate local tx journal err={}", e);
                    }
                }
            }
        }
    }

    /// Stop terminates the transaction pool.
    pub fn stop(&self) {
        // Unsubscribe all subscriptions registered from txpool
        self.scope.close();

        // Unsubscribe subscriptions registered from blockchain
        if let Some(sub) = self.chain_head_sub.lock().unwrap().take() {
            sub.unsubscribe();
        }
        // pool.wg.Wait()
        let handles: Vec<_> = self.wg.lock().unwrap().drain(..).collect();
        for h in handles {
            let _ = h.join();
        }
        // The reorg loop ends with the chain head loop; if there was none, shut it down here.
        {
            let mut st = self.reorg.lock().unwrap();
            st.shutdown = true;
            self.reorg_cv.notify_all();
        }
        if let Some(j) = self.mu.lock().unwrap().journal.as_mut() {
            let _ = j.close();
        }
        log::info!("Transaction pool stopped");
    }

    /// SubscribeNewTxsEvent registers a subscription of NewTxsEvent and starts sending event
    /// to the given channel.
    pub fn subscribe_new_txs_event(&self) -> Option<(Receiver<NewTxsEvent>, Subscription<NewTxsEvent>)> {
        self.scope.track(self.tx_feed.subscribe())
    }

    /// `SubscribeNewTxsEvent` with a callback that runs in the pool's reorg thread while the
    /// event is being sent (before `AddLocal` returns), so a poll issued right after a send sees
    /// the transaction without waiting for another thread to be scheduled.
    pub fn subscribe_new_txs_event_fn(&self, f: impl Fn(NewTxsEvent) + Send + Sync + 'static) -> Option<Subscription<NewTxsEvent>> {
        self.scope.track_sub(self.tx_feed.subscribe_fn(f))
    }

    /// GasPrice returns the current gas price enforced by the transaction pool.
    pub fn gas_price(&self) -> U256 {
        self.mu.lock().unwrap().gas_price
    }

    /// SetGasPrice updates the minimum price required by the transaction pool for a new
    /// transaction, and drops all transactions below this threshold.
    pub fn set_gas_price(&self, price: U256) {
        //Quorum
        if self.chainconfig.is_quorum && !self.chainconfig.is_gas_price_enabled(&self.chain.current_block().number()) {
            log::info!("Transaction pool price threshold not updated as gasPrice is not enabled");
            return;
        }
        //End-Quorum

        let mut g = self.mu.lock().unwrap();

        g.gas_price = price;
        for tx in g.priced.cap(&price) {
            self.remove_tx(&mut g, &tx.hash(), false);
        }
        log::info!("Transaction pool price threshold updated price={}", price);
    }

    /// Nonce returns the next nonce of an account, with all transactions executable by the
    /// pool already applied on top.
    pub fn nonce(&self, addr: &Address) -> u64 {
        let g = self.mu.lock().unwrap();
        g.pending_nonces.as_ref().expect("txpool state not initialised").get(addr)
    }

    /// Stats retrieves the current pool stats, namely the number of pending and the number of
    /// queued (non-executable) transactions.
    pub fn stats(&self) -> (usize, usize) {
        stats(&self.mu.lock().unwrap())
    }

    /// Content retrieves the data content of the transaction pool, returning all the pending
    /// as well as queued transactions, grouped by account and sorted by nonce.
    pub fn content(&self) -> (HashMap<Address, Vec<Tx>>, HashMap<Address, Vec<Tx>>) {
        let mut g = self.mu.lock().unwrap();

        let pending = g.pending.iter_mut().map(|(a, l)| (*a, l.flatten())).collect();
        let queued = g.queue.iter_mut().map(|(a, l)| (*a, l.flatten())).collect();
        (pending, queued)
    }

    /// Pending retrieves all currently processable transactions, grouped by origin account and
    /// sorted by nonce. The returned transaction set is a copy and can be freely modified by
    /// calling code.
    pub fn pending(&self) -> Result<HashMap<Address, Vec<Tx>>, Error> {
        let mut g = self.mu.lock().unwrap();

        Ok(g.pending.iter_mut().map(|(a, l)| (*a, l.flatten())).collect())
    }

    /// Locals retrieves the accounts currently considered local by the pool.
    pub fn locals(&self) -> Vec<Address> {
        self.mu.lock().unwrap().locals.flatten()
    }

    /// local retrieves all currently known local transactions, grouped by origin account and
    /// sorted by nonce. The returned transaction set is a copy and can be freely modified by
    /// calling code.
    fn local(&self, g: &mut Inner) -> HashMap<Address, Vec<Tx>> {
        let mut txs: HashMap<Address, Vec<Tx>> = HashMap::new();
        let addrs: Vec<Address> = g.locals.accounts.iter().copied().collect();
        for addr in addrs {
            if let Some(pending) = g.pending.get_mut(&addr) {
                txs.entry(addr).or_default().extend(pending.flatten());
            }
            if let Some(queued) = g.queue.get_mut(&addr) {
                txs.entry(addr).or_default().extend(queued.flatten());
            }
        }
        txs
    }

    /// validateTx checks whether a transaction is valid according to the consensus rules and
    /// adheres to some heuristic limits of the local node (price and size).
    fn validate_tx(&self, g: &Inner, tx: &Arc<quorum_types::Transaction>, local: bool) -> Result<(), Error> {
        let mut local = local;
        // Accept only legacy transactions until EIP-2718/2930 activates.
        if !g.eip2718 && tx.tx_type() != LEGACY_TX_TYPE {
            return Err(Error::TxTypeNotSupported);
        }

        // Quorum
        let size_limit = self.chainconfig.get_transaction_size_limit(&self.chain.current_block().number());

        // Reject transactions over defined size to prevent DOS attacks
        if tx.size() as f64 > (size_limit.wrapping_mul(1024)) as f64 {
            return Err(Error::OversizedData);
        }
        // End Quorum

        // Transactions can't be negative. This may never happen using RLP decoded transactions
        // but may occur if you create a transaction using the RPC. (U256 values are never
        // negative.)

        // Ensure the transaction doesn't exceed the current block limit gas.
        if g.current_max_gas < tx.gas() {
            return Err(Error::GasLimit);
        }
        // Make sure the transaction is signed properly.
        let from = match sender(&*self.signer, tx) {
            Ok(f) => f,
            Err(_) => return Err(Error::InvalidSender),
        };
        if self.chainconfig.is_quorum {
            // Quorum
            if tx.is_privacy_marker() {
                if let Ok(Some((inner_tx, _, _))) = quorum_private::fetch_private_transaction(tx.data()) {
                    self.validate_tx(g, &Arc::new(inner_tx), local)?;
                }
            }

            // Quorum
            // Reject transaction if gas price is disabled, but gas price is specified
            if !self.chainconfig.is_gas_price_enabled(&self.chain.current_block().number()) && tx.gas_price_int_cmp(&U256::ZERO) != Ordering::Equal {
                return Err(Error::InvalidGasPrice);
            }
            // Ether value is not currently supported on private transactions
            if tx.is_private() && (tx.data().is_empty() || tx.value() != U256::ZERO) {
                return Err(Error::EtherValueUnsupported);
            }
            // Quorum - check if the sender account is authorized to perform the transaction
            if let Err(e) = crate::permission::check_account_permission(&tx.from(), tx.to().as_ref(), &tx.value(), tx.data(), tx.gas(), &tx.gas_price()) {
                return Err(Error::Other(e));
            }
        }
        if !self.chainconfig.is_quorum || self.chainconfig.is_gas_price_enabled(&self.chain.current_block().number()) {
            // Drop non-local transactions under our own minimal accepted gas price
            local = local || g.locals.contains(&from);
            if !local && tx.gas_price_int_cmp(&g.gas_price) == Ordering::Less {
                return Err(Error::Underpriced);
            }
        }
        let state = g.current_state.as_ref().expect("txpool state not initialised").get();
        // Ensure the transaction adheres to nonce ordering
        if state.get_nonce(&from) > tx.nonce() {
            return Err(Error::NonceTooLow);
        }
        // Transactor should have enough funds to cover the costs
        // cost == V + GP * GL
        if state.get_balance(&from) < tx.cost() {
            return Err(Error::InsufficientFunds);
        }
        // Ensure the transaction has more gas than the basic tx fee.
        let intr_gas = intrinsic_gas(tx.data(), &tx.access_list(), tx.to().is_none(), true, g.istanbul)?;
        if tx.gas() < intr_gas {
            return Err(Error::IntrinsicGas);
        }
        Ok(())
    }

    /// add validates a transaction and inserts it into the non-executable queue for later
    /// pending promotion and execution. If the transaction is a replacement for an already
    /// pending or queued one, it overwrites the previous transaction if its price is higher.
    ///
    /// If a newly added transaction is marked as local, its sending account will be
    /// whitelisted, preventing any associated transaction from being dropped out of the pool
    /// due to pricing constraints.
    fn add(&self, g: &mut Inner, tx: &Tx, local: bool) -> Result<bool, Error> {
        // If the transaction is already known, discard it
        let hash = tx.hash();
        if self.all.get(&hash).is_some() {
            log::trace!("Discarding already known transaction hash={:?}", hash);
            crate::metrics::pool().known_tx.mark(1);
            return Err(Error::AlreadyKnown);
        }
        // Make the local flag. If it's from local source or it's from the network but the
        // sender is marked as local previously, treat it as the local transaction.
        let is_local = local || g.locals.contains_tx(tx);

        // If the transaction fails basic validation, discard it
        if let Err(e) = self.validate_tx(g, tx, is_local) {
            log::trace!("Discarding invalid transaction hash={:?} err={}", hash, e);
            crate::metrics::pool().invalid_tx.mark(1);
            return Err(e);
        }
        // If the transaction pool is full, discard underpriced transactions
        if (self.all.count() + num_slots(tx)) as u64 > self.config.global_slots + self.config.global_queue {
            // If the new transaction is underpriced, don't accept it
            if (!self.chainconfig.is_quorum || self.chainconfig.is_gas_price_enabled(&self.chain.current_block().number())) && !is_local && g.priced.underpriced(tx) {
                log::trace!("Discarding underpriced transaction hash={:?} price={}", hash, tx.gas_price());
                crate::metrics::pool().underpriced_tx.mark(1);
                return Err(Error::Underpriced);
            }
            // New transaction is better than our worse ones, make room for it. If it's a local
            // transaction, forcibly discard all available transactions. Otherwise if we can't
            // make enough room for new one, abort the operation.
            let (drop, success) = g
                .priced
                .discard(self.all.slots() as isize - (self.config.global_slots + self.config.global_queue) as isize + num_slots(tx) as isize, is_local);

            // Special case, we still can't make the room for the new remote one.
            if !is_local && !success {
                log::trace!("Discarding overflown transaction hash={:?}", hash);
                crate::metrics::pool().overflowed_tx.mark(1);
                return Err(Error::TxPoolOverflow);
            }
            // Kick out the underpriced remote transactions.
            for tx in drop {
                log::trace!("Discarding freshly underpriced transaction hash={:?} price={}", tx.hash(), tx.gas_price());
                crate::metrics::pool().underpriced_tx.mark(1);
                self.remove_tx(g, &tx.hash(), false);
            }
        }
        // Try to replace an existing transaction in the pending pool
        let from = sender(&*self.signer, tx).unwrap_or_default(); // already validated
        if g.pending.get(&from).map_or(false, |l| l.overlaps(tx)) {
            // Nonce already pending, check if required price bump is met
            let (inserted, old) = g.pending.get_mut(&from).unwrap().add(tx.clone(), self.config.price_bump);
            if !inserted {
                crate::metrics::pool().pending_discard.mark(1);
                return Err(Error::ReplaceUnderpriced);
            }
            // New transaction is better, replace old one
            if let Some(old) = &old {
                self.all.remove(&old.hash());
                g.priced.removed(1);
                crate::metrics::pool().pending_replace.mark(1);
            }
            self.all.add(tx.clone(), is_local);
            g.priced.put(tx.clone(), is_local);
            self.journal_tx(g, &from, tx);
            self.queue_tx_event(tx);
            log::trace!("Pooled new executable transaction hash={:?} from={:?} to={:?}", hash, from, tx.to());

            // Successful promotion, bump the heartbeat
            g.beats.insert(from, Instant::now());
            return Ok(old.is_some());
        }
        // New transaction isn't replacing a pending one, push into queue
        let replaced = self.enqueue_tx(g, &hash, tx, is_local, true)?;
        // Mark local addresses and journal local transactions
        if local && !g.locals.contains(&from) {
            log::info!("Setting new local account address={:?}", from);
            g.locals.add(from);
            let migrated = self.all.remote_to_locals(&g.locals);
            g.priced.removed(migrated); // Migrate the remotes if it's marked as local first time.
        }
        self.journal_tx(g, &from, tx);

        log::trace!("Pooled new future transaction hash={:?} from={:?} to={:?}", hash, from, tx.to());
        Ok(replaced)
    }

    /// enqueueTx inserts a new transaction into the non-executable transaction queue.
    ///
    /// Note, this method assumes the pool lock is held!
    fn enqueue_tx(&self, g: &mut Inner, hash: &Hash, tx: &Tx, local: bool, add_all: bool) -> Result<bool, Error> {
        // Try to insert the transaction into the future queue
        let from = sender(&*self.signer, tx).unwrap_or_default(); // already validated
        let list = g.queue.entry(from).or_insert_with(|| TxList::new(false));
        let (inserted, old) = list.add(tx.clone(), self.config.price_bump);
        if !inserted {
            // An older transaction was better, discard this
            crate::metrics::pool().queued_discard.mark(1);
            return Err(Error::ReplaceUnderpriced);
        }
        // Discard any previous transaction and mark this
        if let Some(old) = &old {
            self.all.remove(&old.hash());
            g.priced.removed(1);
            crate::metrics::pool().queued_replace.mark(1);
        }
        // If the transaction isn't in lookup set but it's expected to be there, show the error
        // log.
        if self.all.get(hash).is_none() && !add_all {
            log::error!("Missing transaction in lookup set, please report the issue hash={:?}", hash);
        }
        if add_all {
            self.all.add(tx.clone(), local);
            g.priced.put(tx.clone(), local);
        }
        // If we never record the heartbeat, do it right now.
        g.beats.entry(from).or_insert_with(Instant::now);
        Ok(old.is_some())
    }

    /// journalTx adds the specified transaction to the local disk journal if it is deemed to
    /// have been sent from a local account.
    fn journal_tx(&self, g: &mut Inner, from: &Address, tx: &Tx) {
        // Only journal if it's enabled and the transaction is local
        if g.journal.is_none() || !g.locals.contains(from) {
            return;
        }
        if let Err(e) = g.journal.as_mut().unwrap().insert(tx) {
            log::warn!("Failed to journal local transaction err={}", e);
        }
    }

    /// promoteTx adds a transaction to the pending (processable) list of transactions and
    /// returns whether it was inserted or an older was better.
    ///
    /// Note, this method assumes the pool lock is held!
    fn promote_tx(&self, g: &mut Inner, addr: &Address, hash: &Hash, tx: &Tx) -> bool {
        // Try to insert the transaction into the pending queue
        let list = g.pending.entry(*addr).or_insert_with(|| TxList::new(true));

        let (inserted, old) = list.add(tx.clone(), self.config.price_bump);
        if !inserted {
            // An older transaction was better, discard this
            self.all.remove(hash);
            g.priced.removed(1);
            crate::metrics::pool().pending_discard.mark(1);
            return false;
        }
        // Otherwise discard any previous transaction and mark this
        if let Some(old) = &old {
            self.all.remove(&old.hash());
            g.priced.removed(1);
            crate::metrics::pool().pending_replace.mark(1);
        }
        // Set the potentially new pending nonce and notify any subsystems of the new tx
        g.pending_nonces.as_ref().expect("txpool state not initialised").set(addr, tx.nonce().wrapping_add(1));

        // Successful promotion, bump the heartbeat
        g.beats.insert(*addr, Instant::now());
        true
    }

    /// AddLocals enqueues a batch of transactions into the pool if they are valid, marking the
    /// senders as a local ones, ensuring they go around the local pricing constraints.
    ///
    /// This method is used to add transactions from the RPC API and performs synchronous pool
    /// reorganization and event propagation.
    pub fn add_locals(&self, txs: Vec<Tx>) -> Vec<Result<(), Error>> {
        self.add_txs(txs, !self.config.no_locals, true)
    }

    /// AddLocal enqueues a single local transaction into the pool if it is valid. This is a
    /// convenience wrapper aroundd AddLocals.
    pub fn add_local(&self, tx: Tx) -> Result<(), Error> {
        self.add_locals(vec![tx]).remove(0)
    }

    /// AddRemotes enqueues a batch of transactions into the pool if they are valid. If the
    /// senders are not among the locally tracked ones, full pricing constraints will apply.
    ///
    /// This method is used to add transactions from the p2p network and does not wait for pool
    /// reorganization and internal event propagation.
    pub fn add_remotes(&self, txs: Vec<Tx>) -> Vec<Result<(), Error>> {
        self.add_txs(txs, false, false)
    }

    /// This is like AddRemotes, but waits for pool reorganization. Tests use this method.
    pub fn add_remotes_sync(&self, txs: Vec<Tx>) -> Vec<Result<(), Error>> {
        self.add_txs(txs, false, true)
    }

    /// This is like AddRemotes with a single transaction, but waits for pool reorganization.
    /// Tests use this method.
    pub fn add_remote_sync(&self, tx: Tx) -> Result<(), Error> {
        self.add_remotes_sync(vec![tx]).remove(0)
    }

    /// AddRemote enqueues a single transaction into the pool if it is valid. This is a
    /// convenience wrapper around AddRemotes.
    ///
    /// Deprecated: use AddRemotes
    pub fn add_remote(&self, tx: Tx) -> Result<(), Error> {
        self.add_remotes(vec![tx]).remove(0)
    }

    /// addTxs attempts to queue a batch of transactions if they are valid.
    fn add_txs(&self, txs: Vec<Tx>, local: bool, sync: bool) -> Vec<Result<(), Error>> {
        // Filter out known ones without obtaining the pool lock or recovering signatures
        let mut errs: Vec<Option<Error>> = vec![None; txs.len()];
        let mut news: Vec<Tx> = Vec::with_capacity(txs.len());
        for (i, tx) in txs.iter().enumerate() {
            // If the transaction is known, pre-set the error slot
            if self.all.get(&tx.hash()).is_some() {
                errs[i] = Some(Error::AlreadyKnown);
                crate::metrics::pool().known_tx.mark(1);
                continue;
            }
            // Exclude transactions with invalid signatures as soon as possible and cache
            // senders in transactions before obtaining lock
            if sender(&*self.signer, tx).is_err() {
                errs[i] = Some(Error::InvalidSender);
                crate::metrics::pool().invalid_tx.mark(1);
                continue;
            }
            // Accumulate all unknown transactions for deeper processing
            news.push(tx.clone());
        }
        if news.is_empty() {
            return errs.into_iter().map(|e| e.map_or(Ok(()), Err)).collect();
        }

        // Process all the new transaction and merge any errors into the original slice
        let (new_errs, dirty_addrs) = {
            let mut g = self.mu.lock().unwrap();
            self.add_txs_locked(&mut g, &news, local)
        };

        let mut nil_slot = 0;
        for err in new_errs {
            while errs[nil_slot].is_some() {
                nil_slot += 1;
            }
            errs[nil_slot] = err;
            nil_slot += 1;
        }
        // Reorg the pool internals if needed and return
        let done = self.request_promote_executables(dirty_addrs);
        if sync {
            done.wait();
        }
        errs.into_iter().map(|e| e.map_or(Ok(()), Err)).collect()
    }

    /// addTxsLocked attempts to queue a batch of transactions if they are valid. The
    /// transaction pool lock must be held.
    fn add_txs_locked(&self, g: &mut Inner, txs: &[Tx], local: bool) -> (Vec<Option<Error>>, AccountSet) {
        let mut dirty = AccountSet::new(self.signer.clone());
        let mut errs = Vec::with_capacity(txs.len());
        for tx in txs {
            match self.add(g, tx, local) {
                Ok(replaced) => {
                    errs.push(None);
                    if !replaced {
                        dirty.add_tx(tx);
                    }
                }
                Err(e) => errs.push(Some(e)),
            }
        }
        crate::metrics::pool().valid_tx.mark(dirty.accounts.len() as i64);
        (errs, dirty)
    }

    /// Status returns the status (unknown/pending/queued) of a batch of transactions
    /// identified by their hashes.
    pub fn status(&self, hashes: &[Hash]) -> Vec<TxStatus> {
        let mut status = vec![TxStatus::Unknown; hashes.len()];
        for (i, hash) in hashes.iter().enumerate() {
            let tx = match self.get(hash) {
                Some(tx) => tx,
                None => continue,
            };
            let from = sender(&*self.signer, &tx).unwrap_or_default(); // already validated
            let g = self.mu.lock().unwrap();
            if g.pending.get(&from).map_or(false, |l| l.txs.items.contains_key(&tx.nonce())) {
                status[i] = TxStatus::Pending;
            } else if g.queue.get(&from).map_or(false, |l| l.txs.items.contains_key(&tx.nonce())) {
                status[i] = TxStatus::Queued;
            }
            // implicit else: the tx may have been included into a block between checking
            // pool.Get and obtaining the lock. In that case, TxStatusUnknown is correct
        }
        status
    }

    /// Get returns a transaction if it is contained in the pool and nil otherwise.
    pub fn get(&self, hash: &Hash) -> Option<Tx> {
        self.all.get(hash)
    }

    /// Has returns an indicator whether txpool has a transaction cached with the given hash.
    pub fn has(&self, hash: &Hash) -> bool {
        self.all.get(hash).is_some()
    }

    /// removeTx removes a single transaction from the queue, moving all subsequent
    /// transactions back to the future queue.
    fn remove_tx(&self, g: &mut Inner, hash: &Hash, outofbound: bool) {
        // Fetch the transaction we wish to delete
        let tx = match self.all.get(hash) {
            Some(tx) => tx,
            None => return,
        };
        let addr = sender(&*self.signer, &tx).unwrap_or_default(); // already validated during insertion

        // Remove it from the list of known transactions
        self.all.remove(hash);
        if outofbound {
            g.priced.removed(1);
        }
        // Remove the transaction from the pending lists and reset the account nonce
        if let Some(pending) = g.pending.get_mut(&addr) {
            let (removed, invalids) = pending.remove(&tx);
            if removed {
                // If no more pending transactions are left, remove the list
                if pending.empty() {
                    g.pending.remove(&addr);
                }
                // Postpone any invalidated transactions
                for tx in &invalids {
                    // Internal shuffle shouldn't touch the lookup set.
                    let _ = self.enqueue_tx(g, &tx.hash(), tx, false, false);
                }
                // Update the account nonce if needed
                g.pending_nonces.as_ref().expect("txpool state not initialised").set_if_lower(&addr, tx.nonce());
                return;
            }
        }
        // Transaction is in the future queue
        if let Some(future) = g.queue.get_mut(&addr) {
            future.remove(&tx);
            if future.empty() {
                g.queue.remove(&addr);
                g.beats.remove(&addr);
            }
        }
    }

    /// requestReset requests a pool reset to the new head block. The returned signal is closed
    /// when the reset has occurred.
    fn request_reset(&self, old_head: Option<Arc<Header>>, new_head: Option<Arc<Header>>) -> Signal {
        let mut st = self.reorg.lock().unwrap();
        if st.shutdown {
            return closed_signal();
        }
        // Reset request: update head if request is already pending.
        match &mut st.reset {
            None => st.reset = Some(ResetRequest { old_head, new_head }),
            Some(r) => r.new_head = new_head,
        }
        st.launch_next = true;
        self.reorg_cv.notify_all();
        st.next_done.clone()
    }

    /// requestPromoteExecutables requests transaction promotion checks for the given
    /// addresses. The returned signal is closed when the promotion checks have occurred.
    fn request_promote_executables(&self, set: AccountSet) -> Signal {
        let mut st = self.reorg.lock().unwrap();
        if st.shutdown {
            return closed_signal();
        }
        // Promote request: update address set if request is already pending.
        match &mut st.dirty {
            None => st.dirty = Some(set),
            Some(d) => d.merge(&set),
        }
        st.launch_next = true;
        self.reorg_cv.notify_all();
        st.next_done.clone()
    }

    /// queueTxEvent enqueues a transaction event to be sent in the next reorg run.
    fn queue_tx_event(&self, tx: &Tx) {
        let mut st = self.reorg.lock().unwrap();
        if st.shutdown {
            return;
        }
        // Queue up the event, but don't schedule a reorg. It's up to the caller to request one
        // later if they want the events sent.
        let addr = sender(&*self.signer, tx).unwrap_or_default();
        st.queued_events.entry(addr).or_insert_with(TxSortedMap::new).put(tx.clone());
    }

    /// scheduleReorgLoop schedules runs of reset and promoteExecutables. Code above should not
    /// call those methods directly, but request them being run using requestReset and
    /// requestPromoteExecutables instead.
    fn schedule_reorg_loop(&self) {
        loop {
            // Launch next background reorg if needed
            let (done, reset, dirty, events) = {
                let mut st = self.reorg.lock().unwrap();
                while !st.shutdown && !st.launch_next {
                    st = self.reorg_cv.wait(st).unwrap();
                }
                if st.shutdown {
                    st.next_done.close();
                    return;
                }
                // Prepare everything for the next round of reorg
                let done = std::mem::replace(&mut st.next_done, Signal::new());
                st.launch_next = false;
                (done, st.reset.take(), st.dirty.take(), std::mem::take(&mut st.queued_events))
            };
            // Run the reorg and announcements
            self.run_reorg(reset, dirty, events);
            done.close();
        }
    }

    /// runReorg runs reset and promoteExecutables on behalf of scheduleReorgLoop.
    fn run_reorg(&self, reset: Option<ResetRequest>, dirty_accounts: Option<AccountSet>, mut events: HashMap<Address, TxSortedMap>) {
        let mut promote_addrs: Vec<Address> = Vec::new();
        if let (Some(d), None) = (&dirty_accounts, &reset) {
            // Only dirty accounts need to be promoted, unless we're resetting. For resets, all
            // addresses in the tx queue will be promoted and the flatten operation can be
            // avoided.
            promote_addrs = d.flatten();
        }
        let promoted = {
            let mut g = self.mu.lock().unwrap();
            if let Some(r) = &reset {
                // Reset from the old head to the new, rescheduling any reorged transactions
                self.reset(&mut g, r.old_head.clone(), r.new_head.clone());

                // Nonces were reset, discard any events that became stale
                let addrs: Vec<Address> = events.keys().copied().collect();
                for addr in addrs {
                    let nonce = g.pending_nonces.as_ref().expect("txpool state not initialised").get(&addr);
                    let set = events.get_mut(&addr).unwrap();
                    set.forward(nonce);
                    if set.len() == 0 {
                        events.remove(&addr);
                    }
                }
                // Reset needs promote for all addresses
                promote_addrs = g.queue.keys().copied().collect();
            }
            // Check for pending transactions for every account that sent new ones
            let promoted = self.promote_executables(&mut g, &promote_addrs);

            // If a new block appeared, validate the pool of pending transactions. This will
            // remove any transaction that has been included in the block or was invalidated
            // because of another transaction (e.g. higher gas price).
            if reset.is_some() {
                self.demote_unexecutables(&mut g);
            }
            // Ensure pool.queue and pool.pending sizes stay within the configured limits.
            self.truncate_pending(&mut g);
            self.truncate_queue(&mut g);

            // Update all accounts to the latest known pending nonce
            let nonces: Vec<(Address, u64)> = g.pending.iter_mut().map(|(a, l)| (*a, l.last_element().nonce())).collect();
            for (addr, nonce) in nonces {
                g.pending_nonces.as_ref().expect("txpool state not initialised").set(&addr, nonce.wrapping_add(1));
            }
            promoted
        };

        // Notify subsystems for newly added transactions
        for tx in promoted {
            let addr = sender(&*self.signer, &tx).unwrap_or_default();
            events.entry(addr).or_insert_with(TxSortedMap::new).put(tx);
        }
        if !events.is_empty() {
            let mut txs: Vec<Tx> = Vec::new();
            for set in events.values_mut() {
                txs.extend(set.flatten());
            }
            self.tx_feed.send(NewTxsEvent { txs });
        }
    }

    /// reset retrieves the current state of the blockchain and ensures the content of the
    /// transaction pool is valid with regard to the chain state.
    fn reset(&self, g: &mut Inner, old_head: Option<Arc<Header>>, new_head: Option<Arc<Header>>) {
        // If we're reorging an old state, reinject all dropped transactions
        let mut reinject: Vec<Tx> = Vec::new();

        if let (Some(old_head), Some(nh)) = (&old_head, &new_head) {
            if old_head.hash() != nh.parent_hash {
                // If the reorg is too deep, avoid doing it (will happen during fast sync)
                let old_num = old_head.number.as_limbs()[0];
                let new_num = nh.number.as_limbs()[0];

                let depth = (old_num as f64 - new_num as f64).abs() as u64;
                if depth > 64 {
                    log::debug!("Skipping deep transaction reorg depth={}", depth);
                } else {
                    // Reorg seems shallow enough to pull in all transactions into memory
                    let mut discarded: Vec<Tx> = Vec::new();
                    let mut included: Vec<Tx> = Vec::new();
                    let mut rem = self.chain.get_block(&old_head.hash(), old_head.number.as_limbs()[0]);
                    let mut add = self.chain.get_block(&nh.hash(), nh.number.as_limbs()[0]);
                    if rem.is_none() {
                        // This can happen if a setHead is performed, where we simply discard
                        // the old head from the chain. If that is the case, we don't have the
                        // lost transactions any more, and there's nothing to add
                        if new_num >= old_num {
                            // If we reorged to a same or higher number, then it's not a case of setHead
                            log::warn!(
                                "Transaction pool reset with missing oldhead old={:?} oldnum={} new={:?} newnum={}",
                                old_head.hash(),
                                old_num,
                                nh.hash(),
                                new_num
                            );
                            return;
                        }
                        // If the reorg ended up on a lower number, it's indicative of setHead being the cause
                        log::debug!(
                            "Skipping transaction reset caused by setHead old={:?} oldnum={} new={:?} newnum={}",
                            old_head.hash(),
                            old_num,
                            nh.hash(),
                            new_num
                        );
                        // We still need to update the current state s.th. the lost transactions can be readded by the user
                    } else {
                        let (mut r, mut a) = (rem.take().unwrap(), match add.take() {
                            Some(a) => a,
                            None => {
                                log::error!("Unrooted new chain seen by tx pool block={} hash={:?}", nh.number, nh.hash());
                                return;
                            }
                        });
                        let unrooted_old = || log::error!("Unrooted old chain seen by tx pool block={} hash={:?}", old_head.number, old_head.hash());
                        let unrooted_new = || log::error!("Unrooted new chain seen by tx pool block={} hash={:?}", nh.number, nh.hash());
                        while r.number_u64() > a.number_u64() {
                            discarded.extend(r.transactions().iter().cloned());
                            r = match self.chain.get_block(&r.parent_hash(), r.number_u64() - 1) {
                                Some(b) => b,
                                None => {
                                    unrooted_old();
                                    return;
                                }
                            };
                        }
                        while a.number_u64() > r.number_u64() {
                            included.extend(a.transactions().iter().cloned());
                            a = match self.chain.get_block(&a.parent_hash(), a.number_u64() - 1) {
                                Some(b) => b,
                                None => {
                                    unrooted_new();
                                    return;
                                }
                            };
                        }
                        while r.hash() != a.hash() {
                            discarded.extend(r.transactions().iter().cloned());
                            r = match self.chain.get_block(&r.parent_hash(), r.number_u64() - 1) {
                                Some(b) => b,
                                None => {
                                    unrooted_old();
                                    return;
                                }
                            };
                            included.extend(a.transactions().iter().cloned());
                            a = match self.chain.get_block(&a.parent_hash(), a.number_u64() - 1) {
                                Some(b) => b,
                                None => {
                                    unrooted_new();
                                    return;
                                }
                            };
                        }
                        reinject = tx_difference(&discarded, &included);
                    }
                }
            }
        }
        // Initialize the internal state to the current head
        let new_head = match new_head {
            Some(h) => h,
            None => Arc::new(self.chain.current_block().header()), // Special case during testing
        };
        let statedb = match self.chain.state_at(&new_head.root) {
            Ok((s, repo)) => {
                drop(repo);
                s
            }
            Err(e) => {
                log::error!("Failed to reset txpool state err={}", e);
                return;
            }
        };
        g.current_state = Some(StateCell::new(&statedb));
        g.pending_nonces = Some(TxNoncer::new(&statedb));
        g.current_max_gas = new_head.gas_limit;

        // Inject any transactions discarded due to reorgs
        log::debug!("Reinjecting stale transactions count={}", reinject.len());
        crate::tx_cacher::recover(latest_signer(&self.chainconfig), reinject.clone());
        self.add_txs_locked(g, &reinject, false);

        // Update all fork indicator by next pending block number.
        let next = new_head.number.wrapping_add(U256::from(1u64));
        g.istanbul = self.chainconfig.is_istanbul(&next);
        g.eip2718 = self.chainconfig.is_berlin(&next);
    }

    /// promoteExecutables moves transactions that have become processable from the future
    /// queue to the set of pending transactions. During this process, all invalidated
    /// transactions (low nonce, low balance) are deleted.
    fn promote_executables(&self, g: &mut Inner, accounts: &[Address]) -> Vec<Tx> {
        let is_quorum = self.chainconfig.is_quorum;
        // Init delayed since tx pool could have been started before any state sync
        if is_quorum && g.pending_nonces.is_none() {
            self.reset(g, None, None);
        }
        // Track the promoted transactions to broadcast them at once
        let mut promoted: Vec<Tx> = Vec::new();

        // Iterate over all accounts and promote any executable transactions
        for addr in accounts {
            if !g.queue.contains_key(addr) {
                continue; // Just in case someone calls with a non existing account
            }
            let (state_nonce, state_balance) = {
                let st = g.current_state.as_ref().expect("txpool state not initialised").get();
                (st.get_nonce(addr), st.get_balance(addr))
            };
            // Drop all transactions that are deemed too old (low nonce)
            let forwards = g.queue.get_mut(addr).unwrap().forward(state_nonce);
            for tx in &forwards {
                self.all.remove(&tx.hash());
            }
            log::trace!("Removed old queued transactions count={}", forwards.len());
            let mut drops: Vec<Tx> = Vec::new();
            if !is_quorum || self.chainconfig.is_gas_price_enabled(&self.chain.current_block().number()) {
                // Drop all transactions that are too costly (low balance or out of gas)
                drops = g.queue.get_mut(addr).unwrap().filter(&state_balance, g.current_max_gas).0;
                for tx in &drops {
                    self.all.remove(&tx.hash());
                }
                log::trace!("Removed unpayable queued transactions count={}", drops.len());
                crate::metrics::pool().queued_nofunds.mark(drops.len() as i64);
            }

            // Gather all executable transactions and promote them
            let pending_nonce = g.pending_nonces.as_ref().expect("txpool state not initialised").get(addr);
            let readies = g.queue.get_mut(addr).unwrap().ready(pending_nonce);
            for tx in &readies {
                let hash = tx.hash();
                log::trace!("Promoting queued transaction hash={:?}", hash);
                if self.promote_tx(g, addr, &hash, tx) {
                    promoted.push(tx.clone());
                }
            }
            log::trace!("Promoted queued transactions count={}", promoted.len());

            // Drop all transactions over the allowed limit
            let mut caps: Vec<Tx> = Vec::new();
            if !g.locals.contains(addr) {
                caps = g.queue.get_mut(addr).unwrap().cap(self.config.account_queue as usize);
                for tx in &caps {
                    let hash = tx.hash();
                    self.all.remove(&hash);
                    log::trace!("Removed cap-exceeding queued transaction hash={:?}", hash);
                }
                crate::metrics::pool().queued_rate_limit.mark(caps.len() as i64);
            }
            // Mark all the items dropped as removed
            g.priced.removed(forwards.len() + drops.len() + caps.len());
            // Delete the entire queue entry if it became empty.
            if g.queue.get(addr).unwrap().empty() {
                g.queue.remove(addr);
                g.beats.remove(addr);
            }
        }
        promoted
    }

    /// truncatePending removes transactions from the pending queue if the pool is above the
    /// pending limit. The algorithm tries to reduce transaction counts by an approximately
    /// equal number for all for accounts with many pending transactions.
    fn truncate_pending(&self, g: &mut Inner) {
        let mut pending: u64 = g.pending.values().map(|l| l.len() as u64).sum();
        if pending <= self.config.global_slots {
            return;
        }

        let pending_before_cap = pending;
        // Assemble a spam order to penalize large transactors first
        let mut spammers: Prque<Address> = Prque::new(None);
        for (addr, list) in &g.pending {
            // Only evict transactions from high rollers
            if !g.locals.contains(addr) && list.len() as u64 > self.config.account_slots {
                spammers.push(*addr, list.len() as i64);
            }
        }
        // Gradually drop transactions from offenders
        let mut offenders: Vec<Address> = Vec::new();
        while pending > self.config.global_slots && !spammers.is_empty() {
            // Retrieve the next offender if not local address
            let (offender, _) = spammers.pop();
            offenders.push(offender);

            // Equalize balances until all the same or below threshold
            if offenders.len() > 1 {
                // Calculate the equalization threshold for all current offenders
                let threshold = g.pending[&offender].len();

                // Iteratively reduce all offenders until below limit or threshold reached
                while pending > self.config.global_slots && g.pending[&offenders[offenders.len() - 2]].len() > threshold {
                    for i in 0..offenders.len() - 1 {
                        self.cap_one_pending(g, &offenders[i]);
                        pending -= 1;
                    }
                }
            }
        }

        // If still above threshold, reduce to limit or min allowance
        if pending > self.config.global_slots && !offenders.is_empty() {
            while pending > self.config.global_slots && g.pending[&offenders[offenders.len() - 1]].len() as u64 > self.config.account_slots {
                for addr in &offenders {
                    self.cap_one_pending(g, addr);
                    pending -= 1;
                }
            }
        }
        crate::metrics::pool().pending_rate_limit.mark(pending_before_cap as i64 - pending as i64);
    }

    /// `list.Cap(list.Len() - 1)` of the truncatePending loops, with the lookup and nonce
    /// bookkeeping of the dropped transactions.
    fn cap_one_pending(&self, g: &mut Inner, addr: &Address) {
        let list = g.pending.get_mut(addr).unwrap();
        let len = list.len();
        let caps = list.cap(len.wrapping_sub(1));
        for tx in &caps {
            // Drop the transaction from the global pools too
            let hash = tx.hash();
            self.all.remove(&hash);

            // Update the account nonce to the dropped transaction
            g.pending_nonces.as_ref().expect("txpool state not initialised").set_if_lower(addr, tx.nonce());
            log::trace!("Removed fairness-exceeding pending transaction hash={:?}", hash);
        }
        g.priced.removed(caps.len());
    }

    /// truncateQueue drops the oldes transactions in the queue if the pool is above the global
    /// queue limit.
    fn truncate_queue(&self, g: &mut Inner) {
        let queued: u64 = g.queue.values().map(|l| l.len() as u64).sum();
        if queued <= self.config.global_queue {
            return;
        }

        // Sort all accounts with queued transactions by heartbeat
        let mut addresses: Vec<(Address, Instant)> = Vec::with_capacity(g.queue.len());
        for addr in g.queue.keys() {
            if !g.locals.contains(addr) {
                // don't drop locals
                addresses.push((*addr, *g.beats.get(addr).expect("queued account without heartbeat")));
            }
        }
        addresses.sort_by(|a, b| a.1.cmp(&b.1));

        // Drop transactions until the total is below the limit or only locals remain
        let mut drop = queued - self.config.global_queue;
        while drop > 0 && !addresses.is_empty() {
            let (addr, _) = addresses.pop().unwrap();
            let list = g.queue.get_mut(&addr).unwrap();

            // Drop all transactions if they are less than the overflow
            let size = list.len() as u64;
            if size <= drop {
                for tx in list.flatten() {
                    self.remove_tx(g, &tx.hash(), true);
                }
                drop -= size;
                crate::metrics::pool().queued_rate_limit.mark(size as i64);
                continue;
            }
            // Otherwise drop only last few transactions
            let txs = list.flatten();
            for tx in txs.iter().rev() {
                if drop == 0 {
                    break;
                }
                self.remove_tx(g, &tx.hash(), true);
                drop -= 1;
                crate::metrics::pool().queued_rate_limit.mark(1);
            }
        }
    }

    /// demoteUnexecutables removes invalid and processed transactions from the pools
    /// executable/pending queue and any subsequent transactions that become unexecutable are
    /// moved back into the future queue.
    fn demote_unexecutables(&self, g: &mut Inner) {
        // Iterate over all accounts and demote any non-executable transactions
        let addrs: Vec<Address> = g.pending.keys().copied().collect();
        for addr in addrs {
            let (nonce, balance) = {
                let st = g.current_state.as_ref().expect("txpool state not initialised").get();
                (st.get_nonce(&addr), st.get_balance(&addr))
            };
            let max_gas = g.current_max_gas;
            let list = g.pending.get_mut(&addr).unwrap();

            // Drop all transactions that are deemed too old (low nonce)
            let olds = list.forward(nonce);
            for tx in &olds {
                let hash = tx.hash();
                self.all.remove(&hash);
                log::trace!("Removed old pending transaction hash={:?}", hash);
            }
            // Drop all transactions that are too costly (low balance or out of gas), and queue
            // any invalids back for later
            let (drops, invalids) = list.filter(&balance, max_gas);
            for tx in &drops {
                let hash = tx.hash();
                log::trace!("Removed unpayable pending transaction hash={:?}", hash);
                self.all.remove(&hash);
            }
            g.priced.removed(olds.len() + drops.len());
            crate::metrics::pool().pending_nofunds.mark(drops.len() as i64);

            for tx in &invalids {
                let hash = tx.hash();
                log::trace!("Demoting pending transaction hash={:?}", hash);

                // Internal shuffle shouldn't touch the lookup set.
                let _ = self.enqueue_tx(g, &hash, tx, false, false);
            }
            // If there's a gap in front, alert (should never happen) and postpone all
            // transactions
            let list = g.pending.get_mut(&addr).unwrap();
            if list.len() > 0 && list.txs.get(nonce).is_none() {
                let gapped = list.cap(0);
                for tx in &gapped {
                    let hash = tx.hash();
                    log::error!("Demoting invalidated transaction hash={:?}", hash);

                    // Internal shuffle shouldn't touch the lookup set.
                    let _ = self.enqueue_tx(g, &hash, tx, false, false);
                }
            }
            // Delete the entire pending entry if it became empty.
            if g.pending.get(&addr).unwrap().empty() {
                g.pending.remove(&addr);
            }
        }
    }
}

fn closed_signal() -> Signal {
    let s = Signal::new();
    s.close();
    s
}

/// stats retrieves the current pool stats, namely the number of pending and the number of
/// queued (non-executable) transactions.
fn stats(g: &Inner) -> (usize, usize) {
    let pending = g.pending.values().map(|l| l.len()).sum();
    let queued = g.queue.values().map(|l| l.len()).sum();
    (pending, queued)
}

/// accountSet is simply a set of addresses to check for existence, and a signer capable of
/// deriving addresses from transactions.
#[derive(Clone)]
pub(crate) struct AccountSet {
    pub(crate) accounts: HashSet<Address>,
    signer: Arc<dyn Signer>,
}

impl AccountSet {
    /// newAccountSet creates a new address set with an associated signer for sender
    /// derivations.
    pub(crate) fn new(signer: Arc<dyn Signer>) -> AccountSet {
        AccountSet { accounts: HashSet::new(), signer }
    }

    /// contains checks if a given address is contained within the set.
    pub(crate) fn contains(&self, addr: &Address) -> bool {
        self.accounts.contains(addr)
    }

    /// containsTx checks if the sender of a given tx is within the set. If the sender cannot be
    /// derived, this method returns false.
    pub(crate) fn contains_tx(&self, tx: &quorum_types::Transaction) -> bool {
        match sender(&*self.signer, tx) {
            Ok(addr) => self.contains(&addr),
            Err(_) => false,
        }
    }

    /// add inserts a new address into the set to track.
    pub(crate) fn add(&mut self, addr: Address) {
        self.accounts.insert(addr);
    }

    /// addTx adds the sender of tx into the set.
    pub(crate) fn add_tx(&mut self, tx: &quorum_types::Transaction) {
        if let Ok(addr) = sender(&*self.signer, tx) {
            self.add(addr);
        }
    }

    /// flatten returns the list of addresses within this set.
    pub(crate) fn flatten(&self) -> Vec<Address> {
        self.accounts.iter().copied().collect()
    }

    /// merge adds all addresses from the 'other' set into 'as'.
    pub(crate) fn merge(&mut self, other: &AccountSet) {
        self.accounts.extend(other.accounts.iter().copied());
    }
}

struct LookupState {
    slots: usize,
    locals: HashMap<Hash, Tx>,
    remotes: HashMap<Hash, Tx>,
}

/// txLookup is used internally by TxPool to track transactions while allowing lookup without
/// mutex contention.
///
/// Note, although this type is properly protected against concurrent access, it is **not** a
/// type that should ever be mutated or even exposed outside of the transaction pool, since its
/// internal state is tightly coupled with the pools internal mechanisms. The sole purpose of
/// the type is to permit out-of-bound peeking into the pool in TxPool.Get without having to
/// acquire the widely scoped TxPool.mu mutex.
///
/// This lookup set combines the notion of "local transactions", which is useful to build
/// upper-level structure.
pub(crate) struct TxLookup {
    st: RwLock<LookupState>,
}

impl TxLookup {
    /// newTxLookup returns a new txLookup structure.
    pub(crate) fn new() -> TxLookup {
        TxLookup { st: RwLock::new(LookupState { slots: 0, locals: HashMap::new(), remotes: HashMap::new() }) }
    }

    /// Range calls f on each key and value present in the map. The callback passed should
    /// return the indicator whether the iteration needs to be continued. Callers need to
    /// specify which set (or both) to be iterated.
    pub(crate) fn range(&self, mut f: impl FnMut(&Hash, &Tx, bool) -> bool, local: bool, remote: bool) {
        let g = self.st.read().unwrap();

        if local {
            for (k, v) in &g.locals {
                if !f(k, v, true) {
                    return;
                }
            }
        }
        if remote {
            for (k, v) in &g.remotes {
                if !f(k, v, false) {
                    return;
                }
            }
        }
    }

    /// Get returns a transaction if it exists in the lookup, or nil if not found.
    pub(crate) fn get(&self, hash: &Hash) -> Option<Tx> {
        let g = self.st.read().unwrap();
        g.locals.get(hash).or_else(|| g.remotes.get(hash)).cloned()
    }

    /// GetLocal returns a transaction if it exists in the lookup, or nil if not found.
    pub(crate) fn get_local(&self, hash: &Hash) -> Option<Tx> {
        self.st.read().unwrap().locals.get(hash).cloned()
    }

    /// GetRemote returns a transaction if it exists in the lookup, or nil if not found.
    pub(crate) fn get_remote(&self, hash: &Hash) -> Option<Tx> {
        self.st.read().unwrap().remotes.get(hash).cloned()
    }

    /// Count returns the current number of transactions in the lookup.
    pub(crate) fn count(&self) -> usize {
        let g = self.st.read().unwrap();
        g.locals.len() + g.remotes.len()
    }

    /// LocalCount returns the current number of local transactions in the lookup.
    pub(crate) fn local_count(&self) -> usize {
        self.st.read().unwrap().locals.len()
    }

    /// RemoteCount returns the current number of remote transactions in the lookup.
    pub(crate) fn remote_count(&self) -> usize {
        self.st.read().unwrap().remotes.len()
    }

    /// Slots returns the current number of slots used in the lookup.
    pub(crate) fn slots(&self) -> usize {
        self.st.read().unwrap().slots
    }

    /// Add adds a transaction to the lookup.
    pub(crate) fn add(&self, tx: Tx, local: bool) {
        let mut g = self.st.write().unwrap();

        g.slots += num_slots(&tx);

        if local {
            g.locals.insert(tx.hash(), tx);
        } else {
            g.remotes.insert(tx.hash(), tx);
        }
    }

    /// Remove removes a transaction from the lookup.
    pub(crate) fn remove(&self, hash: &Hash) {
        let mut g = self.st.write().unwrap();

        let tx = match g.locals.get(hash).or_else(|| g.remotes.get(hash)) {
            Some(tx) => tx.clone(),
            None => {
                log::error!("No transaction found to be deleted hash={:?}", hash);
                return;
            }
        };
        g.slots -= num_slots(&tx);

        g.locals.remove(hash);
        g.remotes.remove(hash);
    }

    /// RemoteToLocals migrates the transactions belongs to the given locals to locals set. The
    /// assumption is held the locals set is thread-safe to be used.
    pub(crate) fn remote_to_locals(&self, locals: &AccountSet) -> usize {
        let mut g = self.st.write().unwrap();

        let migrate: Vec<Hash> = g.remotes.iter().filter(|(_, tx)| locals.contains_tx(tx)).map(|(h, _)| *h).collect();
        let migrated = migrate.len();
        for hash in migrate {
            let tx = g.remotes.remove(&hash).unwrap();
            g.locals.insert(hash, tx);
        }
        migrated
    }
}

/// numSlots calculates the number of slots needed for a single transaction.
pub(crate) fn num_slots(tx: &quorum_types::Transaction) -> usize {
    ((tx.size() + TX_SLOT_SIZE - 1) / TX_SLOT_SIZE) as usize
}

// Quorum

/// helper function to return chainHeadChannel size
pub fn get_chain_head_channle_size() -> usize {
    CHAIN_HEAD_CHAN_SIZE
}

#[cfg(test)]
#[path = "tx_pool_tests.rs"]
mod tx_pool_tests;
