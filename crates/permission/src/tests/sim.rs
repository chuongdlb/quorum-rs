//! The test chain: a real in-memory [`BlockChain`] with a simulated backend over it that works like
//! Go's `backends.SimulatedBackendFrom(ethereum)` (`accounts/abi/bind/backends/simulated.go`):
//!
//! * `send_transaction` executes the transaction on top of the pending block (a block of the
//!   transactions sent since the last commit) but does not insert anything into the chain;
//! * reads at `pending` see that block's state, reads at `latest` the chain head;
//! * [`SimBackend::commit`] inserts the pending block: only then do the chain head and the log
//!   subscriptions move.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quorum_accounts::abi::bind::{ContractCaller, ContractFilterer, ContractTransactor, PendingContractCaller};
use quorum_accounts::abi::bind::{BindError, PrivateTxArgs};
use quorum_accounts::ethereum::{CallMsg, FilterQuery};
use quorum_accounts::event::Subscription;
use quorum_accounts::keystore::KeyStore;
use quorum_accounts::{Account, Backend as WalletBackend, Config as ManagerConfig, Manager};
use quorum_common::hexutil::{Big, Uint64};
use quorum_common::{Address, Bytes, EncryptedPayloadHash, Hash, U256};
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::blockchain::BlockChain;
use quorum_core::chain_makers::generate_chain;
use quorum_core::genesis::{Genesis, GenesisAccount};
use quorum_crypto::PrivateKey;
use quorum_ethapi::args::CallArgs;
use quorum_ethapi::backend::Backend as ApiBackend;
use quorum_ethapi::chain_backend::{ChainBackend, ChainBackendConfig, PendingProvider};
use quorum_ethapi::eth_api::PublicBlockChainApi;
use quorum_ethdb::rawdb::new_memory_database;
use quorum_ethdb::Database;
use quorum_params::ChainConfig;
use quorum_rpc::types::{LATEST_BLOCK_NUMBER, PENDING_BLOCK_NUMBER};
use quorum_rpc::{BlockNumberOrHash, CallContext, Context};
use quorum_types::{Block, Log, Receipt, Transaction};
use quorum_vm::Config as VmConfig;

use crate::config::PeerControl;
use crate::node::{PermissionNode, Stop};

fn bind_err(s: impl ToString) -> BindError {
    BindError(s.to_string())
}

/// The pending block of the simulated backend and the transactions in it.
struct Pending {
    block: Arc<Block>,
    txs: Vec<Arc<Transaction>>,
}

struct LogSub {
    id: u64,
    query: FilterQuery,
    sink: SyncSender<Log>,
}

struct Subs {
    next: u64,
    subs: Vec<LogSub>,
}

/// Go `SimulatedBackend` over a chain that the test owns.
pub struct SimBackend {
    pub chain: Arc<BlockChain>,
    db: Arc<dyn Database>,
    engine: Arc<dyn Engine>,
    api: PublicBlockChainApi,
    pending: Mutex<Pending>,
    /// serialises `send_transaction` and `commit` (Go's `b.mu`); reads do not take it, since the
    /// permission hook of a block that is being built reads through this backend
    send_mu: Mutex<()>,
    view: Arc<Mutex<Option<Arc<Block>>>>,
    subs: Arc<Mutex<Subs>>,
    /// the number of log batches the forwarder has handed to the subscriptions (tests wait on it)
    delivered: Arc<std::sync::atomic::AtomicU64>,
    _forwarder: Arc<std::sync::atomic::AtomicBool>,
}

struct PendingView {
    chain: Arc<BlockChain>,
    block: Arc<Mutex<Option<Arc<Block>>>>,
}

impl PendingProvider for PendingView {
    fn pending_block(&self) -> Option<Arc<Block>> {
        self.block.lock().unwrap().clone()
    }

    fn pending(&self, psi: &quorum_types::PrivateStateIdentifier) -> Option<(Arc<Block>, Rc<quorum_state::StateDb>, Rc<quorum_state::StateDb>)> {
        let block = self.block.lock().unwrap().clone()?;
        let (state, private) = self.chain.state_at_psi(&block.root(), psi).ok()?;
        Some((block, state, private))
    }

    fn subscribe_pending_logs_event(&self) -> Option<quorum_ethapi::backend::Sub<Vec<Log>>> {
        None
    }
}

impl SimBackend {
    pub fn new(chain: Arc<BlockChain>, db: Arc<dyn Database>, engine: Arc<dyn Engine>, am: Arc<Manager>) -> Arc<SimBackend> {
        let pending_block: Arc<Mutex<Option<Arc<Block>>>> = Arc::new(Mutex::new(Some(chain.current_block())));
        let view = Arc::new(PendingView { chain: chain.clone(), block: pending_block.clone() });
        let backend = ChainBackend::new(chain.clone(), db.clone(), am, ChainBackendConfig::default()).with_pending(view);
        let api = PublicBlockChainApi::new(Arc::new(backend) as Arc<dyn ApiBackend>);
        let head = chain.current_block();
        let sb = Arc::new(SimBackend {
            chain: chain.clone(),
            db,
            engine,
            api,
            pending: Mutex::new(Pending { block: head, txs: vec![] }),
            send_mu: Mutex::new(()),
            view: pending_block.clone(),
            subs: Arc::new(Mutex::new(Subs { next: 0, subs: vec![] })),
            delivered: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            _forwarder: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        sb.start_forwarder();
        sb.rollback();
        sb
    }

    /// delivers the logs of the blocks the chain inserts to the subscriptions (the event system
    /// of the Go simulated backend)
    fn start_forwarder(&self) {
        let (rx, sub) = self.chain.subscribe_logs_event().expect("logs feed");
        let subs = self.subs.clone();
        let delivered = self.delivered.clone();
        std::thread::spawn(move || {
            let _sub = sub;
            loop {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(logs) => {
                        let targets: Vec<(u64, FilterQuery, SyncSender<Log>)> = subs.lock().unwrap().subs.iter().map(|s| (s.id, s.query.clone(), s.sink.clone())).collect();
                        for log in &logs {
                            for (_, q, sink) in &targets {
                                if matches(q, log) {
                                    let _ = sink.send(log.clone());
                                }
                            }
                        }
                        delivered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
    }

    /// `rollback`: a fresh pending block with no transactions
    fn rollback(&self) {
        let head = self.chain.current_block();
        let (blocks, _) = generate_chain(Some(self.chain.config().clone()), &head, &self.engine, &self.db, 1, None);
        let b = blocks[0].clone();
        *self.pending.lock().unwrap() = Pending { block: b.clone(), txs: vec![] };
        self.publish_pending(Some(b));
    }

    fn publish_pending(&self, b: Option<Arc<Block>>) {
        *self.view.lock().unwrap() = b;
    }

    /// `Commit`: imports all the pending transactions as a single block and starts a fresh new state.
    pub fn commit(&self) {
        let _g = self.send_mu.lock().unwrap();
        let block = self.pending.lock().unwrap().block.clone();
        let (_, r) = self.chain.insert_chain(&[block]);
        r.expect("commit: insert the pending block");
        self.rollback();
    }

    /// Waits until the log batches of all the blocks committed so far reached the subscriptions.
    pub fn wait_logs_delivered(&self, batches: u64) {
        let start = std::time::Instant::now();
        while self.delivered.load(std::sync::atomic::Ordering::SeqCst) < batches {
            assert!(start.elapsed() < Duration::from_secs(20), "log delivery timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn delivered(&self) -> u64 {
        self.delivered.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// the pending state (`b.pendingState`)
    fn pending_state(&self) -> Result<Rc<quorum_state::StateDb>, BindError> {
        let root = self.pending.lock().unwrap().block.root();
        let (s, _) = self.chain.state_at(&root).map_err(bind_err)?;
        Ok(s)
    }

    fn call_at(&self, call: &CallMsg, number: quorum_rpc::BlockNumber) -> Result<Vec<u8>, BindError> {
        let args = CallArgs {
            from: Some(call.from),
            to: call.to,
            gas: if call.gas == 0 { None } else { Some(Uint64(call.gas)) },
            gas_price: call.gas_price.map(|p| Big(num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, &p.to_be_bytes::<32>()))),
            value: call.value.map(|p| Big(num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, &p.to_be_bytes::<32>()))),
            data: Some(Bytes(call.data.clone())),
            access_list: None,
        };
        let out = self.api.call(&CallContext::background(), args, BlockNumberOrHash::with_number(number), None).map_err(bind_err)?;
        Ok(out.0)
    }
}

fn matches(q: &FilterQuery, log: &Log) -> bool {
    if !q.addresses.is_empty() && !q.addresses.contains(&log.address) {
        return false;
    }
    for (i, set) in q.topics.iter().enumerate() {
        if set.is_empty() {
            continue;
        }
        match log.topics.get(i) {
            Some(t) if set.contains(t) => {}
            _ => return false,
        }
    }
    true
}

impl ContractCaller for SimBackend {
    fn code_at(&self, _ctx: &Context, contract: &Address, _block: Option<&U256>) -> Result<Vec<u8>, BindError> {
        let (s, _) = self.chain.state().map_err(bind_err)?;
        Ok(s.get_code(contract).to_vec())
    }

    fn call_contract(&self, _ctx: &Context, call: &CallMsg, _block: Option<&U256>) -> Result<Vec<u8>, BindError> {
        self.call_at(call, LATEST_BLOCK_NUMBER)
    }

    fn as_pending(&self) -> Option<&dyn PendingContractCaller> {
        Some(self)
    }
}

impl PendingContractCaller for SimBackend {
    fn pending_code_at(&self, _ctx: &Context, contract: &Address) -> Result<Vec<u8>, BindError> {
        Ok(self.pending_state()?.get_code(contract).to_vec())
    }

    fn pending_call_contract(&self, _ctx: &Context, call: &CallMsg) -> Result<Vec<u8>, BindError> {
        self.call_at(call, PENDING_BLOCK_NUMBER)
    }
}

impl ContractTransactor for SimBackend {
    fn pending_code_at(&self, _ctx: &Context, account: &Address) -> Result<Vec<u8>, BindError> {
        Ok(self.pending_state()?.get_code(account).to_vec())
    }

    fn pending_nonce_at(&self, _ctx: &Context, account: &Address) -> Result<u64, BindError> {
        Ok(self.pending_state()?.get_nonce(account))
    }

    fn suggest_gas_price(&self, _ctx: &Context) -> Result<U256, BindError> {
        Ok(U256::from(1u64))
    }

    fn estimate_gas(&self, _ctx: &Context, call: &CallMsg) -> Result<u64, BindError> {
        // a generous constant; the permission service always passes a gas limit
        let _ = call;
        Ok(10_000_000)
    }

    fn send_transaction(&self, _ctx: &Context, tx: &Transaction, _args: &PrivateTxArgs) -> Result<(), BindError> {
        let _g = self.send_mu.lock().unwrap();
        // Check transaction validity.
        let head = self.chain.current_block();
        let sender = tx.from();
        let want = self.pending_state()?.get_nonce(&sender);
        assert_eq!(tx.nonce(), want, "invalid transaction nonce: got {}, want {}", tx.nonce(), want);
        // Include tx in chain.
        let mut all: Vec<Arc<Transaction>> = self.pending.lock().unwrap().txs.clone();
        all.push(Arc::new(tx.clone()));
        let chain = self.chain.clone();
        let txs = all.clone();
        let mut gen = move |_i: usize, g: &mut quorum_core::chain_makers::BlockGen| {
            for t in &txs {
                g.add_tx_with_chain(&chain, t.clone());
            }
        };
        let (blocks, _) = generate_chain(Some(self.chain.config().clone()), &head, &self.engine, &self.db, 1, Some(&mut gen));
        let b = blocks[0].clone();
        *self.pending.lock().unwrap() = Pending { block: b.clone(), txs: all };
        self.publish_pending(Some(b));
        Ok(())
    }

    fn prepare_private_transaction(&self, _data: &[u8], _private_from: &str) -> Result<EncryptedPayloadHash, BindError> {
        Ok(EncryptedPayloadHash::default())
    }

    fn distribute_transaction(&self, _ctx: &Context, tx: &Transaction, _args: &PrivateTxArgs) -> Result<String, BindError> {
        Ok(tx.hash().to_string())
    }
}

impl ContractFilterer for SimBackend {
    fn filter_logs(&self, _ctx: &Context, _query: &FilterQuery) -> Result<Vec<Log>, BindError> {
        Ok(vec![])
    }

    fn subscribe_filter_logs(&self, _ctx: &Context, query: &FilterQuery, ch: SyncSender<Log>) -> Result<Arc<dyn Subscription>, BindError> {
        let mut g = self.subs.lock().unwrap();
        let id = g.next;
        g.next += 1;
        g.subs.push(LogSub { id, query: query.clone(), sink: ch });
        Ok(Arc::new(SimSub { id, subs: self.subs.clone() }))
    }
}

struct SimSub {
    id: u64,
    subs: Arc<Mutex<Subs>>,
}

impl Subscription for SimSub {
    fn unsubscribe(&self) {
        self.subs.lock().unwrap().subs.retain(|s| s.id != self.id);
    }
}

/// A chain, a funded guardian account in a keystore, and the backend.
/// Serializes the tests that run a chain: the core permission hooks of the oracle tests are
/// process-global, and a chain of another test would call them.
pub struct ChainToken;

static CHAIN_BUSY: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());

impl ChainToken {
    fn acquire() -> ChainToken {
        let mut busy = CHAIN_BUSY.0.lock().unwrap_or_else(|e| e.into_inner());
        while *busy {
            busy = CHAIN_BUSY.1.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        *busy = true;
        ChainToken
    }
}

impl Drop for ChainToken {
    fn drop(&mut self) {
        *CHAIN_BUSY.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
        CHAIN_BUSY.1.notify_one();
    }
}

pub struct SimChain {
    pub _token: ChainToken,
    pub backend: Arc<SimBackend>,
    pub am: Arc<Manager>,
    pub guardian_key: PrivateKey,
    pub guardian: Address,
    pub chain_id: U256,
    pub dir: PathBuf,
}

impl Drop for SimChain {
    /// The scratch directory goes with the chain when the test succeeds (kept on a panic).
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Go's `eth.Config{Genesis: &core.Genesis{Config: params.AllEthashProtocolChanges, GasLimit: 10000000000,
/// Alloc: {guardian: 100000000000000}}}`; `tweak` lets a test adapt the chain configuration.
pub fn new_sim_chain(tweak: impl FnOnce(&mut ChainConfig)) -> SimChain {
    build_sim_chain(tweak, None, &[]).0
}

/// `new_sim_chain` with a fixed guardian key and more funded, unlocked accounts (the differential
/// oracle derives all keys from names so Go and Rust see the same addresses). Returns the chain
/// and the extra accounts' keys in the order given.
pub fn build_sim_chain(tweak: impl FnOnce(&mut ChainConfig), guardian: Option<PrivateKey>, extra: &[PrivateKey]) -> (SimChain, Vec<(PrivateKey, Address)>) {
    let token = ChainToken::acquire();
    let dir = std::env::temp_dir().join(format!("permission-test-{}-{:x}", std::process::id(), rand_u64()));
    std::fs::create_dir_all(&dir).unwrap();
    let ks = KeyStore::new_plaintext(dir.join("keystore").to_str().unwrap());
    let guardian_key = guardian.unwrap_or_else(quorum_crypto::generate_key);
    let acct = ks.import_ecdsa(&guardian_key, "foo").expect("import guardian");
    ks.timed_unlock(&acct, "foo", Duration::from_secs(0)).expect("unlock guardian");
    let guardian = acct.address;
    let mut alloc = BTreeMap::new();
    alloc.insert(guardian, GenesisAccount { balance: U256::from(100_000_000_000_000u64), ..Default::default() });
    let mut others = vec![];
    for k in extra {
        let a = ks.import_ecdsa(k, "foo").expect("import account");
        ks.timed_unlock(&a, "foo", Duration::from_secs(0)).expect("unlock account");
        alloc.insert(a.address, GenesisAccount { balance: U256::from(100_000_000_000_000u64), ..Default::default() });
        others.push((k.clone(), a.address));
    }
    let am = Arc::new(Manager::new(ManagerConfig { insecure_unlock_allowed: true }, vec![ks as Arc<dyn WalletBackend>]));

    let mut cfg = quorum_params::ALL_ETHASH_PROTOCOL_CHANGES.clone();
    tweak(&mut cfg);
    let chain_id = cfg.chain_id.unwrap_or(U256::from(1u64));
    let db = new_memory_database();
    let gspec = Genesis { config: Some(cfg.clone()), gas_limit: 10_000_000_000, alloc, ..Default::default() };
    gspec.must_commit(&db);
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    let chain = BlockChain::new(db.clone(), None, Arc::new(cfg), engine.clone(), VmConfig::default(), None, None, None).expect("new chain");
    let backend = SimBackend::new(chain, db, engine, am.clone());
    (SimChain { _token: token, backend, am, guardian_key, guardian, chain_id, dir }, others)
}

pub fn rand_u64() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    t ^ (N.fetch_add(1, Ordering::SeqCst) << 48)
}

/// The node of the permission service in the tests (`node.Node` and `eth.Ethereum` of Go's
/// `setup()`).
pub struct SimNode {
    pub sim: Arc<SimChain>,
    pub node_key: PrivateKey,
    pub static_nodes: Mutex<Vec<quorum_p2p::enode::Node>>,
    pub removed: Mutex<Vec<String>>,
    pub raft_removed: Mutex<Vec<String>>,
}

impl SimNode {
    pub fn new(sim: Arc<SimChain>) -> Arc<SimNode> {
        Arc::new(SimNode { sim, node_key: quorum_crypto::generate_key(), static_nodes: Mutex::new(vec![]), removed: Mutex::new(vec![]), raft_removed: Mutex::new(vec![]) })
    }
}

impl PeerControl for SimNode {
    fn has_p2p_server(&self) -> bool {
        // `node.New` of the Go test has a p2p server that was never started: RemovePeer is a no-op
        true
    }

    fn remove_peer(&self, node: &quorum_p2p::enode::Node) {
        self.removed.lock().unwrap().push(node.to_string());
    }

    fn remove_raft_peer(&self, enode_url: &str) -> Option<Result<(), String>> {
        self.raft_removed.lock().unwrap().push(enode_url.to_string());
        None
    }
}

impl PermissionNode for SimNode {
    fn data_dir(&self) -> PathBuf {
        self.sim.dir.clone()
    }

    fn node_key(&self) -> PrivateKey {
        self.node_key.clone()
    }

    fn static_nodes(&self) -> Vec<quorum_p2p::enode::Node> {
        self.static_nodes.lock().unwrap().clone()
    }

    fn wait_ready(&self, _stop: &Stop) -> bool {
        true
    }

    fn blockchain(&self) -> Arc<BlockChain> {
        self.sim.backend.chain.clone()
    }

    fn account_manager(&self) -> Arc<Manager> {
        self.sim.am.clone()
    }

    fn downloader_synchronising(&self) -> bool {
        false
    }

    fn contract_backend(&self) -> Result<Arc<dyn quorum_accounts::abi::bind::ContractBackend>, String> {
        Ok(self.sim.backend.clone())
    }
}

/// A random account (`getArbitraryAccount`).
pub fn arbitrary_account() -> Address {
    quorum_crypto::pubkey_to_address(&quorum_crypto::generate_key().public_key())
}

/// the guardian as an `Account`
pub fn account_of(a: Address) -> Account {
    Account { address: a, url: Default::default() }
}

#[allow(dead_code)]
fn _unused(_: &Receipt, _: Hash) {}
