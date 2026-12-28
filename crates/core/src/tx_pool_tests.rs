//! Ports of Go `core/tx_list_test.go` and `core/tx_pool_test.go` (child module of `tx_pool.rs`:
//! like the Go tests of package `core` they use the private state of the pool).
//!
//! Differences from the Go tests (none changes what is checked):
//!  * Go's tests share one `*state.StateDB` between the test chain, `pool.currentState` and the
//!    pending-nonce tracker (`pool.currentState.AddBalance(..)` is visible everywhere). The Rust
//!    pool keeps private copies of the head state, so `TestPool::{add,sub}_balance`/`set_nonce`
//!    apply the change to the test chain's state and to both copies of the pool.
//!  * the pool's `chainconfig` and the global `params.QuorumTestChainConfig` cannot be mutated
//!    (Go's tests do and thereby depend on the order of the tests); each test builds the pool
//!    with the configuration the Go test ends up using.
//!  * `TestTransactionNegativeValue` is not ported: a negative `value` cannot be represented by
//!    the Rust transaction type (`U256`).
//!  * `evictionInterval` (a `var` in Go) is an atomic here, the two time limiting tests hold a lock
//!    while they shorten it.

use super::*;
use crate::mps::DefaultPrivateStateRepository;
use crate::tx_list::TxList;
use quorum_common::{Address, U256};
use quorum_crypto::{generate_key, pubkey_to_address, PrivateKey};
use quorum_ethdb::rawdb::new_memory_database;
use quorum_ethdb::Database;
use quorum_params::{QUORUM_TEST_CHAIN_CONFIG, TEST_CHAIN_CONFIG};
use quorum_state::StateDatabase;
use quorum_types::{sign_tx, HomesteadSigner, Transaction};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;

// ------------------------------------------------------------------------- helpers

/// Go `transaction`/`pricedTransaction`.
fn priced_transaction(nonce: u64, gaslimit: u64, gasprice: u64, key: &PrivateKey) -> Arc<Transaction> {
    let tx = Transaction::new_transaction(nonce, Address::default(), U256::from(100u64), gaslimit, U256::from(gasprice), Vec::new());
    Arc::new(sign_tx(&tx, &HomesteadSigner, key).unwrap())
}

fn transaction(nonce: u64, gaslimit: u64, key: &PrivateKey) -> Arc<Transaction> {
    priced_transaction(nonce, gaslimit, 1, key)
}

/// A pseudo random byte vector (Go reads `crypto/rand`).
fn rand_bytes(n: usize) -> Vec<u8> {
    let mut x = 0x9e3779b97f4a7c15u64 ^ (n as u64);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// Go `pricedDataTransaction`.
fn priced_data_transaction(nonce: u64, gaslimit: u64, gasprice: u64, key: &PrivateKey, bytes: u64) -> Arc<Transaction> {
    let tx = Transaction::new_transaction(nonce, Address::default(), U256::ZERO, gaslimit, U256::from(gasprice), rand_bytes(bytes as usize));
    Arc::new(sign_tx(&tx, &HomesteadSigner, key).unwrap())
}

/// A tiny deterministic generator for the places where Go uses `math/rand`.
struct Rng(u64);
impl Rng {
    fn intn(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// testTxPoolConfig is a transaction pool configuration without stateful disk sideeffects used
/// during testing.
fn test_tx_pool_config() -> TxPoolConfig {
    TxPoolConfig { journal: String::new(), ..TxPoolConfig::default() }
}

struct SendRc(Rc<StateDb>);
// SAFETY: test only. The state is only touched by the test thread and (through `state_at`, which
// clones the `Rc` under the mutex) by the pool's reorg thread while the test thread waits for it.
unsafe impl Send for SendRc {}

/// `testBlockChain`
struct TestBlockChain {
    statedb: Mutex<SendRc>,
    db: Arc<dyn Database>,
    state_cache: Arc<StateDatabase>,
    gas_limit: AtomicU64,
    chain_head_feed: Feed<ChainHeadEvent>,
}

impl TestBlockChain {
    fn new(gas_limit: u64) -> Arc<TestBlockChain> {
        let db = new_memory_database();
        let state_cache = StateDatabase::new(db.clone());
        let statedb = Rc::new(StateDb::new(Hash::default(), state_cache.clone()).unwrap());
        Arc::new(TestBlockChain { statedb: Mutex::new(SendRc(statedb)), db, state_cache, gas_limit: AtomicU64::new(gas_limit), chain_head_feed: Feed::new() })
    }

    fn with_state(old: &TestBlockChain, gas_limit: u64) -> Arc<TestBlockChain> {
        let statedb = old.statedb();
        Arc::new(TestBlockChain {
            statedb: Mutex::new(SendRc(statedb)),
            db: old.db.clone(),
            state_cache: old.state_cache.clone(),
            gas_limit: AtomicU64::new(gas_limit),
            chain_head_feed: Feed::new(),
        })
    }

    fn statedb(&self) -> Rc<StateDb> {
        self.statedb.lock().unwrap().0.clone()
    }

    /// A fresh empty state (Go: `state.New(common.Hash{}, state.NewDatabase(rawdb.NewMemoryDatabase()), nil)`).
    fn replace_state(&self) -> Rc<StateDb> {
        let st = Rc::new(StateDb::new(Hash::default(), StateDatabase::new(new_memory_database())).unwrap());
        self.statedb.lock().unwrap().0 = st.clone();
        st
    }
}

impl TxPoolChain for TestBlockChain {
    fn current_block(&self) -> Arc<Block> {
        Arc::new(Block::new(&Header { gas_limit: self.gas_limit.load(AtomicOrdering::SeqCst), ..Default::default() }, &[], &[], &[], &mut quorum_trie::StackTrie::new(None)))
    }

    fn get_block(&self, _hash: &Hash, _number: u64) -> Option<Arc<Block>> {
        Some(self.current_block())
    }

    fn state_at(&self, _root: &Hash) -> Result<(Rc<StateDb>, Rc<dyn PrivateStateRepository>), Error> {
        let provider = crate::privatecache::new_private_cache_provider(self.db.clone(), None, Some(self.state_cache.clone()), false);
        let repo = DefaultPrivateStateRepository::new(self.db.clone(), self.state_cache.clone(), provider, &Hash::default()).map_err(Error::Other)?;
        Ok((self.statedb(), Rc::new(repo)))
    }

    fn subscribe_chain_head_event(&self) -> Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)> {
        Some(self.chain_head_feed.subscribe())
    }
}

/// A pool together with its test chain. Stops the pool when dropped (`defer pool.Stop()`).
struct TestPool {
    pool: Arc<TxPool>,
    bc: Arc<TestBlockChain>,
}

impl Deref for TestPool {
    type Target = TxPool;
    fn deref(&self) -> &TxPool {
        &self.pool
    }
}

impl Drop for TestPool {
    fn drop(&mut self) {
        self.pool.stop();
    }
}

impl TestPool {
    fn new(config: TxPoolConfig, chainconfig: ChainConfig) -> TestPool {
        TestPool::with_chain(TestBlockChain::new(1000000), config, chainconfig)
    }

    fn with_chain(bc: Arc<TestBlockChain>, config: TxPoolConfig, chainconfig: ChainConfig) -> TestPool {
        let pool = TxPool::new(config, Arc::new(chainconfig), bc.clone());
        TestPool { pool, bc }
    }

    /// Go `setupTxPoolWithConfig`
    fn setup_with(chainconfig: ChainConfig) -> (TestPool, PrivateKey) {
        (TestPool::with_chain(TestBlockChain::new(10000000), test_tx_pool_config(), chainconfig), generate_key())
    }

    fn setup() -> (TestPool, PrivateKey) {
        TestPool::setup_with(TEST_CHAIN_CONFIG.clone())
    }

    fn setup_quorum() -> (TestPool, PrivateKey) {
        TestPool::setup_with(QUORUM_TEST_CHAIN_CONFIG.clone())
    }

    /// Applies a change of the (in Go shared) head state to all the copies.
    fn all_states(&self, f: &dyn Fn(&StateDb)) {
        f(&self.bc.statedb());
        let g = self.pool.mu.lock().unwrap();
        f(g.current_state.as_ref().unwrap().get());
        g.pending_nonces.as_ref().unwrap().with_fallback(|s| f(s));
    }

    fn add_balance(&self, addr: &Address, amount: u64) {
        self.all_states(&|s| s.add_balance(addr, &U256::from(amount)));
    }

    fn sub_balance(&self, addr: &Address, amount: u64) {
        self.all_states(&|s| s.sub_balance(addr, &U256::from(amount)));
    }

    fn set_nonce(&self, addr: &Address, nonce: u64) {
        self.all_states(&|s| s.set_nonce(addr, nonce));
    }

    /// `<-pool.requestReset(nil, nil)`
    fn reset(&self) {
        self.pool.request_reset(None, None).wait();
    }

    fn account_set(&self, addrs: &[Address]) -> AccountSet {
        let mut set = AccountSet::new(self.pool.signer.clone());
        for a in addrs {
            set.add(*a);
        }
        set
    }

    /// `<-pool.requestPromoteExecutables(newAccountSet(pool.signer, addrs...))`
    fn promote(&self, addrs: &[Address]) {
        self.pool.request_promote_executables(self.account_set(addrs)).wait();
    }

    fn pending_len(&self, addr: &Address) -> usize {
        self.mu.lock().unwrap().pending.get(addr).map(|l| l.len()).unwrap_or(0)
    }

    fn queue_len(&self, addr: &Address) -> usize {
        self.mu.lock().unwrap().queue.get(addr).map(|l| l.len()).unwrap_or(0)
    }

    fn pending_has(&self, addr: &Address, nonce: u64) -> bool {
        self.mu.lock().unwrap().pending.get(addr).map(|l| l.txs.items.contains_key(&nonce)).unwrap_or(false)
    }

    fn queue_has(&self, addr: &Address, nonce: u64) -> bool {
        self.mu.lock().unwrap().queue.get(addr).map(|l| l.txs.items.contains_key(&nonce)).unwrap_or(false)
    }

    fn pending_accounts(&self) -> usize {
        self.mu.lock().unwrap().pending.len()
    }

    fn queue_accounts(&self) -> usize {
        self.mu.lock().unwrap().queue.len()
    }

    fn addr_of(key: &PrivateKey) -> Address {
        pubkey_to_address(&key.public_key())
    }
}

fn addr(key: &PrivateKey) -> Address {
    TestPool::addr_of(key)
}

/// validateTxPoolInternals checks various consistency invariants within the pool.
fn validate_tx_pool_internals(pool: &TxPool) -> Result<(), String> {
    let mut g = pool.mu.lock().unwrap();

    // Ensure the total transaction set is consistent with pending + queued
    let (pending, queued) = stats(&g);
    let total = pool.all.count();
    if total != pending + queued {
        return Err(format!("total transaction count {total} != {pending} pending + {queued} queued"));
    }
    g.priced.reheap();
    let (priced, remote) = (g.priced.remotes_len(), pool.all.remote_count());
    if priced != remote {
        return Err(format!("total priced transaction count {priced} != {remote}"));
    }
    // Ensure the next nonce to assign is the correct one
    for (addr, txs) in g.pending.iter() {
        // Find the last transaction
        let last = txs.txs.items.keys().copied().max().unwrap_or(0);
        let nonce = g.pending_nonces.as_ref().unwrap().get(addr);
        if nonce != last + 1 {
            return Err(format!("pending nonce mismatch: have {nonce}, want {}", last + 1));
        }
    }
    Ok(())
}

fn check_internals(pool: &TxPool) {
    if let Err(e) = validate_tx_pool_internals(pool) {
        panic!("pool internal state corrupted: {e}");
    }
}

/// validateEvents checks that the correct number of transaction addition events were fired on the
/// pool's event feed.
fn validate_events(events: &Receiver<NewTxsEvent>, count: usize) -> Result<(), String> {
    let mut received: Vec<Arc<Transaction>> = Vec::new();

    while received.len() < count {
        match events.recv_timeout(Duration::from_secs(1)) {
            Ok(ev) => received.extend(ev.txs),
            Err(_) => return Err(format!("event #{} not fired", received.len())),
        }
    }
    if received.len() > count {
        return Err(format!("more than {count} events fired: {}", received.len() - count));
    }
    // This branch should be "default", but it's a data race between goroutines, reading the event
    // channel and pushing into it, so better wait a bit ensuring really nothing gets injected.
    if let Ok(ev) = events.recv_timeout(Duration::from_millis(50)) {
        return Err(format!("more than {count} events fired: {}", ev.txs.len()));
    }
    Ok(())
}

fn check_events(events: &Receiver<NewTxsEvent>, count: usize, what: &str) {
    if let Err(e) = validate_events(events, count) {
        panic!("{what}: {e}");
    }
}

fn derive_sender(tx: &Transaction) -> Address {
    quorum_types::sender(&HomesteadSigner, tx).unwrap()
}

#[track_caller]
fn assert_err(have: Result<(), Error>, want: &Error) {
    match have {
        Err(e) if e.is(want) => {}
        other => panic!("expected {want:?}; got {other:?}"),
    }
}

#[track_caller]
fn assert_ok(have: Result<(), Error>, what: &str) {
    if let Err(e) = have {
        panic!("{what}: {e}");
    }
}

fn stats_of(pool: &TxPool) -> (usize, usize) {
    pool.stats()
}

#[track_caller]
fn check_stats(pool: &TxPool, pending_want: usize, queued_want: usize) {
    let (pending, queued) = stats_of(pool);
    assert_eq!(pending, pending_want, "pending transactions mismatched");
    assert_eq!(queued, queued_want, "queued transactions mismatched");
}

// ------------------------------------------------------------------------- tx_list_test.go

/// Tests that transactions can be added to strict lists and list contents and nonce boundaries
/// are correctly maintained.
#[test]
fn test_strict_tx_list_add() {
    // Generate a list of transactions to insert
    let key = generate_key();
    let txs: Vec<_> = (0..1024u64).map(|i| transaction(i, 0, &key)).collect();
    // Insert the transactions in a pseudo random order (a stride coprime with 1024)
    let mut list = TxList::new(true);
    for i in 0..txs.len() {
        let v = (i * 389 + 17) % txs.len();
        list.add(txs[v].clone(), TxPoolConfig::default().price_bump);
    }
    // Verify internal state
    assert_eq!(list.txs.items.len(), txs.len(), "transaction count mismatch");
    for (i, tx) in txs.iter().enumerate() {
        let have = &list.txs.items[&tx.nonce()];
        assert!(Arc::ptr_eq(have, tx), "item {i}: transaction mismatch");
    }
}

// ------------------------------------------------------------------------- tx_pool_test.go

/// This test simulates a scenario where a new block is imported during a state reset and tests
/// whether the pending state is in sync with the block head event that initiated the
/// resetState().
///
/// (Go's `testChain.State()`, which would change the state during the reset, is never called by
/// the pool - it reads the state with `StateAt` - so the trigger has no effect there either.)
#[test]
fn test_state_change_during_transaction_pool_reset() {
    let key = generate_key();
    let address = addr(&key);
    let bc = TestBlockChain::new(1000000000);

    // setup pool with 2 transaction in it
    bc.statedb().add_balance(&address, &U256::from(quorum_params::ETHER));

    let tx0 = transaction(0, 100000, &key);
    let tx1 = transaction(1, 100000, &key);

    let pool = TestPool::with_chain(bc, test_tx_pool_config(), TEST_CHAIN_CONFIG.clone());

    let nonce = pool.nonce(&address);
    assert_eq!(nonce, 0, "Invalid nonce, want 0, got {nonce}");

    pool.add_remotes_sync(vec![tx0, tx1]);

    let nonce = pool.nonce(&address);
    assert_eq!(nonce, 2, "Invalid nonce, want 2, got {nonce}");

    // trigger state change in the background
    pool.reset();

    pool.pending().unwrap_or_else(|e| panic!("Could not fetch pending transactions: {e}"));
    let nonce = pool.nonce(&address);
    assert_eq!(nonce, 2, "Invalid nonce, want 2, got {nonce}");
}

/// Test for transactions that are invalid on Ethereum & Quorum
#[test]
fn test_invalid_transactions() {
    let (pool, key) = TestPool::setup();

    let tx = transaction(0, 100, &key);
    let from = derive_sender(&tx);

    pool.add_balance(&from, 1);
    assert_err(pool.add_remote_sync(tx.clone()), &Error::InsufficientFunds);

    let balance = tx.value() + U256::from(tx.gas()) * tx.gas_price();
    pool.all_states(&|s| s.add_balance(&from, &balance));
    assert_err(pool.add_remote_sync(tx.clone()), &Error::IntrinsicGas);

    pool.set_nonce(&from, 1);
    pool.add_balance(&from, 0xffffffffffffff);
    let tx = transaction(0, 100000, &key);
    assert_err(pool.add_remote_sync(tx), &Error::NonceTooLow);

    let tx = transaction(1, 100000, &key);
    pool.mu.lock().unwrap().gas_price = U256::from(1000u64);
    assert_err(pool.add_remote_sync(tx.clone()), &Error::Underpriced);
    assert_ok(pool.add_local(tx), "AddLocal");

    let too_much_gas = pool.mu.lock().unwrap().current_max_gas + 1;
    let tx1 = transaction(2, too_much_gas, &key);
    assert_err(pool.add_remote_sync(tx1), &Error::GasLimit);

    let data = vec![0u8; 64 * 1024 + 1];
    let tx2 = Transaction::new_transaction(2, Address::default(), U256::from(100u64), 100000, U256::from(1u64), data);
    let tx2 = Arc::new(sign_tx(&tx2, &HomesteadSigner, &key).unwrap());
    assert_err(pool.add_remote_sync(tx2), &Error::OversizedData);

    // Quorum
    let mut quorum_config = QUORUM_TEST_CHAIN_CONFIG.clone();
    quorum_config.transaction_size_limit = 128;
    let pool2 = TestPool::with_chain(TestBlockChain::new(1000000), test_tx_pool_config(), quorum_config);

    pool2.add_balance(&from, 0xffffffffffffff);
    let data2 = vec![0u8; 127 * 1024];

    let tx3 = Transaction::new_transaction(2, Address::default(), U256::from(100u64), 100000, U256::ZERO, data2);
    assert_err(pool2.add_remote_sync(Arc::new(sign_tx(&tx3, &HomesteadSigner, &key).unwrap())), &Error::IntrinsicGas);

    let data3 = vec![0u8; 128 * 1024 + 1];
    let tx4 = Transaction::new_transaction(2, Address::default(), U256::from(100u64), 100000, U256::ZERO, data3);
    assert_err(pool2.add_remote_sync(Arc::new(sign_tx(&tx4, &HomesteadSigner, &key).unwrap())), &Error::OversizedData);

    let tx5 = Transaction::new_transaction(1, Address::default(), U256::from(100u64), 0, U256::ZERO, Vec::new());
    let mut tx5 = sign_tx(&tx5, &HomesteadSigner, &key).unwrap();
    let balance = tx5.value() + U256::from(tx5.gas()) * tx5.gas_price();

    let from = derive_sender(&tx5);
    pool2.all_states(&|s| s.add_balance(&from, &balance));
    tx5.set_private();
    assert_err(pool2.add_remote_sync(Arc::new(tx5)), &Error::EtherValueUnsupported);
}

/// Test for transactions that are only invalid on Quorum
#[test]
fn test_quorum_invalid_transactions() {
    let (pool, key) = TestPool::setup_quorum();

    let tx = transaction(0, 0, &key);
    assert_err(pool.add_remote_sync(tx), &Error::InvalidGasPrice);
}

/// Test for transactions that are only invalid on Quorum.
///
/// Deviation: Go sets `pool.chainconfig.Transitions` after the first check; the Rust pool's chain
/// configuration is immutable, so the two states are checked on two pools.
#[test]
fn test_quorum_transaction_size_limit_transition() {
    let (pool, key) = TestPool::setup_quorum();

    let data = vec![0u8; 64 * 1024 + 1];
    let tx = Transaction::new_transaction(2, Address::default(), U256::ZERO, 283148, U256::ZERO, data);
    let tx = Arc::new(sign_tx(&tx, &HomesteadSigner, &key).unwrap());
    assert_err(pool.add_remote_sync(tx.clone()), &Error::OversizedData);

    let mut config = QUORUM_TEST_CHAIN_CONFIG.clone();
    config.transitions = vec![quorum_params::Transition { block: Some(U256::ZERO), transaction_size_limit: 128, ..Default::default() }];
    let (pool, _) = TestPool::setup_with(config);
    assert_ok(pool.add_remote_sync(tx), "expected no error");
}

fn new_private_transaction(value: u64, data: Vec<u8>, key: &PrivateKey) -> (Arc<Transaction>, U256, Address) {
    let tx = Transaction::new_transaction(0, Address::default(), U256::from(value), 1000000, U256::ZERO, data);
    let mut tx = sign_tx(&tx, &HomesteadSigner, key).unwrap();
    tx.set_private();
    let balance = tx.value() + U256::from(tx.gas()) * tx.gas_price();
    let from = derive_sender(&tx);
    (Arc::new(tx), balance, from)
}

#[test]
fn test_validate_tx_when_value_zero_transfer_for_private_transaction() {
    let (pool, key) = TestPool::setup_quorum();
    let tx = Transaction::new_transaction(0, Address::default(), U256::ZERO, 1000000, U256::ZERO, Vec::new());
    let mut tx = sign_tx(&tx, &HomesteadSigner, &key).unwrap();
    tx.set_private();

    assert_err(pool.add_remote_sync(Arc::new(tx)), &Error::EtherValueUnsupported);
}

#[test]
fn test_validate_tx_when_value_non_zero_transfer_for_private_transaction() {
    let (pool, key) = TestPool::setup_quorum();
    let (tx, balance, from) = new_private_transaction(3, Vec::new(), &key);
    pool.all_states(&|s| s.add_balance(&from, &balance));

    assert_err(pool.add_remote_sync(tx), &Error::EtherValueUnsupported);
}

#[test]
fn test_validate_tx_when_value_non_zero_with_smart_contract_for_private_transaction() {
    let (pool, key) = TestPool::setup_quorum();
    let (tx, balance, from) = new_private_transaction(3, b"arbitrary bytecode".to_vec(), &key);
    pool.all_states(&|s| s.add_balance(&from, &balance));

    assert_err(pool.add_remote_sync(tx), &Error::EtherValueUnsupported);
}

#[test]
fn test_transaction_queue() {
    let (pool, key) = TestPool::setup();

    let tx = transaction(0, 100, &key);
    let from = derive_sender(&tx);
    pool.add_balance(&from, 1000);
    pool.reset();

    pool.enqueue_tx(&mut pool.mu.lock().unwrap(), &tx.hash(), &tx, false, true).unwrap();
    pool.promote(&[from]);
    assert_eq!(pool.pending_accounts(), 1, "expected valid txs to be 1");

    let tx = transaction(1, 100, &key);
    let from = derive_sender(&tx);
    pool.set_nonce(&from, 2);
    pool.enqueue_tx(&mut pool.mu.lock().unwrap(), &tx.hash(), &tx, false, true).unwrap();

    pool.promote(&[from]);
    assert!(!pool.pending_has(&from, tx.nonce()), "expected transaction to be in tx pool");
    assert_eq!(pool.queue_accounts(), 0, "expected transaction queue to be empty");
}

#[test]
fn test_transaction_queue2() {
    let (pool, key) = TestPool::setup();

    let tx1 = transaction(0, 100, &key);
    let tx2 = transaction(10, 100, &key);
    let tx3 = transaction(11, 100, &key);
    let from = derive_sender(&tx1);
    pool.add_balance(&from, 1000);
    pool.reset();

    {
        let mut g = pool.mu.lock().unwrap();
        for tx in [&tx1, &tx2, &tx3] {
            pool.enqueue_tx(&mut g, &tx.hash(), tx, false, true).unwrap();
        }
        pool.promote_executables(&mut g, &[from]);
    }
    assert_eq!(pool.pending_accounts(), 1, "expected pending length to be 1");
    assert_eq!(pool.queue_len(&from), 2, "expected len(queue) == 2");
}

#[test]
fn test_transaction_chain_fork() {
    let (pool, key) = TestPool::setup();

    let address = addr(&key);
    let reset_state = || {
        let st = pool.bc.replace_state();
        st.add_balance(&address, &U256::from(100000000000000u64));
        pool.reset();
    };
    reset_state();

    let tx = transaction(0, 100000, &key);
    let r = pool.add(&mut pool.mu.lock().unwrap(), &tx, false);
    if let Err(e) = r {
        panic!("didn't expect error {e}");
    }
    pool.remove_tx(&mut pool.mu.lock().unwrap(), &tx.hash(), true);

    // reset the pool's internal state
    reset_state();
    let r = pool.add(&mut pool.mu.lock().unwrap(), &tx, false);
    if let Err(e) = r {
        panic!("didn't expect error {e}");
    }
}

#[test]
fn test_transaction_double_nonce() {
    let (pool, key) = TestPool::setup();

    let address = addr(&key);
    let reset_state = || {
        let st = pool.bc.replace_state();
        st.add_balance(&address, &U256::from(100000000000000u64));
        pool.reset();
    };
    reset_state();

    let mk = |gas: u64, price: u64| {
        let t = Transaction::new_transaction(0, Address::default(), U256::from(100u64), gas, U256::from(price), Vec::new());
        Arc::new(sign_tx(&t, &HomesteadSigner, &key).unwrap())
    };
    let (tx1, tx2, tx3) = (mk(100000, 1), mk(1000000, 2), mk(1000000, 1));

    // Add the first two transaction, ensure higher priced stays only
    let r = pool.add(&mut pool.mu.lock().unwrap(), &tx1, false);
    assert_eq!(r, Ok(false), "first transaction insert failed or reported replacement: {r:?}");
    let r = pool.add(&mut pool.mu.lock().unwrap(), &tx2, false);
    assert_eq!(r, Ok(true), "second transaction insert failed or not reported replacement: {r:?}");
    pool.promote(&[address]);
    assert_eq!(pool.pending_len(&address), 1, "expected 1 pending transactions");
    {
        let g = pool.mu.lock().unwrap();
        assert_eq!(g.pending[&address].txs.items[&0].hash(), tx2.hash(), "transaction mismatch");
    }

    // Add the third transaction and ensure it's not saved (smaller price)
    let _ = pool.add(&mut pool.mu.lock().unwrap(), &tx3, false);
    pool.promote(&[address]);
    assert_eq!(pool.pending_len(&address), 1, "expected 1 pending transactions");
    {
        let g = pool.mu.lock().unwrap();
        assert_eq!(g.pending[&address].txs.items[&0].hash(), tx2.hash(), "transaction mismatch");
    }
    // Ensure the total transaction count is correct
    assert_eq!(pool.all.count(), 1, "expected 1 total transactions");
}

#[test]
fn test_transaction_missing_nonce() {
    let (pool, key) = TestPool::setup();

    let address = addr(&key);
    pool.add_balance(&address, 100000000000000);
    let tx = transaction(1, 100000, &key);
    let r = pool.add(&mut pool.mu.lock().unwrap(), &tx, false);
    if let Err(e) = r {
        panic!("didn't expect error {e}");
    }
    assert_eq!(pool.pending_accounts(), 0, "expected 0 pending transactions");
    assert_eq!(pool.queue_len(&address), 1, "expected 1 queued transaction");
    assert_eq!(pool.all.count(), 1, "expected 1 total transactions");
}

#[test]
fn test_transaction_nonce_recovery() {
    const N: u64 = 10;
    let (pool, key) = TestPool::setup();

    let address = addr(&key);
    pool.set_nonce(&address, N);
    pool.add_balance(&address, 100000000000000);
    pool.reset();

    let tx = transaction(N, 100000, &key);
    assert_ok(pool.add_remote_sync(tx), "AddRemote");
    // simulate some weird re-order of transactions and missing nonce(s)
    pool.set_nonce(&address, N - 1);
    pool.reset();
    let fn_ = pool.nonce(&address);
    assert_eq!(fn_, N - 1, "expected nonce to be {}, got {fn_}", N - 1);
}

/// Tests that if an account runs out of funds, any pending and queued transactions are dropped.
#[test]
fn test_transaction_dropping() {
    // Create a test account and fund it
    let (pool, key) = TestPool::setup();

    let account = addr(&key);
    pool.add_balance(&account, 1000);

    // Add some pending and some queued transactions
    let (tx0, tx1, tx2) = (transaction(0, 100, &key), transaction(1, 200, &key), transaction(2, 300, &key));
    let (tx10, tx11, tx12) = (transaction(10, 100, &key), transaction(11, 200, &key), transaction(12, 300, &key));
    {
        let mut g = pool.mu.lock().unwrap();
        for tx in [&tx0, &tx1, &tx2] {
            pool.all.add(tx.clone(), false);
            g.priced.put(tx.clone(), false);
            pool.promote_tx(&mut g, &account, &tx.hash(), tx);
        }
        for tx in [&tx10, &tx11, &tx12] {
            pool.enqueue_tx(&mut g, &tx.hash(), tx, false, true).unwrap();
        }
    }

    // Check that pre and post validations leave the pool as is
    let check = |p: usize, q: usize, all: usize| {
        assert_eq!(pool.pending_len(&account), p, "pending transaction mismatch");
        assert_eq!(pool.queue_len(&account), q, "queued transaction mismatch");
        assert_eq!(pool.all.count(), all, "total transaction mismatch");
    };
    check(3, 3, 6);
    pool.reset();
    check(3, 3, 6);

    // Reduce the balance of the account, and check that invalidated transactions are dropped
    pool.sub_balance(&account, 650);
    pool.reset();

    assert!(pool.pending_has(&account, tx0.nonce()), "funded pending transaction missing");
    assert!(pool.pending_has(&account, tx1.nonce()), "funded pending transaction missing");
    assert!(!pool.pending_has(&account, tx2.nonce()), "out-of-fund pending transaction present");
    assert!(pool.queue_has(&account, tx10.nonce()), "funded queued transaction missing");
    assert!(pool.queue_has(&account, tx11.nonce()), "funded queued transaction missing");
    assert!(!pool.queue_has(&account, tx12.nonce()), "out-of-fund queued transaction present");
    assert_eq!(pool.all.count(), 4, "total transaction mismatch");

    // Reduce the block gas limit, check that invalidated transactions are dropped
    pool.bc.gas_limit.store(100, AtomicOrdering::SeqCst);
    pool.reset();

    assert!(pool.pending_has(&account, tx0.nonce()), "funded pending transaction missing");
    assert!(!pool.pending_has(&account, tx1.nonce()), "over-gased pending transaction present");
    assert!(pool.queue_has(&account, tx10.nonce()), "funded queued transaction missing");
    assert!(!pool.queue_has(&account, tx11.nonce()), "over-gased queued transaction present");
    assert_eq!(pool.all.count(), 2, "total transaction mismatch");
}

/// Tests that if a transaction is dropped from the current pending pool (e.g. out of fund), all
/// consecutive (still valid, but not executable) transactions are postponed back into the future
/// queue to prevent broadcasting them.
#[test]
fn test_transaction_postponing() {
    // Create the pool to test the postponing with
    let pool = TestPool::new(test_tx_pool_config(), TEST_CHAIN_CONFIG.clone());

    // Create two test accounts to produce different gap profiles with
    let keys: Vec<PrivateKey> = (0..2).map(|_| generate_key()).collect();
    let accs: Vec<Address> = keys.iter().map(addr).collect();
    for a in &accs {
        pool.add_balance(a, 50100);
    }
    // Add a batch consecutive pending transactions for validation
    let mut txs = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        for j in 0..100u64 {
            txs.push(if (i as u64 + j) % 2 == 0 { transaction(j, 25000, key) } else { transaction(j, 50000, key) });
        }
    }
    for (i, r) in pool.add_remotes_sync(txs.clone()).into_iter().enumerate() {
        if let Err(e) = r {
            panic!("tx {i}: failed to add transactions: {e}");
        }
    }
    // Check that pre and post validations leave the pool as is
    let check_all = || {
        assert_eq!(pool.pending_len(&accs[0]) + pool.pending_len(&accs[1]), txs.len(), "pending transaction mismatch");
        assert_eq!(pool.queue_accounts(), 0, "queued accounts mismatch");
        assert_eq!(pool.all.count(), txs.len(), "total transaction mismatch");
    };
    check_all();
    pool.reset();
    check_all();
    // Reduce the balance of the account, and check that transactions are reorganised
    for a in &accs {
        pool.sub_balance(a, 1);
    }
    pool.reset();

    // The first account's first transaction remains valid, check that subsequent ones are either
    // filtered out, or queued up for later.
    assert!(pool.pending_has(&accs[0], txs[0].nonce()), "tx 0: valid and funded transaction missing from pending pool");
    assert!(!pool.queue_has(&accs[0], txs[0].nonce()), "tx 0: valid and funded transaction present in future queue");
    for (i, tx) in txs[1..100].iter().enumerate() {
        if i % 2 == 1 {
            assert!(!pool.pending_has(&accs[0], tx.nonce()), "tx {}: valid but future transaction present in pending pool", i + 1);
            assert!(pool.queue_has(&accs[0], tx.nonce()), "tx {}: valid but future transaction missing from future queue", i + 1);
        } else {
            assert!(!pool.pending_has(&accs[0], tx.nonce()), "tx {}: out-of-fund transaction present in pending pool", i + 1);
            assert!(!pool.queue_has(&accs[0], tx.nonce()), "tx {}: out-of-fund transaction present in future queue", i + 1);
        }
    }
    // The second account's first transaction got invalid, check that all transactions are either
    // filtered out, or queued up for later.
    assert!(pool.mu.lock().unwrap().pending.get(&accs[1]).is_none(), "invalidated account still has pending transactions");
    for (i, tx) in txs[100..].iter().enumerate() {
        if i % 2 == 1 {
            assert!(pool.queue_has(&accs[1], tx.nonce()), "tx {}: valid but future transaction missing from future queue", 100 + i);
        } else {
            assert!(!pool.queue_has(&accs[1], tx.nonce()), "tx {}: out-of-fund transaction present in future queue", 100 + i);
        }
    }
    assert_eq!(pool.all.count(), txs.len() / 2, "total transaction mismatch");
}

/// Tests that if the transaction pool has both executable and non-executable transactions from an
/// origin account, filling the nonce gap moves all queued ones into the pending pool.
#[test]
fn test_transaction_gap_filling() {
    // Create a test account and fund it
    let (pool, key) = TestPool::setup();

    let account = addr(&key);
    pool.add_balance(&account, 1000000);

    // Keep track of transaction events to ensure all executables get announced
    let (events, _sub) = pool.tx_feed.subscribe();

    // Create a pending and a queued transaction with a nonce-gap in between
    pool.add_remotes_sync(vec![transaction(0, 100000, &key), transaction(2, 100000, &key)]);
    check_stats(&pool, 1, 1);
    check_events(&events, 1, "original event firing failed");
    check_internals(&pool);
    // Fill the nonce gap and ensure all transactions become pending
    assert_ok(pool.add_remote_sync(transaction(1, 100000, &key)), "failed to add gapped transaction");
    check_stats(&pool, 3, 0);
    check_events(&events, 2, "gap-filling event firing failed");
    check_internals(&pool);
}

/// Tests that if the transaction count belonging to a single account goes above some threshold,
/// the higher transactions are dropped to prevent DOS attacks.
#[test]
fn test_transaction_queue_account_limiting() {
    // Create a test account and fund it
    let (pool, key) = TestPool::setup();

    let account = addr(&key);
    pool.add_balance(&account, 1000000);

    let account_queue = test_tx_pool_config().account_queue;
    // Keep queuing up transactions and make sure all above a limit are dropped
    for i in 1..=account_queue + 5 {
        assert_ok(pool.add_remote_sync(transaction(i, 100000, &key)), &format!("tx {i}: failed to add transaction"));
        assert_eq!(pool.pending_accounts(), 0, "tx {i}: pending pool size mismatch");
        if i <= account_queue {
            assert_eq!(pool.queue_len(&account), i as usize, "tx {i}: queue size mismatch");
        } else {
            assert_eq!(pool.queue_len(&account), account_queue as usize, "tx {i}: queue limit mismatch");
        }
    }
    assert_eq!(pool.all.count(), account_queue as usize, "total transaction mismatch");
}

/// Tests that if the transaction count belonging to multiple accounts go above some threshold,
/// the higher transactions are dropped to prevent DOS attacks.
///
/// This logic should not hold for local transactions, unless the local tracking mechanism is
/// disabled.
#[test]
fn test_transaction_queue_global_limiting() {
    test_transaction_queue_global_limiting_impl(false)
}
#[test]
fn test_transaction_queue_global_limiting_no_locals() {
    test_transaction_queue_global_limiting_impl(true)
}

fn test_transaction_queue_global_limiting_impl(nolocals: bool) {
    // Create the pool to test the limit enforcement with
    let mut config = test_tx_pool_config();
    config.no_locals = nolocals;
    config.global_queue = config.account_queue * 3 - 1; // reduce the queue limits to shorten test time (-1 to make it non divisible)

    let pool = TestPool::new(config.clone(), TEST_CHAIN_CONFIG.clone());

    // Create a number of test accounts and fund them (last one will be the local)
    let keys: Vec<PrivateKey> = (0..5).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000000);
    }
    let local = keys.last().unwrap();

    // Generate and queue a batch of transactions
    let mut nonces: HashMap<Address, u64> = HashMap::new();
    let mut rng = Rng(0x1234_5678_9abc_def1);

    let mut txs: Vec<Arc<Transaction>> = Vec::new();
    while txs.len() < (3 * config.global_queue) as usize {
        let key = &keys[rng.intn(keys.len() as u64 - 1) as usize]; // skip adding transactions with the local account
        let a = addr(key);

        let n = nonces.entry(a).or_insert(0);
        txs.push(transaction(*n + 1, 100000, key));
        *n += 1;
    }
    // Import the batch and verify that limits have been enforced
    pool.add_remotes_sync(txs);

    let check_queue = || {
        let g = pool.mu.lock().unwrap();
        let mut queued = 0;
        for (a, list) in g.queue.iter() {
            assert!(list.len() <= config.account_queue as usize, "addr {a:?}: queued accounts overflown allowance: {} > {}", list.len(), config.account_queue);
            queued += list.len();
        }
        assert!(queued <= config.global_queue as usize, "total transactions overflow allowance: {queued} > {}", config.global_queue);
    };
    check_queue();
    // Generate a batch of transactions from the local account and import them
    let txs: Vec<_> = (0..3 * config.global_queue).map(|i| transaction(i + 1, 100000, local)).collect();
    pool.add_locals(txs);

    // If locals are disabled, the previous eviction algorithm should apply here too
    if nolocals {
        check_queue();
    } else {
        // Local exemptions are enabled, make sure the local account owned the queue
        assert_eq!(pool.queue_accounts(), 1, "multiple accounts in queue");
        // Also ensure no local transactions are ever dropped, even if above global limits
        let queued = pool.queue_len(&addr(local));
        assert_eq!(queued as u64, 3 * config.global_queue, "local account queued transaction count mismatch");
    }
}

/// `evictionInterval` is a process wide `var`: the two tests that shorten it must not overlap.
static EVICTION_LOCK: Mutex<()> = Mutex::new(());

/// Tests that if an account remains idle for a prolonged amount of time, any non-executable
/// transactions queued up are dropped to prevent wasting resources on shuffling them around.
///
/// This logic should not hold for local transactions, unless the local tracking mechanism is
/// disabled.
#[test]
fn test_transaction_queue_time_limiting() {
    test_transaction_queue_time_limiting_impl(false)
}
#[test]
fn test_transaction_queue_time_limiting_no_locals() {
    test_transaction_queue_time_limiting_impl(true)
}

fn test_transaction_queue_time_limiting_impl(nolocals: bool) {
    // Reduce the eviction interval to a testable amount
    let _guard = EVICTION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Restore(u64);
    impl Drop for Restore {
        fn drop(&mut self) {
            EVICTION_INTERVAL_MS.store(self.0, AtomicOrdering::Relaxed);
        }
    }
    let _restore = Restore(EVICTION_INTERVAL_MS.swap(100, AtomicOrdering::Relaxed));
    let eviction_interval = Duration::from_millis(100);

    // Create the pool to test the non-expiration enforcement
    let mut config = test_tx_pool_config();
    config.lifetime = Duration::from_secs(1);
    config.no_locals = nolocals;

    let pool = TestPool::new(config.clone(), TEST_CHAIN_CONFIG.clone());

    // Create two test accounts to ensure remotes expire but locals do not
    let (local, remote) = (generate_key(), generate_key());

    pool.add_balance(&addr(&local), 1000000000);
    pool.add_balance(&addr(&remote), 1000000000);

    // Add the two transactions and ensure they both are queued up
    assert_ok(pool.add_local(priced_transaction(1, 100000, 1, &local)), "failed to add local transaction");
    assert_ok(pool.add_remote_sync(priced_transaction(1, 100000, 1, &remote)), "failed to add remote transaction");
    check_stats(&pool, 0, 2);
    check_internals(&pool);

    // Allow the eviction interval to run
    std::thread::sleep(2 * eviction_interval);

    // Transactions should not be evicted from the queue yet since lifetime duration has not passed
    check_stats(&pool, 0, 2);
    check_internals(&pool);

    // Wait a bit for eviction to run and clean up any leftovers, and ensure only the local remains
    std::thread::sleep(2 * config.lifetime);

    check_stats(&pool, 0, if nolocals { 0 } else { 1 });
    check_internals(&pool);

    // remove current transactions and increase nonce to prepare for a reset and cleanup
    pool.set_nonce(&addr(&remote), 2);
    pool.set_nonce(&addr(&local), 2);
    pool.reset();

    // make sure queue, pending are cleared
    check_stats(&pool, 0, 0);
    check_internals(&pool);

    // Queue gapped transactions
    assert_ok(pool.add_local(priced_transaction(4, 100000, 1, &local)), "failed to add remote transaction");
    assert_ok(pool.add_remote_sync(priced_transaction(4, 100000, 1, &remote)), "failed to add remote transaction");
    std::thread::sleep(5 * eviction_interval); // A half lifetime pass

    // Queue executable transactions, the life cycle should be restarted.
    assert_ok(pool.add_local(priced_transaction(2, 100000, 1, &local)), "failed to add remote transaction");
    assert_ok(pool.add_remote_sync(priced_transaction(2, 100000, 1, &remote)), "failed to add remote transaction");
    std::thread::sleep(6 * eviction_interval);

    // All gapped transactions shouldn't be kicked out
    check_stats(&pool, 2, 2);
    check_internals(&pool);

    // The whole life time pass after last promotion, kick out stale transactions
    std::thread::sleep(2 * config.lifetime);
    check_stats(&pool, 2, if nolocals { 0 } else { 1 });
    check_internals(&pool);
}

/// Tests that even if the transaction count belonging to a single account goes above some
/// threshold, as long as the transactions are executable, they are accepted.
#[test]
fn test_transaction_pending_limiting() {
    // Create a test account and fund it
    let (pool, key) = TestPool::setup();

    let account = addr(&key);
    pool.add_balance(&account, 1000000);

    // Keep track of transaction events to ensure all executables get announced
    let (events, _sub) = pool.tx_feed.subscribe();

    let account_queue = test_tx_pool_config().account_queue;
    // Keep queuing up transactions and make sure all above a limit are dropped
    for i in 0..account_queue + 5 {
        assert_ok(pool.add_remote_sync(transaction(i, 100000, &key)), &format!("tx {i}: failed to add transaction"));
        assert_eq!(pool.pending_len(&account), i as usize + 1, "tx {i}: pending pool size mismatch");
        assert_eq!(pool.queue_accounts(), 0, "tx {i}: queue size mismatch");
    }
    assert_eq!(pool.all.count(), (account_queue + 5) as usize, "total transaction mismatch");
    check_events(&events, (account_queue + 5) as usize, "event firing failed");
    check_internals(&pool);
}

/// Tests that if the transaction count belonging to multiple accounts go above some hard
/// threshold, the higher transactions are dropped to prevent DOS attacks.
#[test]
fn test_transaction_pending_global_limiting() {
    // Create the pool to test the limit enforcement with
    let mut config = test_tx_pool_config();
    config.global_slots = config.account_slots * 10;

    let pool = TestPool::new(config.clone(), TEST_CHAIN_CONFIG.clone());

    // Create a number of test accounts and fund them
    let keys: Vec<PrivateKey> = (0..5).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000000);
    }
    // Generate and queue a batch of transactions
    let mut nonces: HashMap<Address, u64> = HashMap::new();

    let mut txs = Vec::new();
    for key in &keys {
        let a = addr(key);
        for _ in 0..(config.global_slots as usize / keys.len() * 2) {
            let n = nonces.entry(a).or_insert(0);
            txs.push(transaction(*n, 100000, key));
            *n += 1;
        }
    }
    // Import the batch and verify that limits have been enforced
    pool.add_remotes_sync(txs);

    let pending: usize = pool.mu.lock().unwrap().pending.values().map(|l| l.len()).sum();
    assert!(pending <= config.global_slots as usize, "total pending transactions overflow allowance: {pending} > {}", config.global_slots);
    check_internals(&pool);
}

/// Test the limit on transaction size is enforced correctly. This test verifies every transaction
/// having allowed size is added to the pool, and longer transactions are rejected.
#[test]
fn test_transaction_allowed_tx_size() {
    // Create a test account and fund it
    let (pool, key) = TestPool::setup_quorum();

    let account = addr(&key);
    pool.add_balance(&account, 1000000000);

    // Compute maximal data size for transactions (lower bound).
    //
    // It is assumed the fields in the transaction (except of the data) are:
    //   - nonce     <= 32 bytes
    //   - gasPrice  <= 32 bytes
    //   - gasLimit  <= 32 bytes
    //   - recipient == 20 bytes
    //   - value     <= 32 bytes
    //   - signature == 65 bytes
    // All those fields are summed up to at most 213 bytes.
    let base_size = 213u64;
    let tx_max_size = QUORUM_TEST_CHAIN_CONFIG.transaction_size_limit * 1024;
    let data_size = tx_max_size - base_size;
    let max_gas = pool.mu.lock().unwrap().current_max_gas;
    let mut rng = Rng(0xdead_beef_cafe_f00d);

    // Try adding a transaction with maximal allowed size
    let tx = priced_data_transaction(0, max_gas, 0, &key, data_size);
    if let Err(e) = pool.add_remote_sync(tx.clone()) {
        panic!("failed to add transaction of size {}, close to maximal: {e}", tx.size());
    }
    // Try adding a transaction with random allowed size
    assert_ok(pool.add_remote_sync(priced_data_transaction(1, max_gas, 0, &key, rng.intn(data_size))), "failed to add transaction of random allowed size");
    // Try adding a transaction of minimal not allowed size
    assert!(pool.add_remote_sync(priced_data_transaction(2, max_gas, 0, &key, tx_max_size)).is_err(), "expected rejection on slightly oversize transaction");
    // Try adding a transaction of random not allowed size
    assert!(pool.add_remote_sync(priced_data_transaction(2, max_gas, 0, &key, data_size + 1 + rng.intn(10 * tx_max_size))).is_err(), "expected rejection on oversize transaction");
    // Run some sanity checks on the pool internals
    check_stats(&pool, 2, 0);
    check_internals(&pool);
}

/// Tests that if transactions start being capped, transactions are also removed from 'all'
#[test]
fn test_transaction_cap_clears_from_all() {
    // Create the pool to test the limit enforcement with
    let mut config = test_tx_pool_config();
    config.account_slots = 2;
    config.account_queue = 2;
    config.global_slots = 8;

    let pool = TestPool::new(config.clone(), TEST_CHAIN_CONFIG.clone());

    // Create a number of test accounts and fund them
    let key = generate_key();
    pool.add_balance(&addr(&key), 1000000);

    let txs: Vec<_> = (0..config.global_slots * 2).map(|j| transaction(j, 100000, &key)).collect();
    // Import the batch and verify that limits have been enforced
    pool.add_remotes_sync(txs);
    check_internals(&pool);
}

/// Tests that if the transaction count belonging to multiple accounts go above some hard
/// threshold, if they are under the minimum guaranteed slot count then the transactions are still
/// kept.
#[test]
fn test_transaction_pending_minimum_allowance() {
    // Create the pool to test the limit enforcement with
    let mut config = test_tx_pool_config();
    config.global_slots = 1;

    let pool = TestPool::new(config.clone(), TEST_CHAIN_CONFIG.clone());

    // Create a number of test accounts and fund them
    let keys: Vec<PrivateKey> = (0..5).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000000);
    }
    // Generate and queue a batch of transactions
    let mut txs = Vec::new();
    for key in &keys {
        for j in 0..config.account_slots * 2 {
            txs.push(transaction(j, 100000, key));
        }
    }
    // Import the batch and verify that limits have been enforced
    pool.add_remotes_sync(txs);

    for (a, list) in pool.mu.lock().unwrap().pending.iter() {
        assert_eq!(list.len(), config.account_slots as usize, "addr {a:?}: total pending transactions mismatch");
    }
    check_internals(&pool);
}

/// Tests that setting the transaction pool gas price to a higher value correctly discards
/// everything cheaper than that and moves any gapped transactions back from the pending pool to
/// the queue.
///
/// Note, local transactions are never allowed to be dropped.
#[test]
fn test_transaction_pool_repricing() {
    // Create the pool to test the pricing enforcement with
    let pool = TestPool::new(test_tx_pool_config(), TEST_CHAIN_CONFIG.clone());

    // Keep track of transaction events to ensure all executables get announced
    let (events, _sub) = pool.tx_feed.subscribe();

    // Create a number of test accounts and fund them
    let keys: Vec<PrivateKey> = (0..4).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000000);
    }
    // Generate and queue a batch of transactions, both pending and queued
    let txs = vec![
        priced_transaction(0, 100000, 2, &keys[0]),
        priced_transaction(1, 100000, 1, &keys[0]),
        priced_transaction(2, 100000, 2, &keys[0]),
        priced_transaction(0, 100000, 1, &keys[1]),
        priced_transaction(1, 100000, 2, &keys[1]),
        priced_transaction(2, 100000, 2, &keys[1]),
        priced_transaction(1, 100000, 2, &keys[2]),
        priced_transaction(2, 100000, 1, &keys[2]),
        priced_transaction(3, 100000, 2, &keys[2]),
    ];
    let ltx = priced_transaction(0, 100000, 1, &keys[3]);

    // Import the batch and that both pending and queued transactions match up
    pool.add_remotes_sync(txs);
    let _ = pool.add_local(ltx);

    check_stats(&pool, 7, 3);
    check_events(&events, 7, "original event firing failed");
    check_internals(&pool);
    // Reprice the pool and check that underpriced transactions get dropped
    pool.set_gas_price(U256::from(2u64));

    check_stats(&pool, 2, 5);
    check_events(&events, 0, "reprice event firing failed");
    check_internals(&pool);
    // Check that we can't add the old transactions back
    assert_err(pool.add_remote_sync(priced_transaction(1, 100000, 1, &keys[0])), &Error::Underpriced);
    assert_err(pool.add_remote_sync(priced_transaction(0, 100000, 1, &keys[1])), &Error::Underpriced);
    assert_err(pool.add_remote_sync(priced_transaction(2, 100000, 1, &keys[2])), &Error::Underpriced);
    check_events(&events, 0, "post-reprice event firing failed");
    check_internals(&pool);
    // However we can add local underpriced transactions
    let tx = priced_transaction(1, 100000, 1, &keys[3]);
    assert_ok(pool.add_local(tx), "failed to add underpriced local transaction");
    assert_eq!(pool.stats().0, 3, "pending transactions mismatched");
    check_events(&events, 1, "post-reprice local event firing failed");
    check_internals(&pool);
    // And we can fill gaps with properly priced transactions
    assert_ok(pool.add_remote_sync(priced_transaction(1, 100000, 2, &keys[0])), "failed to add pending transaction");
    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, 2, &keys[1])), "failed to add pending transaction");
    assert_ok(pool.add_remote_sync(priced_transaction(2, 100000, 2, &keys[2])), "failed to add queued transaction");
    check_events(&events, 5, "post-reprice event firing failed");
    check_internals(&pool);
}

/// Tests that setting the transaction pool gas price to a higher value does not remove local
/// transactions.
#[test]
fn test_transaction_pool_repricing_keeps_locals() {
    // Create the pool to test the pricing enforcement with
    let pool = TestPool::new(test_tx_pool_config(), TEST_CHAIN_CONFIG.clone());

    // Create a number of test accounts and fund them
    let keys: Vec<PrivateKey> = (0..3).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000 * 1000000);
    }
    // Create transaction (both pending and queued) with a linearly growing gasprice
    for i in 0..500u64 {
        // Add pending transaction.
        assert_ok(pool.add_local(priced_transaction(i, 100000, i, &keys[2])), "pending");
        // Add queued transaction.
        assert_ok(pool.add_local(priced_transaction(i + 501, 100000, i, &keys[2])), "queued");
    }
    let (exp_pending, exp_queued) = (500, 500);
    let validate = || {
        check_stats(&pool, exp_pending, exp_queued);
        check_internals(&pool);
    };
    validate();

    // Reprice the pool and check that nothing is dropped
    pool.set_gas_price(U256::from(2u64));
    validate();

    pool.set_gas_price(U256::from(2u64));
    pool.set_gas_price(U256::from(4u64));
    pool.set_gas_price(U256::from(8u64));
    pool.set_gas_price(U256::from(100u64));
    validate();
}

/// Tests that when the pool reaches its global transaction limit, underpriced transactions are
/// gradually shifted out for more expensive ones and any gapped pending transactions are moved
/// into the queue.
///
/// Note, local transactions are never allowed to be dropped.
#[test]
fn test_transaction_pool_underpricing() {
    // Create the pool to test the pricing enforcement with
    let mut config = test_tx_pool_config();
    config.global_slots = 2;
    config.global_queue = 2;

    let pool = TestPool::new(config, TEST_CHAIN_CONFIG.clone());

    // Keep track of transaction events to ensure all executables get announced
    let (events, _sub) = pool.tx_feed.subscribe();

    // Create a number of test accounts and fund them
    let keys: Vec<PrivateKey> = (0..4).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000000);
    }
    // Generate and queue a batch of transactions, both pending and queued
    let txs = vec![priced_transaction(0, 100000, 1, &keys[0]), priced_transaction(1, 100000, 2, &keys[0]), priced_transaction(1, 100000, 1, &keys[1])];
    let ltx = priced_transaction(0, 100000, 1, &keys[2]);

    // Import the batch and that both pending and queued transactions match up
    pool.add_remotes_sync(txs);
    let _ = pool.add_local(ltx);

    check_stats(&pool, 3, 1);
    check_events(&events, 3, "original event firing failed");
    check_internals(&pool);
    // Ensure that adding an underpriced transaction on block limit fails
    assert_err(pool.add_remote_sync(priced_transaction(0, 100000, 1, &keys[1])), &Error::Underpriced);
    // Ensure that adding high priced transactions drops cheap ones, but not own
    // +K1:0 => -K1:1 => Pend K0:0, K0:1, K1:0, K2:0; Que -
    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, 3, &keys[1])), "failed to add well priced transaction");
    // +K1:2 => -K0:0 => Pend K1:0, K2:0; Que K0:1 K1:2
    assert_ok(pool.add_remote_sync(priced_transaction(2, 100000, 4, &keys[1])), "failed to add well priced transaction");
    // +K1:3 => -K0:1 => Pend K1:0, K2:0; Que K1:2 K1:3
    assert_ok(pool.add_remote_sync(priced_transaction(3, 100000, 5, &keys[1])), "failed to add well priced transaction");
    check_stats(&pool, 2, 2);
    check_events(&events, 1, "additional event firing failed");
    check_internals(&pool);
    // Ensure that adding local transactions can push out even higher priced ones
    let ltx = priced_transaction(1, 100000, 0, &keys[2]);
    assert_ok(pool.add_local(ltx), "failed to append underpriced local transaction");
    let ltx = priced_transaction(0, 100000, 0, &keys[3]);
    assert_ok(pool.add_local(ltx), "failed to add new underpriced local transaction");
    check_stats(&pool, 3, 1);
    check_events(&events, 2, "local event firing failed");
    check_internals(&pool);
}

/// Tests that more expensive transactions push out cheap ones from the pool, but without
/// producing instability by creating gaps that start jumping transactions back and forth between
/// queued/pending.
#[test]
fn test_transaction_pool_stable_underpricing() {
    // Create the pool to test the pricing enforcement with
    let mut config = test_tx_pool_config();
    config.global_slots = 128;
    config.global_queue = 0;

    let pool = TestPool::new(config.clone(), TEST_CHAIN_CONFIG.clone());

    // Keep track of transaction events to ensure all executables get announced
    let (events, _sub) = pool.tx_feed.subscribe();

    // Create a number of test accounts and fund them
    let keys: Vec<PrivateKey> = (0..2).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000000);
    }
    // Fill up the entire queue with the same transaction price points
    let txs: Vec<_> = (0..config.global_slots).map(|i| priced_transaction(i, 100000, 1, &keys[0])).collect();
    pool.add_remotes_sync(txs);

    check_stats(&pool, config.global_slots as usize, 0);
    check_events(&events, config.global_slots as usize, "original event firing failed");
    check_internals(&pool);
    // Ensure that adding high priced transactions drops a cheap, but doesn't produce a gap
    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, 3, &keys[1])), "failed to add well priced transaction");
    check_stats(&pool, config.global_slots as usize, 0);
    check_events(&events, 1, "additional event firing failed");
    check_internals(&pool);
}

/// Tests that the pool rejects duplicate transactions.
#[test]
fn test_transaction_deduplication() {
    // Create the pool to test the pricing enforcement with
    let pool = TestPool::new(test_tx_pool_config(), TEST_CHAIN_CONFIG.clone());

    // Create a test account to add transactions with
    let key = generate_key();
    pool.add_balance(&addr(&key), 1000000000);

    // Create a batch of transactions and add a few of them
    let txs: Vec<_> = (0..16u64).map(|i| priced_transaction(i, 100000, 1, &key)).collect();
    let firsts: Vec<_> = txs.iter().step_by(2).cloned().collect();
    let errs = pool.add_remotes_sync(firsts.clone());
    assert_eq!(errs.len(), firsts.len(), "first add mismatching result count");
    for (i, e) in errs.iter().enumerate() {
        assert!(e.is_ok(), "add {i} failed: {e:?}");
    }
    check_stats(&pool, 1, txs.len() / 2 - 1);
    // Try to add all of them now and ensure previous ones error out as knowns
    let errs = pool.add_remotes_sync(txs.clone());
    assert_eq!(errs.len(), txs.len(), "all add mismatching result count");
    for (i, e) in errs.iter().enumerate() {
        if i % 2 == 0 {
            assert!(e.is_err(), "add {i} succeeded, should have failed as known");
        }
        if i % 2 == 1 {
            assert!(e.is_ok(), "add {i} failed: {e:?}");
        }
    }
    check_stats(&pool, txs.len(), 0);
    check_internals(&pool);
}

/// Tests that the pool rejects replacement transactions that don't meet the minimum price bump
/// required.
#[test]
fn test_transaction_replacement() {
    // Create the pool to test the pricing enforcement with
    let pool = TestPool::new(test_tx_pool_config(), TEST_CHAIN_CONFIG.clone());

    // Keep track of transaction events to ensure all executables get announced
    let (events, _sub) = pool.tx_feed.subscribe();

    // Create a test account to add transactions with
    let key = generate_key();
    pool.add_balance(&addr(&key), 1000000000);

    // Add pending transactions, ensuring the minimum price bump is enforced for replacement (for
    // ultra low prices too)
    let price = 100u64;
    let threshold = (price * (100 + test_tx_pool_config().price_bump)) / 100;

    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, 1, &key)), "failed to add original cheap pending transaction");
    assert_err(pool.add_remote_sync(priced_transaction(0, 100001, 1, &key)), &Error::ReplaceUnderpriced);
    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, 2, &key)), "failed to replace original cheap pending transaction");
    check_events(&events, 2, "cheap replacement event firing failed");

    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, price, &key)), "failed to add original proper pending transaction");
    assert_err(pool.add_remote_sync(priced_transaction(0, 100001, threshold - 1, &key)), &Error::ReplaceUnderpriced);
    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, threshold, &key)), "failed to replace original proper pending transaction");
    check_events(&events, 2, "proper replacement event firing failed");

    // Add queued transactions, ensuring the minimum price bump is enforced for replacement (for
    // ultra low prices too)
    assert_ok(pool.add_remote_sync(priced_transaction(2, 100000, 1, &key)), "failed to add original cheap queued transaction");
    assert_err(pool.add_remote_sync(priced_transaction(2, 100001, 1, &key)), &Error::ReplaceUnderpriced);
    assert_ok(pool.add_remote_sync(priced_transaction(2, 100000, 2, &key)), "failed to replace original cheap queued transaction");

    assert_ok(pool.add_remote_sync(priced_transaction(2, 100000, price, &key)), "failed to add original proper queued transaction");
    assert_err(pool.add_remote_sync(priced_transaction(2, 100001, threshold - 1, &key)), &Error::ReplaceUnderpriced);
    assert_ok(pool.add_remote_sync(priced_transaction(2, 100000, threshold, &key)), "failed to replace original proper queued transaction");

    check_events(&events, 0, "queued replacement event firing failed");
    check_internals(&pool);
}

/// Tests that local transactions are journaled to disk, but remote transactions get discarded
/// between restarts.
#[test]
fn test_transaction_journaling() {
    test_transaction_journaling_impl(false)
}
#[test]
fn test_transaction_journaling_no_locals() {
    test_transaction_journaling_impl(true)
}

fn test_transaction_journaling_impl(nolocals: bool) {
    // Create a temporary file path for the journal (the file itself does not exist yet)
    static N: AtomicU64 = AtomicU64::new(0);
    let journal = std::env::temp_dir().join(format!("quorum-txpool-journal-{}-{}", std::process::id(), N.fetch_add(1, AtomicOrdering::SeqCst)));
    let _ = std::fs::remove_file(&journal);
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(journal.clone());

    // Create the original pool to inject transaction into the journal
    let bc = TestBlockChain::new(1000000);

    let mut config = test_tx_pool_config();
    config.no_locals = nolocals;
    config.journal = journal.to_string_lossy().into_owned();
    config.rejournal = Duration::from_secs(1);

    let pool = TestPool::with_chain(bc.clone(), config.clone(), TEST_CHAIN_CONFIG.clone());

    // Create two test accounts to ensure remotes expire but locals do not
    let (local, remote) = (generate_key(), generate_key());

    pool.add_balance(&addr(&local), 1000000000);
    pool.add_balance(&addr(&remote), 1000000000);

    // Add three local and a remote transactions and ensure they are queued up
    for n in 0..3 {
        assert_ok(pool.add_local(priced_transaction(n, 100000, 1, &local)), "failed to add local transaction");
    }
    assert_ok(pool.add_remote_sync(priced_transaction(0, 100000, 1, &remote)), "failed to add remote transaction");
    check_stats(&pool, 4, 0);
    check_internals(&pool);
    // Terminate the old pool, bump the local nonce, create a new pool and ensure relevant
    // transaction survive
    pool.stop();
    drop(pool);
    bc.statedb().set_nonce(&addr(&local), 1);
    let bc = TestBlockChain::with_state(&bc, 1000000);

    let pool = TestPool::with_chain(bc.clone(), config.clone(), TEST_CHAIN_CONFIG.clone());

    check_stats(&pool, if nolocals { 0 } else { 2 }, 0);
    check_internals(&pool);
    // Bump the nonce temporarily and ensure the newly invalidated transaction is removed
    bc.statedb().set_nonce(&addr(&local), 2);
    pool.reset();
    std::thread::sleep(2 * config.rejournal);
    pool.stop();
    drop(pool);

    bc.statedb().set_nonce(&addr(&local), 1);
    let bc = TestBlockChain::with_state(&bc, 1000000);
    let pool = TestPool::with_chain(bc, config, TEST_CHAIN_CONFIG.clone());

    check_stats(&pool, 0, if nolocals { 0 } else { 1 });
    check_internals(&pool);
    pool.stop();
}

/// TestTransactionStatusCheck tests that the pool can correctly retrieve the pending status of
/// individual transactions.
#[test]
fn test_transaction_status_check() {
    // Create the pool to test the status retrievals with
    let pool = TestPool::new(test_tx_pool_config(), TEST_CHAIN_CONFIG.clone());

    // Create the test accounts to check various transaction statuses with
    let keys: Vec<PrivateKey> = (0..3).map(|_| generate_key()).collect();
    for k in &keys {
        pool.add_balance(&addr(k), 1000000);
    }
    // Generate and queue a batch of transactions, both pending and queued
    let txs = vec![
        priced_transaction(0, 100000, 1, &keys[0]), // Pending only
        priced_transaction(0, 100000, 1, &keys[1]), // Pending and queued
        priced_transaction(2, 100000, 1, &keys[1]),
        priced_transaction(2, 100000, 1, &keys[2]), // Queued only
    ];

    // Import the transaction and ensure they are correctly added
    pool.add_remotes_sync(txs.clone());

    check_stats(&pool, 2, 2);
    check_internals(&pool);
    // Retrieve the status of each transaction and validate them
    let mut hashes: Vec<Hash> = txs.iter().map(|t| t.hash()).collect();
    hashes.push(Hash::default());

    let statuses = pool.status(&hashes);
    let expect = [TxStatus::Pending, TxStatus::Pending, TxStatus::Queued, TxStatus::Queued, TxStatus::Unknown];

    for (i, s) in statuses.iter().enumerate() {
        assert_eq!(*s, expect[i], "transaction {i}: status mismatch");
    }
}

/// Test the transaction slots consumption is computed correctly
#[test]
fn test_transaction_slot_count() {
    let key = generate_key();

    // Check that an empty transaction consumes a single slot
    let small_tx = priced_data_transaction(0, 0, 0, &key, 0);
    assert_eq!(num_slots(&small_tx), 1, "small transactions slot count mismatch");
    // Check that a large transaction consumes the correct number of slots
    let big_tx = priced_data_transaction(0, 0, 0, &key, 10 * TX_SLOT_SIZE);
    assert_eq!(num_slots(&big_tx), 11, "big transactions slot count mismatch");
}

// Quorum

fn setup_new_tx_pool(homestead_block: Option<u64>, eip155_block: Option<u64>) -> TestPool {
    let chain_config = ChainConfig {
        chain_id: Some(U256::from(10u64)),
        homestead_block: homestead_block.map(U256::from),
        eip150_block: Some(U256::ZERO),
        eip155_block: eip155_block.map(U256::from),
        eip158_block: Some(U256::ZERO),
        byzantium_block: Some(U256::ZERO),
        ethash: Some(quorum_params::EthashConfig),
        ..Default::default()
    };
    TestPool::new(test_tx_pool_config(), chain_config)
}

/// Checks that the EIP155 signer is assigned to the TxPool when eip155Block is different then
/// null, even invalid config
#[test]
fn test_eip155_signer_on_tx_pool() {
    let flagtests = [
        ("hsnileip1550", None, Some(0)),
        ("hsnileip155100", None, Some(100)),
        ("hs0eip1550", Some(0), Some(0)),
        ("hs0eip155100", Some(0), Some(100)),
        ("hs100eip1550", Some(100), Some(0)),
        ("hs100eip155100", Some(100), Some(100)),
    ];
    for (name, hs, eip155) in flagtests {
        let pool = setup_new_tx_pool(hs, eip155);
        // `reflect.TypeOf(types.EIP155Signer{}) == reflect.TypeOf(pool.signer)`: the EIP155
        // signer is the one with a chain id.
        assert!(pool.signer.chain_id().is_some(), "{name}: the pool should have an EIP155 signer");
    }
}

#[test]
fn test_homestead_signer_on_tx_pool() {
    let flagtests = [("hsnileip155nil", None, None), ("hs0eip155nil", Some(0), None), ("hs100eip155nil", Some(100), None)];
    for (name, hs, eip155) in flagtests {
        let pool = setup_new_tx_pool(hs, eip155);
        assert!(pool.signer.chain_id().is_none(), "{name}: the pool should have a Homestead signer");
    }
}


/// The callback subscriber of `subscribe_new_txs_event_fn` runs in the pool's reorg thread while
/// the event is sent, so it has already seen the transaction when `add_local` returns (the filter
/// API's event system relies on this: a poll right after `eth_sendTransaction` sees the hash).
#[test]
fn test_subscribe_new_txs_event_fn_runs_before_add_local_returns() {
    let (pool, key) = TestPool::setup();
    let tx = transaction(0, 100000, &key);
    let from = derive_sender(&tx);
    pool.add_balance(&from, 1_000_000);
    let seen: Arc<Mutex<Vec<Hash>>> = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let sub = pool
        .subscribe_new_txs_event_fn(move |ev| {
            s.lock().unwrap().extend(ev.txs.iter().map(|t| t.hash()));
        })
        .expect("subscription");
    assert_ok(pool.add_local(tx.clone()), "AddLocal");
    // read immediately, without waiting for any thread: the callback already ran
    assert_eq!(*seen.lock().unwrap(), vec![tx.hash()]);
    drop(sub);
}
