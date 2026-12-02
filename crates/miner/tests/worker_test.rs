//! Port of `miner/worker_test.go`.
//!
//! The hooks of the worker run on the worker thread (Go runs `newTaskHook`/`skipSealHook` on
//! the task goroutine); failures inside them are collected and asserted by the test thread.

use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ethash::Ethash, Engine};
use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::chain_makers::generate_chain;
use quorum_core::events::ChainSideEvent;
use quorum_core::genesis::{Genesis, GenesisAccount};
use quorum_core::tx_pool::{TxPool, TxPoolConfig};
use quorum_crypto::{create_address, generate_key, pubkey_to_address, PrivateKey};
use quorum_ethdb::rawdb::new_memory_database;
use quorum_ethdb::Database;
use quorum_miner::worker::{Task, Worker, INTERVAL_ADJUST_BIAS, INTERVAL_ADJUST_RATIO};
use quorum_miner::{Backend, Config, EngineSet};
use quorum_params::{ChainConfig, CliqueConfig, ALL_CLIQUE_PROTOCOL_CHANGES, ALL_ETHASH_PROTOCOL_CHANGES, GENESIS_GAS_LIMIT, TEST_CHAIN_CONFIG, TX_GAS};
use quorum_private::engine::{Feature, PrivacyGroup, PtmError, MULTIPLE_PRIVATE_STATES};
use quorum_types::{calc_uncle_hash, latest_signer, must_sign_new_tx, sign_tx, AccessListTx, Block, HomesteadSigner, LegacyTx, PrivateStateIdentifier, QuorumPrivateTxSigner, Transaction};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// testCode is the testing contract binary code which will initialises some variables in
/// constructor
const TEST_CODE: &str = "0x60806040527fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff0060005534801561003457600080fd5b5060fc806100436000396000f3fe6080604052348015600f57600080fd5b506004361060325760003560e01c80630c4dae8814603757806398a213cf146053575b600080fd5b603d607e565b6040518082815260200191505060405180910390f35b607c60048036036020811015606757600080fd5b81019080803590602001909291905050506084565b005b60005481565b806000819055507fe9e44f9f7da8c559de847a3232b57364adc0354f15a2cd8dc636d54396f9587a6000546040518082815260200191505060405180910390a15056fea265627a7a723058208ae31d9424f2d0bc2a3da1a5dd659db2d71ec322a17db8f87e19e209e3a1ff4a64736f6c634300050a0032";

/// testGas is the gas required for contract deployment.
const TEST_GAS: u64 = 144109;

struct Keys {
    bank_key: PrivateKey,
    bank_address: Address,
    user_address: Address,
}

static KEYS: LazyLock<Keys> = LazyLock::new(|| {
    let bank_key = generate_key();
    let bank_address = pubkey_to_address(&bank_key.public_key());
    let user_address = pubkey_to_address(&generate_key().public_key());
    Keys { bank_key, bank_address, user_address }
});

fn bank_funds() -> U256 {
    U256::from(1_000_000_000_000_000_000u64)
}

fn test_config() -> Config {
    Config { recommit: Duration::from_secs(1), gas_floor: GENESIS_GAS_LIMIT, gas_ceil: GENESIS_GAS_LIMIT, ..Config::default() }
}

fn test_tx_pool_config() -> TxPoolConfig {
    TxPoolConfig { journal: String::new(), ..TxPoolConfig::default() }
}

/// The Go tests share `params.TestChainConfig` for the ethash and the clique tests and set its
/// clique section in `init`.
fn clique_chain_config() -> ChainConfig {
    let mut c = (*TEST_CHAIN_CONFIG).clone();
    c.clique = Some(CliqueConfig { period: 10, epoch: 30000, ..Default::default() });
    c
}
fn ethash_chain_config() -> ChainConfig {
    clique_chain_config()
}

fn pending_txs() -> Vec<Arc<Transaction>> {
    let cfg = clique_chain_config();
    let signer = latest_signer(&cfg);
    vec![Arc::new(must_sign_new_tx(
        &KEYS.bank_key,
        &*signer,
        AccessListTx { chain_id: cfg.chain_id.unwrap(), nonce: 0, to: Some(KEYS.user_address), value: U256::from(1000u64), gas: TX_GAS, ..Default::default() },
    ))]
}

fn new_txs() -> Vec<Arc<Transaction>> {
    let cfg = clique_chain_config();
    let signer = latest_signer(&cfg);
    vec![Arc::new(must_sign_new_tx(&KEYS.bank_key, &*signer, LegacyTx { nonce: 1, to: Some(KEYS.user_address), value: U256::from(1000u64), gas: TX_GAS, ..Default::default() }))]
}

/// testWorkerBackend implements worker.Backend interfaces and wraps all information needed
/// during the testing.
struct TestWorkerBackend {
    db: Arc<dyn Database>,
    tx_pool: Arc<TxPool>,
    chain: Arc<BlockChain>,
    genesis: Genesis,
    uncle_block: Arc<Block>,
}

impl Backend for TestWorkerBackend {
    fn blockchain(&self) -> Arc<BlockChain> {
        self.chain.clone()
    }
    fn tx_pool(&self) -> Arc<TxPool> {
        self.tx_pool.clone()
    }
    fn chain_db(&self) -> Arc<dyn Database> {
        self.db.clone()
    }
}

#[derive(Clone)]
enum EngineKind {
    Clique(quorum_clique::Clique),
    Ethash,
}

fn new_test_worker_backend(chain_config: &Arc<ChainConfig>, engine: &Arc<dyn Engine>, kind: &EngineKind, db: Arc<dyn Database>, n: usize) -> TestWorkerBackend {
    let mut gspec = Genesis { config: Some((**chain_config).clone()), alloc: [(KEYS.bank_address, GenesisAccount { balance: bank_funds(), ..Default::default() })].into(), ..Default::default() };

    if let EngineKind::Clique(e) = kind {
        gspec.extra_data = vec![0u8; 32 + 20 + 65];
        gspec.extra_data[32..52].copy_from_slice(KEYS.bank_address.0.as_slice());
        e.authorize(
            KEYS.bank_address,
            Arc::new(|_addr, _mime, data| quorum_crypto::sign(quorum_common::keccak256(data).0.as_slice(), &KEYS.bank_key).map(|s| s.to_vec()).map_err(|e| quorum_consensus::Error::msg(e.to_string()))),
        );
    }
    let genesis = Arc::new(gspec.must_commit(&db));

    let chain = BlockChain::new(db.clone(), Some(CacheConfig { trie_dirty_disabled: true, ..Default::default() }), chain_config.clone(), engine.clone(), quorum_vm::Config::default(), None, None, None).unwrap();
    let tx_pool = TxPool::new(test_tx_pool_config(), chain_config.clone(), chain.clone());

    // Generate a small n-block chain and an uncle block for it
    if n > 0 {
        let (blocks, _) = generate_chain(Some(chain_config.clone()), &genesis, engine, &db, n, Some(&mut |_i, gen| gen.set_coinbase(KEYS.bank_address)));
        let (_, r) = chain.insert_chain(&blocks);
        r.unwrap_or_else(|e| panic!("failed to insert origin chain: {e}"));
    }
    let parent = if n > 0 { chain.get_block_by_hash(&chain.current_block().parent_hash()).unwrap() } else { genesis.clone() };
    let (blocks, _) = generate_chain(Some(chain_config.clone()), &parent, engine, &db, 1, Some(&mut |_i, gen| gen.set_coinbase(KEYS.user_address)));

    TestWorkerBackend { db, chain, tx_pool, genesis: gspec, uncle_block: blocks[0].clone() }
}

impl TestWorkerBackend {
    fn new_random_uncle(&self) -> Arc<Block> {
        let cur = self.chain.current_block();
        let parent = if cur.number_u64() == 0 { self.chain.genesis() } else { self.chain.get_block_by_hash(&cur.parent_hash()).unwrap() };
        let addr = pubkey_to_address(&generate_key().public_key());
        let (blocks, _) = generate_chain(Some(self.chain.config().clone()), &parent, self.chain.engine(), &self.db, 1, Some(&mut |_i, gen| gen.set_coinbase(addr)));
        blocks[0].clone()
    }

    fn new_random_tx(&self, creation: bool, private: bool) -> Arc<Transaction> {
        let tx = if creation {
            Transaction::new_contract_creation(self.tx_pool.nonce(&KEYS.bank_address), U256::ZERO, TEST_GAS, U256::ZERO, quorum_common::hexutil::decode(TEST_CODE).unwrap())
        } else {
            Transaction::new_transaction(self.tx_pool.nonce(&KEYS.bank_address), KEYS.user_address, U256::from(1000u64), TX_GAS, U256::ZERO, Vec::new())
        };
        let signed = if private { sign_tx(&tx, &QuorumPrivateTxSigner, &KEYS.bank_key) } else { sign_tx(&tx, &HomesteadSigner, &KEYS.bank_key) };
        Arc::new(signed.unwrap())
    }
}

fn new_test_worker(chain_config: ChainConfig, engine: Arc<dyn Engine>, kind: EngineKind, db: Arc<dyn Database>, blocks: usize) -> (Worker, TestWorkerBackend) {
    let chain_config = Arc::new(chain_config);
    let backend = new_test_worker_backend(&chain_config, &engine, &kind, db, blocks);
    let _ = backend.tx_pool.add_locals(pending_txs());
    let w = Worker::new(test_config(), chain_config, EngineSet::new(engine), &backend, None, false);
    w.set_etherbase(KEYS.bank_address);
    (w, backend)
}

fn clique_engine(cfg: &ChainConfig, db: &Arc<dyn Database>) -> (Arc<dyn Engine>, EngineKind) {
    let c = quorum_clique::Clique::new(cfg.clique.as_ref().unwrap(), db.clone());
    (Arc::new(c.clone()), EngineKind::Clique(c))
}

fn ethash_engine() -> (Arc<dyn Engine>, EngineKind) {
    (Ethash::new_faker(), EngineKind::Ethash)
}

/// Failures inside the hooks, which run on the worker thread.
type Errors = Arc<Mutex<Vec<String>>>;

fn check_errors(e: &Errors) {
    let e = e.lock().unwrap();
    assert!(e.is_empty(), "{}", e.join("; "));
}

const THREE_SECONDS: Duration = Duration::from_secs(3);

// -------------------------------------------------------------------------------------------

#[test]
fn generate_block_and_import_ethash() {
    test_generate_block_and_import(false);
}

#[test]
fn generate_block_and_import_clique() {
    test_generate_block_and_import(true);
}

fn test_generate_block_and_import(is_clique: bool) {
    let db = new_memory_database();
    let (chain_config, (engine, kind)) = if is_clique {
        let mut c = (*ALL_CLIQUE_PROTOCOL_CHANGES).clone();
        c.clique = Some(CliqueConfig { period: 1, epoch: 30000, ..Default::default() });
        let e = clique_engine(&c, &db);
        (c, e)
    } else {
        ((*ALL_ETHASH_PROTOCOL_CHANGES).clone(), ethash_engine())
    };

    let (w, b) = new_test_worker(chain_config, engine.clone(), kind, db, 0);

    // This test chain imports the mined blocks.
    let db2 = new_memory_database();
    b.genesis.must_commit(&db2);
    let chain = BlockChain::new(db2, None, b.chain.config().clone(), engine, quorum_vm::Config::default(), None, None, None).unwrap();

    // Ignore empty commit here for less noise.
    w.hooks().write().unwrap().skip_seal = Some(Box::new(|task: &Task| task.receipts.is_empty()));

    // Wait for mined blocks.
    let (sub, subscription) = w.mined_block_feed().subscribe();

    // Start mining!
    w.start();

    for _ in 0..5 {
        let _ = b.tx_pool.add_local(b.new_random_tx(true, false));
        let _ = b.tx_pool.add_local(b.new_random_tx(false, false));
        w.post_side_block(ChainSideEvent { block: b.new_random_uncle() });
        w.post_side_block(ChainSideEvent { block: b.new_random_uncle() });

        match sub.recv_timeout(THREE_SECONDS) {
            // Worker needs 1s to include new changes.
            Ok(ev) => {
                let (_, r) = chain.insert_chain(&[ev.block.clone()]);
                r.unwrap_or_else(|e| panic!("failed to insert new mined block {}: {}", ev.block.number_u64(), e));
            }
            Err(_) => panic!("timeout"),
        }
    }
    subscription.unsubscribe();
    w.close();
    chain.stop();
}

#[test]
fn empty_work_ethash() {
    let (engine, kind) = ethash_engine();
    test_empty_work(ethash_chain_config(), engine, kind, new_memory_database());
}

#[test]
fn empty_work_clique() {
    let cfg = clique_chain_config();
    let db = new_memory_database();
    let (engine, kind) = clique_engine(&cfg, &db);
    test_empty_work(cfg, engine, kind, new_memory_database());
}

fn test_empty_work(chain_config: ChainConfig, engine: Arc<dyn Engine>, kind: EngineKind, db: Arc<dyn Database>) {
    let (w, _b) = new_test_worker(chain_config, engine.clone(), kind, db, 0);

    let task_index = Arc::new(AtomicU32::new(0));
    let (task_tx, task_rx) = channel::<()>();
    let errors: Errors = Arc::default();
    let task_tx = Mutex::new(task_tx);
    {
        let (task_index, errors) = (task_index.clone(), errors.clone());
        let mut hooks = w.hooks().write().unwrap();
        hooks.new_task = Some(Box::new(move |task: &Task| {
            if task.block.number_u64() == 1 {
                let index = task_index.load(Ordering::SeqCst);
                // The first empty work without any txs included
                let (receipt_len, balance) = if index == 1 {
                    // The second full work with 1 tx included
                    (1, U256::from(1000u64))
                } else {
                    (0, U256::ZERO)
                };
                if task.receipts.len() != receipt_len {
                    errors.lock().unwrap().push(format!("receipt number mismatch: have {}, want {}", task.receipts.len(), receipt_len));
                }
                let have = task.state.get_balance(&KEYS.user_address);
                if have != balance {
                    errors.lock().unwrap().push(format!("account balance mismatch: have {have}, want {balance}"));
                }
                task_index.fetch_add(1, Ordering::SeqCst);
                let _ = task_tx.lock().unwrap().send(());
            }
        }));
        hooks.skip_seal = Some(Box::new(|_| true));
        hooks.full_task = Some(Box::new(|| std::thread::sleep(Duration::from_millis(100))));
    }
    w.start(); // Start mining!
    for _ in 0..2 {
        assert!(task_rx.recv_timeout(THREE_SECONDS).is_ok(), "new task timeout");
    }
    check_errors(&errors);
    w.close();
    let _ = engine.close();
}

#[test]
fn stream_uncle_block() {
    let (engine, kind) = ethash_engine();
    let (w, b) = new_test_worker(ethash_chain_config(), engine.clone(), kind, new_memory_database(), 1);

    let (task_tx, task_rx) = channel::<()>();
    let task_tx = Mutex::new(task_tx);
    let task_index = Arc::new(AtomicU32::new(0));
    let errors: Errors = Arc::default();
    {
        let (task_index, errors) = (task_index.clone(), errors.clone());
        let uncle_header = b.uncle_block.header();
        let mut hooks = w.hooks().write().unwrap();
        hooks.new_task = Some(Box::new(move |task: &Task| {
            if task.block.number_u64() == 2 {
                // The first task is an empty task, the second one has 1 pending tx, the third
                // one has 1 tx and 1 uncle.
                if task_index.load(Ordering::SeqCst) == 2 {
                    let have = task.block.header().uncle_hash;
                    let want = calc_uncle_hash(&[uncle_header.clone()]);
                    if have != want {
                        errors.lock().unwrap().push(format!("uncle hash mismatch: have {have:?}, want {want:?}"));
                    }
                }
                let _ = task_tx.lock().unwrap().send(());
                task_index.fetch_add(1, Ordering::SeqCst);
            }
        }));
        hooks.skip_seal = Some(Box::new(|_| true));
        hooks.full_task = Some(Box::new(|| std::thread::sleep(Duration::from_millis(100))));
    }
    w.start();

    for _ in 0..2 {
        assert!(task_rx.recv_timeout(Duration::from_secs(1)).is_ok(), "new task timeout");
    }

    w.post_side_block(ChainSideEvent { block: b.uncle_block.clone() });

    assert!(task_rx.recv_timeout(Duration::from_secs(1)).is_ok(), "new task timeout");
    check_errors(&errors);
    w.close();
    let _ = engine.close();
}

#[test]
fn regenerate_mining_block_ethash() {
    let (engine, kind) = ethash_engine();
    test_regenerate_mining_block(ethash_chain_config(), engine, kind, new_memory_database());
}

#[test]
fn regenerate_mining_block_clique() {
    let cfg = clique_chain_config();
    let db = new_memory_database();
    let (engine, kind) = clique_engine(&cfg, &db);
    test_regenerate_mining_block(cfg, engine, kind, new_memory_database());
}

fn test_regenerate_mining_block(chain_config: ChainConfig, engine: Arc<dyn Engine>, kind: EngineKind, db: Arc<dyn Database>) {
    let (w, b) = new_test_worker(chain_config, engine.clone(), kind, db, 0);

    let (task_tx, task_rx) = channel::<()>();
    let task_tx = Mutex::new(task_tx);
    let task_index = Arc::new(AtomicU32::new(0));
    let errors: Errors = Arc::default();
    {
        let (task_index, errors) = (task_index.clone(), errors.clone());
        let mut hooks = w.hooks().write().unwrap();
        hooks.new_task = Some(Box::new(move |task: &Task| {
            if task.block.number_u64() == 1 {
                // The first task is an empty task, the second one has 1 pending tx, the third
                // one has 2 txs
                if task_index.load(Ordering::SeqCst) == 2 {
                    let (receipt_len, balance) = (2, U256::from(2000u64));
                    if task.receipts.len() != receipt_len {
                        errors.lock().unwrap().push(format!("receipt number mismatch: have {}, want {}", task.receipts.len(), receipt_len));
                    }
                    let have = task.state.get_balance(&KEYS.user_address);
                    if have != balance {
                        errors.lock().unwrap().push(format!("account balance mismatch: have {have}, want {balance}"));
                    }
                }
                let _ = task_tx.lock().unwrap().send(());
                task_index.fetch_add(1, Ordering::SeqCst);
            }
        }));
        hooks.skip_seal = Some(Box::new(|_| true));
        hooks.full_task = Some(Box::new(|| std::thread::sleep(Duration::from_millis(100))));
    }

    w.start();
    // Ignore the first two works
    for _ in 0..2 {
        assert!(task_rx.recv_timeout(Duration::from_secs(1)).is_ok(), "new task timeout");
    }
    let _ = b.tx_pool.add_locals(new_txs());
    std::thread::sleep(Duration::from_secs(1));

    assert!(task_rx.recv_timeout(Duration::from_secs(1)).is_ok(), "new task timeout");
    check_errors(&errors);
    w.close();
    let _ = engine.close();
}

#[test]
fn adjust_interval_ethash() {
    let (engine, kind) = ethash_engine();
    test_adjust_interval(ethash_chain_config(), engine, kind, new_memory_database());
}

#[test]
fn adjust_interval_clique() {
    let cfg = clique_chain_config();
    let db = new_memory_database();
    let (engine, kind) = clique_engine(&cfg, &db);
    test_adjust_interval(cfg, engine, kind, new_memory_database());
}

fn test_adjust_interval(chain_config: ChainConfig, engine: Arc<dyn Engine>, kind: EngineKind, db: Arc<dyn Database>) {
    let (w, _b) = new_test_worker(chain_config, engine.clone(), kind, db, 0);

    let errors: Errors = Arc::default();
    let start = Arc::new(AtomicU32::new(0));
    let (progress_tx, progress_rx) = channel::<()>();
    let progress_tx = Mutex::new(progress_tx);
    {
        let (errors, start) = (errors.clone(), start.clone());
        let result: Mutex<Vec<f64>> = Mutex::new(Vec::with_capacity(10));
        let index = Mutex::new(0usize);
        let mut hooks = w.hooks().write().unwrap();
        hooks.skip_seal = Some(Box::new(|_| true));
        hooks.full_task = Some(Box::new(|| std::thread::sleep(Duration::from_millis(100))));
        hooks.resubmit = Some(Box::new(move |min_interval: Duration, recommit_interval: Duration| {
            // Short circuit if interval checking hasn't started.
            if start.load(Ordering::SeqCst) == 0 {
                return;
            }
            let mut index = index.lock().unwrap();
            let mut result = result.lock().unwrap();
            let (want_min, want_recommit) = match *index {
                0 => (Duration::from_secs(3), Duration::from_secs(3)),
                1 => {
                    let origin = Duration::from_secs(3).as_nanos() as f64;
                    let estimate = origin * (1.0 - INTERVAL_ADJUST_RATIO) + INTERVAL_ADJUST_RATIO * (origin / 0.8 + INTERVAL_ADJUST_BIAS);
                    (Duration::from_secs(3), Duration::from_nanos(estimate as u64))
                }
                2 => {
                    let estimate = result[*index - 1];
                    let min = Duration::from_secs(3).as_nanos() as f64;
                    let estimate = estimate * (1.0 - INTERVAL_ADJUST_RATIO) + INTERVAL_ADJUST_RATIO * (min - INTERVAL_ADJUST_BIAS);
                    (Duration::from_secs(3), Duration::from_nanos(estimate as u64))
                }
                3 => (Duration::from_secs(1), Duration::from_secs(1)),
                _ => (min_interval, recommit_interval),
            };
            // Check interval
            if min_interval != want_min {
                errors.lock().unwrap().push(format!("resubmit min interval mismatch: have {min_interval:?}, want {want_min:?}"));
            }
            if recommit_interval != want_recommit {
                errors.lock().unwrap().push(format!("resubmit interval mismatch: have {recommit_interval:?}, want {want_recommit:?}"));
            }
            result.push(recommit_interval.as_nanos() as f64);
            *index += 1;
            let _ = progress_tx.lock().unwrap().send(());
        }));
    }
    w.start();

    std::thread::sleep(Duration::from_secs(1)); // Ensure two tasks have been summitted due to start opt
    start.store(1, Ordering::SeqCst);

    let wait = || match progress_rx.recv_timeout(Duration::from_secs(1)) {
        Ok(()) => {}
        Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => panic!("interval reset timeout"),
    };

    w.set_recommit_interval(Duration::from_secs(3));
    wait();

    w.post_resubmit_adjust(0.8, true);
    wait();

    w.post_resubmit_adjust(0.0, false);
    wait();

    w.set_recommit_interval(Duration::from_millis(500));
    wait();
    check_errors(&errors);
    w.close();
    let _ = engine.close();
}

// ------------------------------------------------------------------------------ private

/// The Go tests replace the global `private.P`; they must not overlap.
static PRIVATE_LOCK: Mutex<()> = Mutex::new(());

fn psi_group(id: &str, name: &str, description: &str, member: &str) -> PrivacyGroup {
    use base64::Engine as _;
    PrivacyGroup {
        type_: "RESIDENT".into(),
        name: name.into(),
        privacy_group_id: base64::engine::general_purpose::STANDARD.encode(id.as_bytes()),
        description: description.into(),
        from: String::new(),
        members: Some(vec![member.to_string()]),
    }
}

/// `private.NewMockPrivateTransactionManager`: `Receive` answers the registered payloads (the
/// private transactions of the test carry the contract code as their payload hash).
#[derive(Default)]
struct MockPtm {
    mps: bool,
    groups: Vec<PrivacyGroup>,
    /// payload hash -> (participants, payload); `None`: any hash answers `any`
    receive: Mutex<HashMap<quorum_common::EncryptedPayloadHash, (Vec<String>, Vec<u8>)>>,
    any: Mutex<Option<(Vec<String>, Vec<u8>)>>,
}

impl MockPtm {
    fn expect_receive(&self, hash: quorum_common::EncryptedPayloadHash, to: &[&str], payload: Vec<u8>) {
        self.receive.lock().unwrap().insert(hash, (to.iter().map(|s| s.to_string()).collect(), payload));
    }
}

impl quorum_private::PrivateTransactionManager for MockPtm {
    fn name(&self) -> String {
        "mock".into()
    }
    fn has_feature(&self, f: Feature) -> bool {
        self.mps && f == MULTIPLE_PRIVATE_STATES
    }
    fn send(&self, _d: &[u8], _f: &str, _t: &[String], _e: &quorum_private::engine::ExtraMetadata) -> Result<(String, Vec<String>, quorum_common::EncryptedPayloadHash), PtmError> {
        unimplemented!()
    }
    fn store_raw(&self, _d: &[u8], _f: &str) -> Result<quorum_common::EncryptedPayloadHash, PtmError> {
        unimplemented!()
    }
    fn send_signed_tx(&self, _d: &quorum_common::EncryptedPayloadHash, _t: &[String], _e: &quorum_private::engine::ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        unimplemented!()
    }
    fn receive(&self, data: &quorum_common::EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<quorum_private::engine::ExtraMetadata>), PtmError> {
        if let Some((to, payload)) = self.receive.lock().unwrap().get(data) {
            return Ok((String::new(), to.clone(), Some(payload.clone()), None));
        }
        if let Some((to, payload)) = self.any.lock().unwrap().clone() {
            return Ok((String::new(), to, Some(payload), None));
        }
        Err(PtmError::new("unexpected call to Receive"))
    }
    fn receive_raw(&self, _d: &quorum_common::EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<quorum_private::engine::ExtraMetadata>), PtmError> {
        unimplemented!()
    }
    fn is_sender(&self, _t: &quorum_common::EncryptedPayloadHash) -> Result<bool, PtmError> {
        unimplemented!()
    }
    fn get_participants(&self, _t: &quorum_common::EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        unimplemented!()
    }
    fn get_mandatory(&self, _t: &quorum_common::EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        unimplemented!()
    }
    fn encrypt_payload(&self, _d: &[u8], _f: &str, _t: &[String], _e: &quorum_private::engine::ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        unimplemented!()
    }
    fn decrypt_payload(&self, _p: &quorum_common::DecryptRequest) -> Result<(Vec<u8>, quorum_private::engine::ExtraMetadata), PtmError> {
        unimplemented!()
    }
    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        Ok(self.groups.clone())
    }
}

/// Restores the global PTM when the test ends.
struct RestoreP(Option<Arc<dyn quorum_private::PrivateTransactionManager>>);
impl Drop for RestoreP {
    fn drop(&mut self) {
        quorum_private::set_p(self.0.take());
    }
}

fn private_clique_config(is_mps: bool) -> ChainConfig {
    let mut c = (*ALL_CLIQUE_PROTOCOL_CHANGES).clone();
    // the earlier tests of the Go suite leave the period of the shared config at 1
    c.clique = Some(CliqueConfig { period: 1, epoch: 30000, ..Default::default() });
    c.is_quorum = true;
    c.is_mps = is_mps;
    c
}

fn payload_hash(tx: &Transaction) -> quorum_common::EncryptedPayloadHash {
    quorum_common::bytes_to_encrypted_payload_hash(&tx.data())
}

#[test]
fn private_psmr_state_created() {
    let _g = PRIVATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let psi = |s: &str| PrivateStateIdentifier(s.to_string());

    let mockptm = Arc::new(MockPtm {
        mps: true,
        groups: vec![psi_group("psi1", "psi1", "Resident Group 1", "psi1"), psi_group("psi2", "psi2", "Resident Group 2", "psi2")],
        ..Default::default()
    });
    let _restore = RestoreP(quorum_private::p());
    quorum_private::set_p(Some(mockptm.clone()));

    let db = new_memory_database();
    let chain_config = private_clique_config(true);
    let (engine, kind) = clique_engine(&chain_config, &db);
    let (w, b) = new_test_worker(chain_config, engine, kind, db, 0);

    let (sub, _subscription) = w.mined_block_feed().subscribe();
    w.start(); // Start mining!

    // Ignore first 2 commits caused by start operation
    let (ignored_tx, ignored_rx) = channel::<()>();
    let ignored_tx = Mutex::new(ignored_tx);
    w.hooks().write().unwrap().skip_seal = Some(Box::new(move |_| {
        let _ = ignored_tx.lock().unwrap().send(());
        true
    }));
    for _ in 0..2 {
        assert!(ignored_rx.recv_timeout(THREE_SECONDS).is_ok(), "timeout");
    }

    // Ignore empty commit here for less noise
    w.hooks().write().unwrap().skip_seal = Some(Box::new(|task: &Task| task.receipts.is_empty()));
    let code = quorum_common::hexutil::decode(TEST_CODE).unwrap();
    for _ in 0..5 {
        let random_private_tx = b.new_random_tx(true, true);
        mockptm.expect_receive(payload_hash(&random_private_tx), &["psi1", "psi2"], code.clone());
        mockptm.expect_receive(quorum_common::EncryptedPayloadHash::default(), &[], quorum_common::EncryptedPayloadHash::default().0.as_slice().to_vec());
        let expected_contract_address = create_address(random_private_tx.from(), random_private_tx.nonce());
        let _ = b.tx_pool.add_local(random_private_tx.clone());
        let blk = sub.recv_timeout(THREE_SECONDS).unwrap_or_else(|_| panic!("timeout")).block;
        // check if the tx is present
        if !blk.transactions().iter().any(|t| t.hash() == random_private_tx.hash()) {
            continue;
        }

        let latest_block_root = b.chain.current_block().root();
        let state_at = |name: &str| b.chain.state_at_psi(&latest_block_root, &quorum_types::to_private_state_identifier(name));
        let (_, priv_db) = state_at("empty").unwrap();
        assert!(priv_db.exist(&expected_contract_address));
        assert_eq!(priv_db.get_code_size(&expected_contract_address), 0);
        // contract should exist on both psi states and not be empty
        for name in ["psi1", "psi2"] {
            let (_, priv_db) = state_at(name).unwrap();
            assert!(priv_db.exist(&expected_contract_address), "{name}");
            assert!(!priv_db.empty(&expected_contract_address), "{name}");
            assert_ne!(priv_db.get_code_size(&expected_contract_address), 0, "{name}");
        }
        // contract should exist on random state (delegated to emptystate) but no contract code
        let (_, priv_db) = state_at("other").unwrap();
        assert!(priv_db.exist(&expected_contract_address));
        assert_eq!(priv_db.get_code_size(&expected_contract_address), 0);
    }

    let (logs_rx, _logs_sub) = b.chain.subscribe_logs_event().unwrap();

    let logs_contract_data = "6080604052348015600f57600080fd5b507f24ec1d3ff24c2f6ff210738839dbc339cd45a5294d85c79361016243157aae7b60405160405180910390a1603e8060496000396000f3fe6080604052600080fdfea265627a7a72315820937805cb4f2481262ad95d420ab93220f11ceaea518c7ccf119fc2c58f58050d64736f6c63430005110032";
    let tx = Transaction::new_contract_creation(b.tx_pool.nonce(&KEYS.bank_address), U256::ZERO, 470000, U256::ZERO, quorum_common::hexutil::from_hex_lossy(logs_contract_data));
    let tx = Arc::new(sign_tx(&tx, &QuorumPrivateTxSigner, &KEYS.bank_key).unwrap());

    mockptm.expect_receive(payload_hash(&tx), &["psi1", "psi2"], quorum_common::hexutil::from_hex_lossy(logs_contract_data));

    let _ = b.tx_pool.add_local(tx);

    let logs = logs_rx.recv_timeout(THREE_SECONDS).unwrap_or_else(|_| panic!("timeout"));
    assert_eq!(logs.len(), 2);
    let psis = [logs[0].psi.clone(), logs[1].psi.clone()];
    assert!(psis.contains(&psi("psi1")));
    assert!(psis.contains(&psi("psi2")));
    w.close();
}

#[test]
fn private_legacy_state_created() {
    let _g = PRIVATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let mockptm = Arc::new(MockPtm::default());
    let _restore = RestoreP(quorum_private::p());
    quorum_private::set_p(Some(mockptm.clone()));

    let db = new_memory_database();
    let chain_config = private_clique_config(false);
    let (engine, kind) = clique_engine(&chain_config, &db);
    let (w, b) = new_test_worker(chain_config, engine, kind, db, 0);

    let (sub, _subscription) = w.mined_block_feed().subscribe();
    w.start(); // Start mining!

    // Ignore first 2 commits caused by start operation
    let (ignored_tx, ignored_rx) = channel::<()>();
    let ignored_tx = Mutex::new(ignored_tx);
    w.hooks().write().unwrap().skip_seal = Some(Box::new(move |_| {
        let _ = ignored_tx.lock().unwrap().send(());
        true
    }));
    for _ in 0..2 {
        assert!(ignored_rx.recv_timeout(THREE_SECONDS).is_ok(), "timeout");
    }

    // Ignore empty commit here for less noise
    w.hooks().write().unwrap().skip_seal = Some(Box::new(|task: &Task| task.receipts.is_empty()));
    for _ in 0..5 {
        *mockptm.any.lock().unwrap() = Some((vec![], quorum_common::hexutil::decode(TEST_CODE).unwrap()));
        let random_private_tx = b.new_random_tx(true, true);
        let expected_contract_address = create_address(random_private_tx.from(), random_private_tx.nonce());
        let _ = b.tx_pool.add_local(random_private_tx.clone());
        let blk = sub.recv_timeout(THREE_SECONDS).unwrap_or_else(|_| panic!("timeout")).block;
        // check if the tx is present
        if !blk.transactions().iter().any(|t| t.hash() == random_private_tx.hash()) {
            continue;
        }

        let latest_block_root = b.chain.current_block().root();
        // contract exists on default state
        let (_, priv_db) = b.chain.state_at_psi(&latest_block_root, &PrivateStateIdentifier::default_psi()).unwrap();
        assert!(priv_db.exist(&expected_contract_address));
        assert_ne!(priv_db.get_code_size(&expected_contract_address), 0);
        // only "private" state on legacy psm
        let r = b.chain.state_at_psi(&latest_block_root, &quorum_types::to_private_state_identifier("other"));
        assert!(r.is_err(), "Only the 'private' psi is supported by the default private state manager");
    }
    w.close();
}

#[allow(dead_code)]
fn unused(_: Hash) {}
