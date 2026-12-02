//! Port of `core/state_transition_test.go` (the `ApplyMessage` privacy tests with a mock private
//! transaction manager and the two `TransitionDb` gas pool tests).
//!
//! Differences from Go: `private.P` is the global installed with
//! `private::set_private_transaction_manager`, the tests serialise on a lock (Go runs them
//! sequentially); the ABI packing is done by hand (selector `60fe47b1` for `set(uint256)`, one 32
//! byte word per constructor argument); `ApplyMessage` returns `Result<ExecutionResult, Error>`, so
//! for Go's "`assert.Error(err)` and `result.Failed()`" case only the error is checked.

use crate::error::Error;
use crate::evm::{can_transfer, new_evm_block_context, new_evm_tx_context, transfer};
use crate::gaspool::GasPool;
use crate::private::{self, ExtraMetadata, PrivateTransactionManager, Received};
use crate::state_transition::{apply_message, ExecutionResult, StateTransition};
use quorum_common::{Address, EncryptedPayloadHash, EncryptedPayloadHashes, Hash, U256};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::rawdb::new_memory_database;
use quorum_params::{ChainConfig, QUORUM_TEST_CHAIN_CONFIG};
use quorum_state::{Account, StateDatabase, StateDb};
use quorum_trie::{Database as TrieDatabase, SecureTrie, Trie};
use quorum_types::{
    Header, Message, PrivacyFlagType, PrivacyMetadata, Signer, SignerId, Transaction, PRIVACY_FLAG_PARTY_PROTECTION,
    PRIVACY_FLAG_STANDARD_PRIVATE, PRIVACY_FLAG_STATE_VALIDATION,
};
use quorum_vm::evm::{BlockContext, Evm, TxContext};
use quorum_vm::Config as VmConfig;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

const C1_BYTECODE: &str = "608060405234801561001057600080fd5b506040516020806105a88339810180604052602081101561003057600080fd5b81019080805190602001909291905050508060008190555050610550806100586000396000f3fe608060405260043610610051576000357c01000000000000000000000000000000000000000000000000000000009004806360fe47b1146100565780636d4ce63c146100a5578063d7139463146100d0575b600080fd5b34801561006257600080fd5b5061008f6004803603602081101561007957600080fd5b810190808035906020019092919050505061010b565b6040518082815260200191505060405180910390f35b3480156100b157600080fd5b506100ba61011e565b6040518082815260200191505060405180910390f35b3480156100dc57600080fd5b50610109600480360360208110156100f357600080fd5b8101908080359060200190929190505050610127565b005b6000816000819055506000549050919050565b60008054905090565b600030610132610212565b808273ffffffffffffffffffffffffffffffffffffffff1673ffffffffffffffffffffffffffffffffffffffff168152602001915050604051809103906000f080158015610184573d6000803e3d6000fd5b5090508073ffffffffffffffffffffffffffffffffffffffff166360fe47b1836040518263ffffffff167c010000000000000000000000000000000000000000000000000000000002815260040180828152602001915050600060405180830381600087803b1580156101f657600080fd5b505af115801561020a573d6000803e3d6000fd5b505050505050565b604051610302806102238339019056fe608060405234801561001057600080fd5b506040516020806103028339810180604052602081101561003057600080fd5b8101908080519060200190929190505050806000806101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff16021790555050610271806100916000396000f3fe608060405260043610610046576000357c01000000000000000000000000000000000000000000000000000000009004806360fe47b11461004b5780636d4ce63c14610086575b600080fd5b34801561005757600080fd5b506100846004803603602081101561006e57600080fd5b81019080803590602001909291905050506100b1565b005b34801561009257600080fd5b5061009b610180565b6040518082815260200191505060405180910390f35b6000809054906101000a900473ffffffffffffffffffffffffffffffffffffffff1673ffffffffffffffffffffffffffffffffffffffff166360fe47b1826040518263ffffffff167c010000000000000000000000000000000000000000000000000000000002815260040180828152602001915050602060405180830381600087803b15801561014157600080fd5b505af1158015610155573d6000803e3d6000fd5b505050506040513d602081101561016b57600080fd5b81019080805190602001909291905050505050565b60008060009054906101000a900473ffffffffffffffffffffffffffffffffffffffff1673ffffffffffffffffffffffffffffffffffffffff16636d4ce63c6040518163ffffffff167c010000000000000000000000000000000000000000000000000000000002815260040160206040518083038186803b15801561020557600080fd5b505afa158015610219573d6000803e3d6000fd5b505050506040513d602081101561022f57600080fd5b810190808051906020019092919050505090509056fea165627a7a72305820a537f4c360ce5c6f55523298e314e6456e5c3e02c170563751dfda37d3aeddb30029a165627a7a7230582060396bfff29d2dfc5a9f4216bfba5e24d031d54fd4b26ebebde1a26c59df0c1e0029";
const C2_BYTECODE: &str = "608060405234801561001057600080fd5b506040516020806102f58339810180604052602081101561003057600080fd5b8101908080519060200190929190505050806000806101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff16021790555050610264806100916000396000f3fe608060405234801561001057600080fd5b5060043610610053576000357c01000000000000000000000000000000000000000000000000000000009004806360fe47b1146100585780636d4ce63c14610086575b600080fd5b6100846004803603602081101561006e57600080fd5b81019080803590602001909291905050506100a4565b005b61008e610173565b6040518082815260200191505060405180910390f35b6000809054906101000a900473ffffffffffffffffffffffffffffffffffffffff1673ffffffffffffffffffffffffffffffffffffffff166360fe47b1826040518263ffffffff167c010000000000000000000000000000000000000000000000000000000002815260040180828152602001915050602060405180830381600087803b15801561013457600080fd5b505af1158015610148573d6000803e3d6000fd5b505050506040513d602081101561015e57600080fd5b81019080805190602001909291905050505050565b60008060009054906101000a900473ffffffffffffffffffffffffffffffffffffffff1673ffffffffffffffffffffffffffffffffffffffff16636d4ce63c6040518163ffffffff167c010000000000000000000000000000000000000000000000000000000002815260040160206040518083038186803b1580156101f857600080fd5b505afa15801561020c573d6000803e3d6000fd5b505050506040513d602081101561022257600080fd5b810190808051906020019092919050505090509056fea165627a7a72305820dd8a5dcf693e1969289c444a282d0684a9760bac26f1e4e0139d46821ec1979b0029";

/// `math.MaxUint64` as a privacy flag: "no privacy flag" (a standard private transaction from
/// before the privacy enhancements).
const NO_FLAG: PrivacyFlagType = PrivacyFlagType(u64::MAX);

const SELECTOR_SET: [u8; 4] = [0x60, 0xfe, 0x47, 0xb1];

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn word_u64(v: u64) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[24..].copy_from_slice(&v.to_be_bytes());
    w
}

fn word_addr(a: &Address) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[12..].copy_from_slice(&a.0);
    w
}

/// A contract of the tests (`contract`).
pub(crate) struct Contract {
    name: &'static str,
    bytecode: Vec<u8>,
}

pub(crate) enum Arg {
    Uint(u64),
    Addr(Address),
}

impl Contract {
    /// `create(args...)`: the bytecode followed by the packed constructor arguments.
    pub(crate) fn create(&self, args: &[Arg]) -> Vec<u8> {
        let mut out = self.bytecode.clone();
        for a in args {
            match a {
                Arg::Uint(v) => out.extend_from_slice(&word_u64(*v)),
                Arg::Addr(a) => out.extend_from_slice(&word_addr(a)),
            }
        }
        out
    }

    /// `set(value)`
    pub(crate) fn set(&self, value: u64) -> Vec<u8> {
        let mut out = SELECTOR_SET.to_vec();
        out.extend_from_slice(&word_u64(value));
        out
    }
}

pub(crate) fn c1() -> Contract {
    Contract { name: "c1", bytecode: hex(C1_BYTECODE) }
}

fn c2() -> Contract {
    Contract { name: "c2", bytecode: hex(C2_BYTECODE) }
}

fn signing_address() -> Address {
    Address::from_string("contract")
}

fn c1_acc_address() -> Address {
    quorum_vm::evm::create_address(&signing_address(), 0)
}

fn c2_acc_address() -> Address {
    quorum_vm::evm::create_address(&signing_address(), 1)
}

/// The contract storage trie root with the value stored in the first field (index 0).
fn storage_root_with(value: &[u8]) -> Hash {
    let db = TrieDatabase::new(Arc::new(MemoryDb::new()));
    let mut t = SecureTrie::new(Hash::ZERO, db).unwrap();
    let v = quorum_rlp::encode(quorum_common::bytes::trim_left_zeroes(value));
    t.update(&[0u8; 32], &v);
    t.hash()
}

fn val(n: u64) -> Vec<u8> {
    word_u64(n).to_vec()
}

/// `contractCodeHashes`: the contracts are deployed as public contracts to get the code hashes
/// (the bytecode includes the constructor, so it can't be hashed directly).
fn contract_code_hashes() -> (Hash, Hash) {
    static H: OnceLock<(Hash, Hash)> = OnceLock::new();
    *H.get_or_init(|| {
        let mut cfg = Cfg::new();
        let (c1, c2) = (c1(), c2());
        cfg.data = c1.create(&[Arg::Uint(42)]);
        let c1_address = create_public_contract(&mut cfg, &c1);
        let c1_code_hash = cfg.public_state.get_code_hash(&c1_address);
        cfg.nonce = 1;
        cfg.data = c2.create(&[Arg::Addr(c1_address)]);
        let c2_address = create_public_contract(&mut cfg, &c2);
        (c1_code_hash, cfg.public_state.get_code_hash(&c2_address))
    })
}

fn account_c1(value: u64) -> Account {
    Account { nonce: 1, balance: U256::ZERO, root: storage_root_with(&val(value)), code_hash: contract_code_hashes().0 .0.to_vec() }
}

fn account_c2_with_c1_address() -> Account {
    Account {
        nonce: 1,
        balance: U256::ZERO,
        root: storage_root_with(&word_addr(&c1_acc_address())),
        code_hash: contract_code_hashes().1 .0.to_vec(),
    }
}

/// `calcAccMR`
fn calc_acc_mr(entries: &[(Address, Account)]) -> Hash {
    let db = TrieDatabase::new(Arc::new(MemoryDb::new()));
    let mut combined = Trie::new(Hash::ZERO, db).unwrap();
    for (a, acc) in entries {
        combined.try_update(&a.0, &quorum_rlp::encode(acc)).unwrap();
    }
    combined.hash()
}

/// `config`
#[derive(Clone)]
struct Cfg {
    to: Option<Address>,
    data: Vec<u8>,
    nonce: u64,
    privacy_flag: PrivacyFlagType,
    ac_merkle_root: Hash,
    current_tx: Option<Arc<Transaction>>,
    public_state: Rc<StateDb>,
    private_state: Rc<StateDb>,
}

impl Cfg {
    fn new() -> Cfg {
        let public_state = Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(new_memory_database())).unwrap());
        let private_state = Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(new_memory_database())).unwrap());
        Cfg { to: None, data: Vec::new(), nonce: 0, privacy_flag: PrivacyFlagType(0), ac_merkle_root: Hash::ZERO, current_tx: None, public_state, private_state }
    }

    /// `setPublicToPrivateState` (value receiver in Go: returns a modified copy)
    fn public_to_private_state(&self) -> Cfg {
        let mut c = self.clone();
        c.private_state = c.public_state.clone();
        c
    }

    fn flag(&mut self, f: PrivacyFlagType, data: &[u8]) -> &mut Cfg {
        self.privacy_flag = f;
        self.data = data.to_vec();
        self
    }

    fn nonce(&mut self, n: u64) -> &mut Cfg {
        self.nonce = n;
        self
    }

    fn to(&mut self, a: Address) -> &mut Cfg {
        self.to = Some(a);
        self
    }
}

/// `stubSigner`: every transaction is sent by the same account.
struct StubSigner(Address);

impl Signer for StubSigner {
    fn sender(&self, _tx: &Transaction) -> quorum_types::Result<Address> {
        Ok(self.0)
    }
    fn signature_values(&self, _tx: &Transaction, _sig: &[u8]) -> quorum_types::Result<(U256, U256, U256)> {
        unimplemented!("implement me")
    }
    fn chain_id(&self) -> Option<U256> {
        unimplemented!("implement me")
    }
    fn hash(&self, _tx: &Transaction) -> Hash {
        unimplemented!("implement me")
    }
    fn id(&self) -> SignerId {
        SignerId::Frontier
    }
}

fn new_tx(cfg: &Cfg) -> Transaction {
    match &cfg.to {
        None => Transaction::new_contract_creation(cfg.nonce, U256::ZERO, u64::MAX, U256::ZERO, cfg.data.clone()),
        Some(to) => Transaction::new_transaction(cfg.nonce, *to, U256::ZERO, u64::MAX, U256::ZERO, cfg.data.clone()),
    }
}

/// `newTypicalPrivateMessage`
fn new_typical_private_message(cfg: &mut Cfg) -> Message {
    let mut tx = new_tx(cfg);
    tx.set_private();
    if cfg.privacy_flag < NO_FLAG {
        tx.set_tx_privacy_metadata(Some(PrivacyMetadata { privacy_flag: cfg.privacy_flag }));
    } else {
        tx.set_tx_privacy_metadata(None); // simulate standard private transaction
    }
    let msg = tx.as_message(&StubSigner(signing_address())).expect("can't create a new private message");
    cfg.current_tx = Some(Arc::new(tx));
    msg
}

/// `newTypicalPublicMessage`
fn new_typical_public_message(cfg: &mut Cfg) -> Message {
    let mut tx = new_tx(cfg);
    tx.set_tx_privacy_metadata(None);
    let msg = tx.as_message(&StubSigner(signing_address())).expect("can't create a new private message");
    cfg.current_tx = Some(Arc::new(tx));
    msg
}

/// The chain configuration of `newEVM`
fn evm_chain_config(privacy_enhancements: bool) -> ChainConfig {
    ChainConfig {
        chain_id: Some(U256::from(1u64)),
        byzantium_block: Some(U256::ZERO),
        homestead_block: Some(U256::ZERO),
        dao_fork_block: Some(U256::ZERO),
        dao_fork_support: false,
        eip150_block: Some(U256::ZERO),
        eip155_block: Some(U256::ZERO),
        eip158_block: Some(U256::ZERO),
        is_quorum: true,
        privacy_enhancements_block: if privacy_enhancements { Some(U256::ZERO) } else { None },
        ..Default::default()
    }
}

/// `newEVM`
fn new_evm_with(cfg: &Cfg, config: ChainConfig) -> Evm {
    let context = BlockContext {
        can_transfer: Arc::new(|db, a, v| can_transfer(db, a, v)),
        transfer: Arc::new(|db, s, r, a| transfer(db, s, r, a)),
        get_hash: Arc::new(|_| Hash::ZERO),
        coinbase: Address::ZERO,
        block_number: U256::ZERO,
        time: U256::from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()),
        difficulty: U256::ZERO,
        gas_limit: 3450366,
    };
    let tx_context = TxContext { origin: Address::ZERO, gas_price: U256::ZERO };
    let mut evm = Evm::new(context, tx_context, cfg.public_state.clone(), cfg.private_state.clone(), Arc::new(config), VmConfig::default());
    evm.set_current_tx(cfg.current_tx.clone());
    evm
}

fn new_evm(cfg: &Cfg) -> Evm {
    new_evm_with(cfg, evm_chain_config(true))
}

fn max_gas_pool() -> GasPool {
    let mut gp = GasPool::default();
    gp.add_gas(u64::MAX);
    gp
}

// ------------------------------------------------------------------------- the mock manager

/// `mockPrivateTransactionManager`
#[derive(Default)]
struct Mock {
    returns: Mutex<Option<Result<Received, String>>>,
    called: AtomicBool,
}

struct MockHandle(Arc<Mock>);

impl PrivateTransactionManager for MockHandle {
    fn receive(&self, _data: &EncryptedPayloadHash) -> Result<Received, String> {
        self.0.called.store(true, Ordering::SeqCst);
        self.0.returns.lock().unwrap().clone().expect("Receive was not set up")
    }
}

impl Mock {
    /// `When("Receive").Return(...)`
    fn when_receive(&self, ret: Result<Received, String>) {
        self.called.store(false, Ordering::SeqCst);
        *self.returns.lock().unwrap() = Some(ret);
    }

    fn receive_ok(&self, data: Vec<u8>, meta: ExtraMetadata) {
        self.when_receive(Ok(Received { sender: String::new(), managed_parties: Vec::new(), data: Some(data), extra_metadata: Some(meta) }));
    }

    /// `Verify`
    fn verify(&self) {
        assert!(self.called.load(Ordering::SeqCst), "Receive has not been called");
    }

    fn reset(&self) {
        self.called.store(false, Ordering::SeqCst);
        *self.returns.lock().unwrap() = None;
    }
}

/// `private.P` is a global: serialise the tests and restore it afterwards.
struct Env {
    mock: Arc<Mock>,
    _lock: MutexGuard<'static, ()>,
}

static P_LOCK: Mutex<()> = Mutex::new(());

impl Env {
    fn new() -> Env {
        let lock = P_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock = Arc::new(Mock::default());
        private::set_private_transaction_manager(Some(Box::new(MockHandle(mock.clone()))));
        Env { mock, _lock: lock }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        private::set_private_transaction_manager(None);
    }
}

fn hashes(list: &[&[u8]]) -> EncryptedPayloadHashes {
    let mut h = EncryptedPayloadHashes::new();
    for b in list {
        h.add(EncryptedPayloadHash::from_bytes(b));
    }
    h
}

fn meta(flag: PrivacyFlagType, ac: &[&[u8]], mr: Hash) -> ExtraMetadata {
    ExtraMetadata { ac_hashes: hashes(ac), privacy_flag: flag, ac_merkle_root: mr, ..Default::default() }
}

#[track_caller]
fn expect_ok(r: Result<ExecutionResult, Error>) -> ExecutionResult {
    r.unwrap_or_else(|e| panic!("EVM execution: {e}"))
}

#[track_caller]
fn assert_succeeds(r: Result<ExecutionResult, Error>) {
    let res = expect_ok(r);
    assert!(!res.failed(), "Transaction receipt status is 'failed', error == [{:?}]", res.err);
}

#[track_caller]
fn assert_fails(r: Result<ExecutionResult, Error>) {
    let res = expect_ok(r);
    eprintln!("failed with: {:?}", res.err);
    assert!(res.failed(), "Transaction receipt status");
}

/// `createContract`
#[track_caller]
fn create_contract(cfg: &mut Cfg, mock: &Mock, c: &Contract, args: &[Arg]) -> Address {
    let msg = new_typical_private_message(cfg);
    let mut metadata = ExtraMetadata::default();
    if cfg.privacy_flag < NO_FLAG {
        metadata.privacy_flag = cfg.privacy_flag;
        if metadata.privacy_flag == PRIVACY_FLAG_STATE_VALIDATION {
            metadata.ac_merkle_root = cfg.ac_merkle_root;
        }
    }
    mock.receive_ok(c.create(args), metadata);

    let mut evm = new_evm(cfg);
    let r = apply_message(&mut evm, &msg, &mut max_gas_pool());
    let res = r.unwrap_or_else(|e| panic!("{}: EVM execution: {e}", c.name));
    assert!(!res.failed(), "{}: Transaction receipt status is 'failed', error == [{:?}]", c.name, res.err);
    mock.verify();
    mock.reset();
    let created = evm.created_contracts();
    assert_eq!(created.len(), 1, "{}: Number of created contracts", c.name);
    created[0]
}

/// `createPublicContract`
#[track_caller]
fn create_public_contract(cfg: &mut Cfg, c: &Contract) -> Address {
    let mut pubcfg = cfg.public_to_private_state();
    let msg = new_typical_public_message(&mut pubcfg);

    let mut evm = new_evm(&pubcfg);
    let res = apply_message(&mut evm, &msg, &mut max_gas_pool()).unwrap_or_else(|e| panic!("{}: EVM execution: {e}", c.name));
    assert!(!res.failed(), "{}: Transaction receipt status is 'failed', error == [{:?}]", c.name, res.err);
    let created = evm.created_contracts();
    assert_eq!(created.len(), 1, "{}: Number of created contracts", c.name);
    created[0]
}

/// The common last step: the message `c.set(53)` to `to`, with the manager answering `meta`.
fn call_set(cfg: &mut Cfg, env: &Env, c: &Contract, to: Address, nonce: u64, flag: PrivacyFlagType, m: ExtraMetadata) -> Result<ExecutionResult, Error> {
    cfg.flag(flag, b"arbitrary enc payload hash").nonce(nonce).to(to);
    let msg = new_typical_private_message(cfg);
    env.mock.receive_ok(c.set(53), m);
    apply_message(&mut new_evm(cfg), &msg, &mut max_gas_pool())
}

const PP: PrivacyFlagType = PRIVACY_FLAG_PARTY_PROTECTION;
const SV: PrivacyFlagType = PRIVACY_FLAG_STATE_VALIDATION;
const STD: PrivacyFlagType = PRIVACY_FLAG_STANDARD_PRIVATE;

// ------------------------------------------------------------------------- tests

#[test]
fn test_apply_message_private_when_typical_create_success() {
    let env = Env::new();
    // calling C1.Create standard private
    let mut cfg = Cfg::new();
    cfg.flag(STD, b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);
    // since standard private create only get back PrivacyFlag
    env.mock.receive_ok(c1().create(&[Arg::Uint(42)]), meta(STD, &[], Hash::ZERO));

    assert_succeeds(apply_message(&mut new_evm(&cfg), &msg, &mut max_gas_pool()));
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_create_party_protection_c1_success() {
    let env = Env::new();
    // calling C1.Create party protection
    let mut cfg = Cfg::new();
    cfg.flag(PP, b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);
    // since party protection create only get back privacyFlag
    env.mock.receive_ok(c1().create(&[Arg::Uint(42)]), meta(PP, &[], Hash::ZERO));

    assert_succeeds(apply_message(&mut new_evm(&cfg), &msg, &mut max_gas_pool()));
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_create_party_protection_c1_with_privacy_enhancements_disabled_returns_error() {
    let env = Env::new();
    // calling C1.Create party protection
    let mut cfg = Cfg::new();
    cfg.flag(PP, b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);
    // since party protection create only get back privacyFlag
    env.mock.receive_ok(c1().create(&[Arg::Uint(42)]), meta(PP, &[], Hash::ZERO));

    // `evm.ChainConfig().PrivacyEnhancementsBlock = nil`
    let mut evm = new_evm_with(&cfg, evm_chain_config(false));
    let r = apply_message(&mut evm, &msg, &mut max_gas_pool());

    assert!(r.is_err(), "EVM execution: expected an error, got {r:?}");
    // check that there is no privacy metadata for the newly created contract
    assert_eq!(evm.created_contracts().len(), 0, "no contracts created");
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_interact_with_party_protection_c1_success() {
    let env = Env::new();
    let mut cfg = Cfg::new();
    let c1 = c1();

    // create party protection c1
    let c1_enc: &[u8] = b"c1";
    cfg.flag(PP, c1_enc);
    let c1_address = create_contract(&mut cfg, &env.mock, &c1, &[Arg::Uint(42)]);

    // calling C1.Set() party protection
    // since party protection need ACHashes and PrivacyFlag
    let r = call_set(&mut cfg, &env, &c1, c1_address, 1, PP, meta(PP, &[c1_enc], Hash::ZERO));

    assert_succeeds(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_interact_with_state_validation_c1_success() {
    let env = Env::new();
    let mut cfg = Cfg::new();
    let c1 = c1();

    // create state validation c1
    let c1_enc: &[u8] = b"c1";
    cfg.flag(SV, c1_enc);
    cfg.ac_merkle_root = calc_acc_mr(&[(c1_acc_address(), account_c1(42))]);
    let c1_address = create_contract(&mut cfg, &env.mock, &c1, &[Arg::Uint(42)]);

    // calling C1.Set() state validation
    let mr = calc_acc_mr(&[(c1_acc_address(), account_c1(53))]);
    // since state validation need ACHashes, MerkleRoot and PrivacyFlag
    let r = call_set(&mut cfg, &env, &c1, c1_address, 1, SV, meta(SV, &[c1_enc], mr));

    assert_succeeds(r);
    env.mock.verify();
}

fn state_validation_c1_with_mr(mr: Hash) {
    let env = Env::new();
    let mut cfg = Cfg::new();
    let c1 = c1();

    // create state validation c1
    let c1_enc: &[u8] = b"c1";
    cfg.flag(SV, c1_enc);
    cfg.ac_merkle_root = calc_acc_mr(&[(c1_acc_address(), account_c1(42))]);
    let c1_address = create_contract(&mut cfg, &env.mock, &c1, &[Arg::Uint(42)]);

    // calling C1.Set() state validation
    // since state validation need ACHashes, privacyFlag, MerkleRoot
    let r = call_set(&mut cfg, &env, &c1, c1_address, 1, SV, meta(SV, &[c1_enc], mr));

    assert_fails(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_interact_with_state_validation_c1_with_empty_mr_from_tessera_fail() {
    state_validation_c1_with_mr(Hash::ZERO);
}

#[test]
fn test_apply_message_private_when_interact_with_state_validation_c1_with_wrong_mr_from_tessera_fail() {
    let mut h = [0u8; 32];
    h[0] = 123;
    state_validation_c1_with_mr(Hash(h));
}

/// Limitation of design: if the privacyFlag is not sent a non-party can't be guaranteed to be
/// caught.
#[test]
fn test_apply_message_private_when_non_party_tries_interacting_with_party_protection_c1_no_flag_succeed() {
    let env = Env::new();
    let mut cfg = Cfg::new();
    let c1 = c1();

    // act like doesnt exist on non-party node
    let c1_enc: &[u8] = b"c1";
    cfg.flag(STD, c1_enc);
    let c1_address = create_contract(&mut cfg, &env.mock, &c1, &[Arg::Uint(42)]);

    // calling C1.Set()
    // will have no ACHashes because when non-party sends tx, because no flag it doesn't generate
    // privacyMetadata info; actual execution will find affected contract, but non-party won't
    // have info
    let r = call_set(&mut cfg, &env, &c1, c1_address, 1, STD, meta(STD, &[], Hash::ZERO));

    assert_succeeds(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_non_party_tries_interacting_with_party_protection_c1_with_flag_fail() {
    let env = Env::new();
    let mut cfg = Cfg::new();
    let c1 = c1();

    // act like doesnt exist on non-party node
    let c1_enc: &[u8] = b"c1";
    cfg.flag(STD, c1_enc);
    let c1_address = create_contract(&mut cfg, &env.mock, &c1, &[Arg::Uint(42)]);

    // calling C1.Set() party protection
    let r = call_set(&mut cfg, &env, &c1, c1_address, 1, STD, meta(PP, &[c1_enc], Hash::ZERO));

    assert_fails(r);
    env.mock.verify();
}

/// Creates C1 with `c1_flag`, a party protection C2 on top of it and calls `C2.set(53)` with the
/// given manager response; returns the result.
fn c2_on_c1(c1_flag: PrivacyFlagType, c2_flag: PrivacyFlagType, c1_mr: bool, c2_mr: bool, answer: &dyn Fn(&[u8], &[u8], Hash) -> ExtraMetadata, final_flag: PrivacyFlagType, final_mr: Hash) -> (Env, Result<ExecutionResult, Error>) {
    let env = Env::new();
    let mut cfg = Cfg::new();
    let (c1, c2) = (c1(), c2());

    let c1_enc: &[u8] = b"c1";
    cfg.flag(c1_flag, c1_enc);
    if c1_mr {
        cfg.ac_merkle_root = calc_acc_mr(&[(c1_acc_address(), account_c1(42))]);
    }
    let c1_address = create_contract(&mut cfg, &env.mock, &c1, &[Arg::Uint(42)]);

    let c2_enc: &[u8] = b"c2";
    cfg.flag(c2_flag, c2_enc).nonce(1);
    if c2_mr {
        cfg.ac_merkle_root = calc_acc_mr(&[(c2_acc_address(), account_c2_with_c1_address())]);
    }
    let c2_address = create_contract(&mut cfg, &env.mock, &c2, &[Arg::Addr(c1_address)]);

    let m = answer(c1_enc, c2_enc, final_mr);
    let r = call_set(&mut cfg, &env, &c2, c2_address, 2, final_flag, ExtraMetadata { privacy_flag: m.privacy_flag, ..m });
    (env, r)
}

fn ac_c2(_c1: &[u8], c2: &[u8], mr: Hash) -> ExtraMetadata {
    meta(PP, &[c2], mr)
}

fn ac_c2_c1(c1: &[u8], c2: &[u8], mr: Hash) -> ExtraMetadata {
    meta(PP, &[c2, c1], mr)
}

/// C1 is a existing contract before privacy enhancements implementation
#[test]
fn test_apply_message_private_when_party_protection_c2_interacts_existing_standard_private_c1_fail() {
    // since party protection need ACHashes (only private non standard) and PrivacyFlag
    let (env, r) = c2_on_c1(NO_FLAG, PP, false, false, &ac_c2, PP, Hash::ZERO);
    assert_fails(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_party_protection_c2_interacts_new_standard_private_c1_fail() {
    let (env, r) = c2_on_c1(STD, PP, false, false, &ac_c2, PP, Hash::ZERO);
    assert_fails(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_party_protection_c2_interacts_with_party_protection_c1_succeed() {
    let (env, r) = c2_on_c1(PP, PP, false, false, &ac_c2_c1, PP, Hash::ZERO);
    assert_succeeds(r);
    env.mock.verify();
}

/// scenario where sender Q1 runs simulation which affects c2 and c1 privy for Q3 and Q7; Q3
/// receives block but wasn't privy to C1 so doesn't have creation info in tessera
#[test]
fn test_apply_message_private_when_party_protection_c2_and_c1_but_missing_c1_creation_in_tessera_fail() {
    let (env, r) = c2_on_c1(PP, PP, false, false, &ac_c2, PP, Hash::ZERO);
    assert_fails(r);
    env.mock.verify();
}

/// scenario where the simulation is run on the Q1 (privatefor Q3 and Q7) and 3 contracts are
/// affected (C2,C1,C0) but now Q3 receives block and should be privy to all 3 given tessera
/// response but doesn't have C0 privacyMetadata stored in its db.
/// UPDATE - after relaxing the ACOTH checks this is a valid scenario where C0 acoth is ignored if
/// it isn't detected as an affected contract during transaction execution
#[test]
fn test_apply_message_private_when_party_protection_c2_and_c1_and_c0_but_missing_c0_in_state_db_fail() {
    let (env, r) = c2_on_c1(PP, PP, false, false, &|c1, c2, mr| meta(PP, &[c2, c1, b"c3"], mr), PP, Hash::ZERO);
    // after ACOTH check updates this is a successful scenario
    assert_succeeds(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_state_validation_c2_interacts_with_state_validation_c1_succeed() {
    let mr = calc_acc_mr(&[(c1_acc_address(), account_c1(53)), (c2_acc_address(), account_c2_with_c1_address())]);
    // since state validation need ACHashes, PrivacyFlag & MerkleRoot
    let (env, r) = c2_on_c1(SV, SV, true, true, &|c1, c2, mr| meta(SV, &[c2, c1], mr), SV, mr);
    assert_succeeds(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_state_validation_c2_interacts_with_party_protection_c1_fail() {
    // use the correctly calculated MR so that it can't be a source of false positives
    let mr = calc_acc_mr(&[(c1_acc_address(), account_c1(53)), (c2_acc_address(), account_c2_with_c1_address())]);
    let (env, r) = c2_on_c1(PP, SV, false, true, &|c1, c2, mr| meta(SV, &[c2, c1], mr), SV, mr);
    assert_fails(r);
    env.mock.verify();
}

/// C1 is a public contract; C2 (private) is created on top of it.
fn c2_on_public_c1(c2_flag: PrivacyFlagType, answer: ExtraMetadata) -> (Env, Result<ExecutionResult, Error>) {
    let env = Env::new();
    let mut cfg = Cfg::new();
    let (c1, c2) = (c1(), c2());

    // create public c1
    cfg.data = c1.create(&[Arg::Uint(42)]);
    let c1_address = create_public_contract(&mut cfg, &c1);

    // create c2
    cfg.flag(c2_flag, b"c2").nonce(1);
    let c2_address = create_contract(&mut cfg, &env.mock, &c2, &[Arg::Addr(c1_address)]);

    // calling C2.Set()
    let r = call_set(&mut cfg, &env, &c2, c2_address, 2, c2_flag, answer);
    (env, r)
}

#[test]
fn test_apply_message_private_when_standard_private_c2_interacts_with_public_c1_fail() {
    // since standard private call no ACHashes, no MerkleRoot
    let (env, r) = c2_on_public_c1(STD, meta(STD, &[], Hash::ZERO));
    assert_fails(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_party_protection_c2_interacts_with_public_c1_fail() {
    let (env, r) = c2_on_public_c1(PP, meta(PP, &[b"c2"], Hash::ZERO));
    assert_fails(r);
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_tx_manager_returns_error_success() {
    let env = Env::new();
    // calling C1.Create standard private
    let mut cfg = Cfg::new();
    cfg.flag(STD, b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);

    env.mock.when_receive(Err("Error during receive".into()));

    assert_succeeds(apply_message(&mut new_evm(&cfg), &msg, &mut max_gas_pool()));
    env.mock.verify();
}

#[test]
fn test_apply_message_private_when_tx_manager_returns_empty_result_success() {
    let env = Env::new();
    // calling C1.Create standard private
    let mut cfg = Cfg::new();
    cfg.flag(STD, b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);

    env.mock.when_receive(Ok(Received::default()));

    assert_succeeds(apply_message(&mut new_evm(&cfg), &msg, &mut max_gas_pool()));
    env.mock.verify();
}

// ------------------------------------------------------------------------- gas pool

/// `StubPrivateTransactionManager`: `ret` is the payload `Receive` returns (None: Go's nil).
struct StubPtm {
    ret: Option<Vec<u8>>,
}

impl PrivateTransactionManager for StubPtm {
    fn receive(&self, _data: &EncryptedPayloadHash) -> Result<Received, String> {
        match &self.ret {
            Some(r) => Ok(Received {
                sender: String::new(),
                managed_parties: Vec::new(),
                data: Some(r.clone()),
                extra_metadata: Some(ExtraMetadata { privacy_flag: STD, ..Default::default() }),
            }),
            None => Ok(Received::default()),
        }
    }
}

fn verify_gas_pool_calculation(pm: StubPtm) {
    let _lock = P_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    private::set_private_transaction_manager(Some(Box::new(pm)));
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            private::set_private_transaction_manager(None);
        }
    }
    let _restore = Restore;

    let tx_gas_limit = 100000u64;
    let mut gas_pool = GasPool::default();
    gas_pool.add_gas(200000);
    // this payload would give us 25288 intrinsic gas
    let arbitrary_encrypted_payload = "4ab80888354582b92ab442a317828386e4bf21ea4a38d1a9183fbb715f199475269d7686939017f4a6b28310d5003ebd8e012eade530b79e157657ce8dd9692a";
    let expected_gas_pool = 177988u64; // only intrinsic gas is deducted

    let public_state = Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(new_memory_database())).unwrap());
    let private_state = Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(new_memory_database())).unwrap());

    // the message is private (`privateCallMsg`) and sent by {2}, the transaction set on the EVM is
    // a public one
    let mut from = [0u8; 20];
    from[0] = 2;
    let mut ptx = Transaction::new_transaction(0, Address::ZERO, U256::ZERO, tx_gas_limit, U256::ZERO, hex(arbitrary_encrypted_payload));
    ptx.set_private();
    let msg = ptx.as_message(&StubSigner(Address(from))).unwrap();

    let header = Header { number: U256::ZERO, time: 43, difficulty: U256::from(1000488u64), gas_limit: 4700000, ..Default::default() };
    let ctx = new_evm_block_context(&header, None, Some(&Address::ZERO));
    let tx_ctx = new_evm_tx_context(&msg);
    let mut evm = Evm::new(ctx, tx_ctx, public_state.clone(), private_state, Arc::new(QUORUM_TEST_CHAIN_CONFIG.clone()), VmConfig::default());

    let tx = Transaction::new_transaction(0, Address::ZERO, U256::ZERO, tx_gas_limit, U256::ZERO, hex(arbitrary_encrypted_payload));
    evm.set_current_tx(Some(Arc::new(tx)));

    let arbitrary_balance = U256::from(100000000u64);
    let coinbase = evm.context.coinbase;
    public_state.set_balance(&coinbase, &arbitrary_balance);
    public_state.set_balance(&msg.from(), &arbitrary_balance);

    let result = StateTransition::new(&mut evm, &msg, &mut gas_pool).transition_db();

    let result = expect_ok(result);
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);

    assert_eq!(expected_gas_pool, gas_pool.gas(), "gas pool must be calculated correctly");
    assert_eq!(arbitrary_balance, public_state.get_balance(&coinbase), "balance must not be changed");
    assert_eq!(arbitrary_balance, public_state.get_balance(&msg.from()), "balance must not be changed");
}

#[test]
fn test_state_transition_transition_db_gas_pool_calculation_when_non_party_node_processing_private_transactions() {
    verify_gas_pool_calculation(StubPtm { ret: Some(Vec::new()) });
}

#[test]
fn test_state_transition_transition_db_gas_pool_calculation_when_party_node_processing_private_transactions() {
    verify_gas_pool_calculation(StubPtm { ret: Some(hex("600a6000526001601ff300")) });
}
