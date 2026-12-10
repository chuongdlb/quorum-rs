//! Port of `core/state_transition_test.go`: `ApplyMessage` for private messages against a mock
//! private transaction manager (privacy enhancements, party protection, state validation) and the
//! gas pool calculation tests.
//!
//! Differences from Go: the contract ABI is packed by hand (constructor and `set(uint256)`);
//! `private.P` is global, so the tests are serialised with a mutex; where Go returns both a
//! result and a non-nil error (`...WithPrivacyEnhancementsDisabledReturnsError`) the Rust
//! `apply_message` returns only the error, so only the error is asserted there.

use quorum_common::{bytes::hex2bytes, Address, EncryptedPayloadHash, EncryptedPayloadHashes, Hash, U256};
use quorum_core::gaspool::GasPool;
use quorum_core::private::{set_private_transaction_manager, ExtraMetadata, PrivateTransactionManager, Received};
use quorum_core::state_transition::{apply_message, ExecutionResult, StateTransition};
use quorum_core::evm::{can_transfer, transfer};
use quorum_crypto::create_address;
use quorum_ethdb::{memorydb::MemoryDb, rawdb};
use quorum_params::ChainConfig;
use quorum_state::{Account, StateDatabase, StateDb};
use quorum_trie::{SecureTrie, Trie};
use quorum_types::{new_tx_privacy_metadata, Message, PrivacyFlagType, Signer, SignerId, Transaction};
use quorum_vm::evm::{BlockContext, Evm, StateHandle, TxContext};
use quorum_vm::interpreter::Config as VmConfig;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

const STANDARD_PRIVATE: u64 = 0;
const PARTY_PROTECTION: u64 = 1;
const STATE_VALIDATION: u64 = 3;
/// `math.MaxUint64` in the Go config means "no privacy metadata on the transaction".
const NO_FLAG: u64 = u64::MAX;

fn c1_bytecode() -> Vec<u8> {
    hex2bytes(include_str!("testdata/c1_bytecode.hex").trim())
}
fn c2_bytecode() -> Vec<u8> {
    hex2bytes(include_str!("testdata/c2_bytecode.hex").trim())
}

fn word(v: &[u8]) -> Vec<u8> {
    let mut w = vec![0u8; 32 - v.len()];
    w.extend_from_slice(v);
    w
}
fn c1_create(v: u64) -> Vec<u8> {
    let mut d = c1_bytecode();
    d.extend(word(&v.to_be_bytes()));
    d
}
fn c2_create(c1: &Address) -> Vec<u8> {
    let mut d = c2_bytecode();
    d.extend(word(&c1.0));
    d
}
/// `set(uint256)` of both contracts: selector 60fe47b1
fn set(v: u64) -> Vec<u8> {
    let mut d = vec![0x60, 0xfe, 0x47, 0xb1];
    d.extend(word(&v.to_be_bytes()));
    d
}

fn signing_address() -> Address {
    Address::from_string("contract")
}

fn pm_hash(s: &[u8]) -> EncryptedPayloadHash {
    quorum_common::bytes_to_encrypted_payload_hash(s)
}

fn hashes(list: &[&[u8]]) -> EncryptedPayloadHashes {
    let mut h = EncryptedPayloadHashes::new();
    for s in list {
        h.0.insert(pm_hash(s));
    }
    h
}

// ---------------------------------------------------------------------------- mock PTM

#[derive(Default)]
struct MockState {
    /// (payload, metadata, error); None means `When("Receive")` has not been called
    returns: Option<(Option<Vec<u8>>, Option<ExtraMetadata>, Option<String>)>,
    called: bool,
}

#[derive(Clone, Default)]
struct MockPm(Arc<Mutex<MockState>>);

impl PrivateTransactionManager for MockPm {
    fn receive(&self, _data: &EncryptedPayloadHash) -> Result<Received, String> {
        let mut s = self.0.lock().unwrap();
        s.called = true;
        let (payload, md, err) = s.returns.clone().expect("Receive called without When(\"Receive\")");
        if let Some(e) = err {
            return Err(e);
        }
        Ok(Received { sender: String::new(), managed_parties: Vec::new(), data: payload, extra_metadata: md })
    }
}

impl MockPm {
    /// `When("Receive").Return(...)`
    fn when_receive(&self, payload: Option<Vec<u8>>, md: Option<ExtraMetadata>, err: Option<&str>) {
        let mut s = self.0.lock().unwrap();
        s.returns = Some((payload, md, err.map(|e| e.to_string())));
        s.called = false;
    }
    /// `Verify`: every method that was set up must have been called
    fn verify(&self) {
        let s = self.0.lock().unwrap();
        if s.returns.is_some() {
            assert!(s.called, "Receive has not been called");
        }
    }
    fn reset(&self) {
        *self.0.lock().unwrap() = MockState::default();
    }
}

static PRIVATE_P: Mutex<()> = Mutex::new(());

/// Installs the mock as `private.P` for the duration of the test (restored on drop).
struct Guard {
    _lock: MutexGuard<'static, ()>,
    pm: MockPm,
}

impl Drop for Guard {
    fn drop(&mut self) {
        set_private_transaction_manager(None);
    }
}

fn mock() -> Guard {
    let lock = PRIVATE_P.lock().unwrap_or_else(|e| e.into_inner());
    let pm = MockPm::default();
    set_private_transaction_manager(Some(Box::new(pm.clone())));
    Guard { _lock: lock, pm }
}

// ---------------------------------------------------------------------------- config

#[derive(Clone)]
struct Config {
    to: Option<Address>,
    data: Vec<u8>,
    nonce: u64,
    privacy_flag: u64,
    ac_merkle_root: Hash,
    current_tx: Option<Arc<Transaction>>,
    public_state: Rc<StateDb>,
    private_state: Rc<StateDb>,
    privacy_enhancements: bool,
}

fn new_state() -> Rc<StateDb> {
    Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(rawdb::new_memory_database())).unwrap())
}

fn new_config() -> Config {
    Config {
        to: None,
        data: Vec::new(),
        nonce: 0,
        privacy_flag: STANDARD_PRIVATE,
        ac_merkle_root: Hash::ZERO,
        current_tx: None,
        public_state: new_state(),
        private_state: new_state(),
        privacy_enhancements: true,
    }
}

impl Config {
    fn set_public_to_private_state(&self) -> Config {
        let mut c = self.clone();
        c.private_state = c.public_state.clone();
        c
    }
    fn set_privacy_flag(&mut self, f: u64) -> &mut Config {
        self.privacy_flag = f;
        self
    }
    fn set_data(&mut self, d: &[u8]) -> &mut Config {
        self.data = d.to_vec();
        self
    }
    fn set_nonce(&mut self, n: u64) -> &mut Config {
        self.nonce = n;
        self
    }
    fn set_to(&mut self, a: Address) -> &mut Config {
        self.to = Some(a);
        self
    }
}

fn chain_config(cfg: &Config) -> Arc<ChainConfig> {
    let zero = Some(U256::ZERO);
    Arc::new(ChainConfig {
        chain_id: Some(U256::from(1u8)),
        byzantium_block: zero,
        homestead_block: zero,
        dao_fork_block: zero,
        dao_fork_support: false,
        eip150_block: zero,
        eip155_block: zero,
        eip158_block: zero,
        is_quorum: true,
        privacy_enhancements_block: if cfg.privacy_enhancements { zero } else { None },
        ..Default::default()
    })
}

fn new_evm(cfg: &Config) -> Evm {
    let context = BlockContext {
        can_transfer: Arc::new(|db, a, v| can_transfer(db, a, v)),
        transfer: Arc::new(|db, s, r, v| transfer(db, s, r, v)),
        get_hash: Arc::new(|_| Hash::ZERO),
        coinbase: Address::ZERO,
        gas_limit: 3450366,
        block_number: U256::ZERO,
        time: U256::from(1_700_000_000u64),
        difficulty: U256::ZERO,
    };
    let tx_ctx = TxContext { origin: Address::ZERO, gas_price: U256::ZERO };
    let public: StateHandle = cfg.public_state.clone();
    let private: StateHandle = cfg.private_state.clone();
    let mut evm = Evm::new(context, tx_ctx, public, private, chain_config(cfg), VmConfig::default());
    evm.set_current_tx(cfg.current_tx.clone());
    evm
}

struct StubSigner;

impl Signer for StubSigner {
    fn sender(&self, _tx: &Transaction) -> quorum_types::Result<Address> {
        Ok(signing_address())
    }
    fn signature_values(&self, _tx: &Transaction, _sig: &[u8]) -> quorum_types::Result<(U256, U256, U256)> {
        unimplemented!("implement me")
    }
    fn chain_id(&self) -> Option<U256> {
        None
    }
    fn hash(&self, _tx: &Transaction) -> Hash {
        unimplemented!("implement me")
    }
    fn id(&self) -> SignerId {
        SignerId::Frontier
    }
}

fn new_tx(cfg: &Config) -> Transaction {
    match cfg.to {
        None => Transaction::new_contract_creation(cfg.nonce, U256::ZERO, u64::MAX, U256::ZERO, cfg.data.clone()),
        Some(to) => Transaction::new_transaction(cfg.nonce, to, U256::ZERO, u64::MAX, U256::ZERO, cfg.data.clone()),
    }
}

fn new_typical_private_message(cfg: &mut Config) -> Message {
    let mut tx = new_tx(cfg);
    tx.set_private();
    if cfg.privacy_flag < u64::MAX {
        tx.set_tx_privacy_metadata(Some(new_tx_privacy_metadata(PrivacyFlagType(cfg.privacy_flag))));
    } else {
        tx.set_tx_privacy_metadata(None); // simulate standard private transaction
    }
    let msg = tx.as_message(&StubSigner).expect("can't create a new private message");
    cfg.current_tx = Some(Arc::new(tx));
    msg
}

fn new_typical_public_message(cfg: &mut Config) -> Message {
    let mut tx = new_tx(cfg);
    tx.set_tx_privacy_metadata(None);
    let msg = tx.as_message(&StubSigner).expect("can't create a new public message");
    cfg.current_tx = Some(Arc::new(tx));
    msg
}

fn unlimited_gp() -> GasPool {
    let mut gp = GasPool::default();
    gp.add_gas(u64::MAX);
    gp
}

fn md(flag: u64, ac: EncryptedPayloadHashes, root: Hash) -> ExtraMetadata {
    ExtraMetadata { ac_hashes: ac, ac_merkle_root: root, privacy_flag: PrivacyFlagType(flag), ..Default::default() }
}

/// `createContract`: creates a private contract; returns its address.
fn create_contract(cfg: &mut Config, pm: &MockPm, c: &str, data: Vec<u8>) -> Address {
    let msg = new_typical_private_message(cfg);
    let mut metadata = ExtraMetadata::default();
    if cfg.privacy_flag < u64::MAX {
        metadata.privacy_flag = PrivacyFlagType(cfg.privacy_flag);
        if cfg.privacy_flag == STATE_VALIDATION {
            metadata.ac_merkle_root = cfg.ac_merkle_root;
        }
    }
    pm.when_receive(Some(data), Some(metadata), None);

    let mut evm = new_evm(cfg);
    let result = apply_message(&mut evm, &msg, &mut unlimited_gp()).unwrap_or_else(|e| panic!("{c}: EVM execution: {e}"));
    assert!(!result.failed(), "{c}: Transaction receipt status is 'failed', error == [{:?}]", result.err);
    pm.verify();
    let created = evm.created_contracts();
    assert_eq!(created.len(), 1, "{c}: Number of created contracts");
    pm.reset();
    created[0]
}

fn create_public_contract(cfg: &Config, c: &str) -> Address {
    let mut pubcfg = cfg.set_public_to_private_state();
    let msg = new_typical_public_message(&mut pubcfg);
    let mut evm = new_evm(&pubcfg);
    let result = apply_message(&mut evm, &msg, &mut unlimited_gp()).unwrap_or_else(|e| panic!("{c}: EVM execution: {e}"));
    assert!(!result.failed(), "{c}: Transaction receipt status is 'failed', error == [{:?}]", result.err);
    let created = evm.created_contracts();
    assert_eq!(created.len(), 1, "{c}: Number of created contracts");
    created[0]
}

// ---------------------------------------------------------------------------- merkle roots

fn c1_acc_address() -> Address {
    create_address(signing_address(), 0)
}
fn c2_acc_address() -> Address {
    create_address(signing_address(), 1)
}

fn mem_trie_db() -> Arc<quorum_trie::Database> {
    quorum_trie::Database::new(Arc::new(MemoryDb::new()))
}

fn secure_trie_with_stored_value(key: &[u8], value: &[u8]) -> SecureTrie {
    let mut t = SecureTrie::new(Hash::ZERO, mem_trie_db()).unwrap();
    let v = quorum_rlp::encode(&quorum_common::bytes::trim_left_zeroes(value).to_vec());
    t.update(key, &v);
    t
}

/// The code hashes of c1 and c2: deploy both as public contracts and read them from the state.
fn contract_code_hashes() -> (Hash, Hash) {
    let mut cfg = new_config();
    cfg.data = c1_create(42);
    let c1_address = create_public_contract(&cfg, "c1");
    let c1_hash = cfg.public_state.get_code_hash(&c1_address);

    cfg.nonce = 1;
    cfg.data = c2_create(&c1_address);
    let c2_address = create_public_contract(&cfg, "c2");
    let c2_hash = cfg.public_state.get_code_hash(&c2_address);
    (c1_hash, c2_hash)
}

fn account(storage_value: &[u8], code_hash: &Hash) -> Account {
    let first_field_key = [0u8; 32];
    let root = secure_trie_with_stored_value(&first_field_key, storage_value).hash();
    Account { nonce: 1, balance: U256::ZERO, root, code_hash: code_hash.0.to_vec() }
}

struct Accounts {
    c1_with_42: Account,
    c1_with_53: Account,
    c2_with_c1_address: Account,
}

fn accounts() -> Accounts {
    let (c1h, c2h) = contract_code_hashes();
    let val42 = word(&42u64.to_be_bytes());
    let val53 = word(&53u64.to_be_bytes());
    let val_c1_address = word(&c1_acc_address().0);
    Accounts { c1_with_42: account(&val42, &c1h), c1_with_53: account(&val53, &c1h), c2_with_c1_address: account(&val_c1_address, &c2h) }
}

/// `calcAccMR`
fn calc_acc_mr(entries: &[(Address, &Account)]) -> Hash {
    let mut combined = Trie::new(Hash::ZERO, mem_trie_db()).unwrap();
    for (a, acc) in entries {
        combined.try_update(&a.0, &quorum_rlp::encode(*acc)).unwrap();
    }
    combined.hash()
}

// ---------------------------------------------------------------------------- tests

fn ok(r: Result<ExecutionResult, quorum_core::error::Error>) -> ExecutionResult {
    r.unwrap_or_else(|e| panic!("EVM execution: {e}"))
}

#[test]
fn apply_message_private_when_typical_create_success() {
    let g = mock();
    // calling C1.Create standard private
    let mut cfg = new_config();
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);
    // since standard private create only get back PrivacyFlag
    g.pm.when_receive(Some(c1_create(42)), Some(md(STANDARD_PRIVATE, EncryptedPayloadHashes::new(), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

#[test]
fn apply_message_private_when_create_party_protection_c1_success() {
    let g = mock();
    let mut cfg = new_config();
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);
    // since party protection create only get back privacyFlag
    g.pm.when_receive(Some(c1_create(42)), Some(md(PARTY_PROTECTION, EncryptedPayloadHashes::new(), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

#[test]
fn apply_message_private_when_create_party_protection_c1_with_privacy_enhancements_disabled_returns_error() {
    let g = mock();
    let mut cfg = new_config();
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"arbitrary encrypted payload hash");
    cfg.privacy_enhancements = false;
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(Some(c1_create(42)), Some(md(PARTY_PROTECTION, EncryptedPayloadHashes::new(), Hash::ZERO)), None);
    let mut evm = new_evm(&cfg);
    let r = apply_message(&mut evm, &msg, &mut unlimited_gp());
    // Go: assert.Error(err) and result.Failed(); here the error wins (see module doc)
    assert!(r.is_err(), "EVM execution should fail, got {:?}", r.map(|r| r.err));
    // check that there is no privacy metadata for the newly created contract
    assert_eq!(evm.created_contracts().len(), 0, "no contracts created");
    g.pm.verify();
}

#[test]
fn apply_message_private_when_interact_with_party_protection_c1_success() {
    let g = mock();
    let mut cfg = new_config();
    // create party protection c1
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"c1");
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // calling C1.Set() party protection
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"arbitrary enc payload hash").set_nonce(1).set_to(c1_address);
    let msg = new_typical_private_message(&mut cfg);
    // since party protection need ACHashes and PrivacyFlag
    g.pm.when_receive(Some(set(53)), Some(md(PARTY_PROTECTION, hashes(&[b"c1"]), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

#[test]
fn apply_message_private_when_interact_with_state_validation_c1_success() {
    let g = mock();
    let acc = accounts();
    let mut cfg = new_config();
    // create state validation c1
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"c1");
    cfg.ac_merkle_root = calc_acc_mr(&[(c1_acc_address(), &acc.c1_with_42)]);
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // calling C1.Set() state validation
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"arbitrary enc payload hash").set_nonce(1).set_to(c1_address);
    let msg = new_typical_private_message(&mut cfg);
    let mr = calc_acc_mr(&[(c1_acc_address(), &acc.c1_with_53)]);
    // since state validation need ACHashes, MerkleRoot and PrivacyFlag
    g.pm.when_receive(Some(set(53)), Some(md(STATE_VALIDATION, hashes(&[b"c1"]), mr)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

fn state_validation_c1_set_with_root(root: impl FnOnce(&Accounts) -> Hash) {
    let g = mock();
    let acc = accounts();
    let mut cfg = new_config();
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"c1");
    cfg.ac_merkle_root = calc_acc_mr(&[(c1_acc_address(), &acc.c1_with_42)]);
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"arbitrary enc payload hash").set_nonce(1).set_to(c1_address);
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(Some(set(53)), Some(md(STATE_VALIDATION, hashes(&[b"c1"]), root(&acc))), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(result.failed(), "Transaction receipt status");
    g.pm.verify();
}

#[test]
fn apply_message_private_when_interact_with_state_validation_c1_with_empty_mr_from_tessera_fail() {
    state_validation_c1_set_with_root(|_| Hash::ZERO);
}

#[test]
fn apply_message_private_when_interact_with_state_validation_c1_with_wrong_mr_from_tessera_fail() {
    // Go: ACMerkleRoot: common.Hash{123}
    state_validation_c1_set_with_root(|_| {
        let mut h = [0u8; 32];
        h[0] = 123;
        Hash(h)
    });
}

#[test]
fn apply_message_private_when_non_party_tries_interacting_with_party_protection_c1_no_flag_succeed() {
    let g = mock();
    let mut cfg = new_config();
    // act like doesnt exist on non-party node
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"c1");
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // calling C1.Set()
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"arbitrary enc payload hash").set_nonce(1).set_to(c1_address);
    let msg = new_typical_private_message(&mut cfg);
    // will have no ACHashes because when non-party sends tx, because no flag it doesn't generate privacyMetadata info
    g.pm.when_receive(Some(set(53)), Some(md(STANDARD_PRIVATE, EncryptedPayloadHashes::new(), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

#[test]
fn apply_message_private_when_non_party_tries_interacting_with_party_protection_c1_with_flag_fail() {
    let g = mock();
    let mut cfg = new_config();
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"c1");
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // calling C1.Set() party protection
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"arbitrary enc payload hash").set_nonce(1).set_to(c1_address);
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(Some(set(53)), Some(md(PARTY_PROTECTION, hashes(&[b"c1"]), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(result.failed(), "Transaction receipt status");
    g.pm.verify();
}

/// C1 is an existing contract before privacy enhancements implementation
#[test]
fn apply_message_private_when_party_protection_c2_interacts_existing_standard_private_c1_fail() {
    let g = mock();
    let mut cfg = new_config();
    // create c1 like c1 already exist before privacy enhancements
    cfg.set_privacy_flag(NO_FLAG).set_data(b"c1");
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // create party protection c2
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"c2").set_nonce(1);
    let c2_address = create_contract(&mut cfg, &g.pm, "c2", c2_create(&c1_address));
    // calling C2.Set() party protection
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"arbitrary enc payload hash").set_nonce(2).set_to(c2_address);
    let msg = new_typical_private_message(&mut cfg);
    // since party protection need ACHashes (only private non standard) and PrivacyFlag
    g.pm.when_receive(Some(set(53)), Some(md(PARTY_PROTECTION, hashes(&[b"c2"]), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(result.failed(), "Transaction receipt status");
    g.pm.verify();
}

#[test]
fn apply_message_private_when_party_protection_c2_interacts_new_standard_private_c1_fail() {
    let g = mock();
    let mut cfg = new_config();
    // create default standard private c1
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"c1");
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // create party protection c2
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"c2").set_nonce(1);
    let c2_address = create_contract(&mut cfg, &g.pm, "c2", c2_create(&c1_address));
    // calling C2.Set() party protection
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"arbitrary enc payload hash").set_nonce(2).set_to(c2_address);
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(Some(set(53)), Some(md(PARTY_PROTECTION, hashes(&[b"c2"]), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(result.failed(), "Transaction receipt status");
    g.pm.verify();
}

fn pp_c2_over_pp_c1(ac: &[&[u8]], want_failed: bool) {
    let g = mock();
    let mut cfg = new_config();
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"c1");
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"c2").set_nonce(1);
    let c2_address = create_contract(&mut cfg, &g.pm, "c2", c2_create(&c1_address));
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"arbitrary enc payload hash").set_nonce(2).set_to(c2_address);
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(Some(set(53)), Some(md(PARTY_PROTECTION, hashes(ac), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    if want_failed {
        assert!(result.failed(), "Transaction receipt status");
    } else {
        assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    }
    g.pm.verify();
}

#[test]
fn apply_message_private_when_party_protection_c2_interacts_with_party_protection_c1_succeed() {
    pp_c2_over_pp_c1(&[b"c2", b"c1"], false);
}

/// Q3 receives block but wasn't privy to C1 so doesn't have creation info in tessera
#[test]
fn apply_message_private_when_party_protection_c2_and_c1_but_missing_c1_creation_in_tessera_fail() {
    pp_c2_over_pp_c1(&[b"c2"], true);
}

/// After relaxing the ACOTH checks this is a valid scenario where C0 acoth is ignored if it
/// isn't detected as an affected contract during transaction execution.
#[test]
fn apply_message_private_when_party_protection_c2_and_c1_and_c0_but_missing_c0_in_state_db_fail() {
    pp_c2_over_pp_c1(&[b"c2", b"c1", b"c3"], false);
}

#[test]
fn apply_message_private_when_state_validation_c2_interacts_with_state_validation_c1_succeed() {
    let g = mock();
    let acc = accounts();
    let mut cfg = new_config();
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"c1");
    cfg.ac_merkle_root = calc_acc_mr(&[(c1_acc_address(), &acc.c1_with_42)]);
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // create state validation c2
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"c2").set_nonce(1);
    cfg.ac_merkle_root = calc_acc_mr(&[(c2_acc_address(), &acc.c2_with_c1_address)]);
    let c2_address = create_contract(&mut cfg, &g.pm, "c2", c2_create(&c1_address));
    // calling C2.Set() state validation
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"arbitrary enc payload hash").set_nonce(2).set_to(c2_address);
    let msg = new_typical_private_message(&mut cfg);
    let mr = calc_acc_mr(&[(c1_acc_address(), &acc.c1_with_53), (c2_acc_address(), &acc.c2_with_c1_address)]);
    g.pm.when_receive(Some(set(53)), Some(md(STATE_VALIDATION, hashes(&[b"c2", b"c1"]), mr)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

#[test]
fn apply_message_private_when_state_validation_c2_interacts_with_party_protection_c1_fail() {
    let g = mock();
    let acc = accounts();
    let mut cfg = new_config();
    // create party protection c1
    cfg.set_privacy_flag(PARTY_PROTECTION).set_data(b"c1");
    let c1_address = create_contract(&mut cfg, &g.pm, "c1", c1_create(42));
    // create state validation c2
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"c2").set_nonce(1);
    cfg.ac_merkle_root = calc_acc_mr(&[(c2_acc_address(), &acc.c2_with_c1_address)]);
    let c2_address = create_contract(&mut cfg, &g.pm, "c2", c2_create(&c1_address));
    // calling C2.Set() state validation
    cfg.set_privacy_flag(STATE_VALIDATION).set_data(b"arbitrary enc payload hash").set_nonce(2).set_to(c2_address);
    let msg = new_typical_private_message(&mut cfg);
    // use the correctly calculated MR so that it can't be a source of false positives
    let mr = calc_acc_mr(&[(c1_acc_address(), &acc.c1_with_53), (c2_acc_address(), &acc.c2_with_c1_address)]);
    g.pm.when_receive(Some(set(53)), Some(md(STATE_VALIDATION, hashes(&[b"c2", b"c1"]), mr)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(result.failed(), "Transaction receipt status");
    g.pm.verify();
}

fn c2_over_public_c1(flag: u64, ac: &[&[u8]]) {
    let g = mock();
    let mut cfg = new_config();
    // create public c1
    cfg.data = c1_create(42);
    let c1_address = create_public_contract(&cfg, "c1");
    // create c2
    cfg.set_privacy_flag(flag).set_data(b"c2").set_nonce(1);
    let c2_address = create_contract(&mut cfg, &g.pm, "c2", c2_create(&c1_address));
    // calling C2.Set()
    cfg.set_privacy_flag(flag).set_data(b"arbitrary enc payload hash").set_nonce(2).set_to(c2_address);
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(Some(set(53)), Some(md(flag, hashes(ac), Hash::ZERO)), None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(result.failed(), "Transaction receipt status");
    g.pm.verify();
}

#[test]
fn apply_message_private_when_standard_private_c2_interacts_with_public_c1_fail() {
    c2_over_public_c1(STANDARD_PRIVATE, &[]);
}

#[test]
fn apply_message_private_when_party_protection_c2_interacts_with_public_c1_fail() {
    c2_over_public_c1(PARTY_PROTECTION, &[b"c2"]);
}

#[test]
fn apply_message_private_when_tx_manager_returns_error_success() {
    let g = mock();
    let mut cfg = new_config();
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(None, None, Some("Error during receive"));
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

#[test]
fn apply_message_private_when_tx_manager_returns_empty_result_success() {
    let g = mock();
    let mut cfg = new_config();
    cfg.set_privacy_flag(STANDARD_PRIVATE).set_data(b"arbitrary encrypted payload hash");
    let msg = new_typical_private_message(&mut cfg);
    g.pm.when_receive(None, None, None);
    let result = ok(apply_message(&mut new_evm(&cfg), &msg, &mut unlimited_gp()));
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);
    g.pm.verify();
}

// ---------------------------------------------------------------------------- gas pool

/// Stub PTM of `verifyGasPoolCalculation`: `Some(payload)` is a party node, `None` a non-party
/// node (empty payload).
struct StubPm(Vec<u8>);

impl PrivateTransactionManager for StubPm {
    fn receive(&self, _data: &EncryptedPayloadHash) -> Result<Received, String> {
        Ok(Received {
            sender: String::new(),
            managed_parties: Vec::new(),
            data: Some(self.0.clone()),
            extra_metadata: Some(ExtraMetadata { privacy_flag: PrivacyFlagType(STANDARD_PRIVATE), ..Default::default() }),
        })
    }
}

fn verify_gas_pool_calculation(pm: StubPm) {
    let _lock = PRIVATE_P.lock().unwrap_or_else(|e| e.into_inner());
    set_private_transaction_manager(Some(Box::new(pm)));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_private_transaction_manager(None);
        }
    }
    let _reset = Reset;

    let tx_gas_limit = 100000u64;
    let mut gas_pool = GasPool::default();
    gas_pool.add_gas(200000);
    // this payload would give us 25288 intrinsic gas
    let arbitrary_encrypted_payload = "4ab80888354582b92ab442a317828386e4bf21ea4a38d1a9183fbb715f199475269d7686939017f4a6b28310d5003ebd8e012eade530b79e157657ce8dd9692a";
    let expected_gas_pool = 177988u64; // only intrinsic gas is deducted

    let db = rawdb::new_memory_database();
    let private_state = Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(db.clone())).unwrap());
    let public_state = Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(db)).unwrap());
    // privateCallMsg{callmsg{addr: Address{2}, to: &Address{}, ...}}: a private message sent by {2}
    struct FromTwo;
    impl Signer for FromTwo {
        fn sender(&self, _tx: &Transaction) -> quorum_types::Result<Address> {
            let mut a = [0u8; 20];
            a[0] = 2;
            Ok(Address(a))
        }
        fn signature_values(&self, _tx: &Transaction, _sig: &[u8]) -> quorum_types::Result<(U256, U256, U256)> {
            unimplemented!()
        }
        fn chain_id(&self) -> Option<U256> {
            None
        }
        fn hash(&self, _tx: &Transaction) -> Hash {
            unimplemented!()
        }
        fn id(&self) -> SignerId {
            SignerId::Frontier
        }
    }
    let mut ptx = Transaction::new_transaction(0, Address::ZERO, U256::ZERO, tx_gas_limit, U256::ZERO, hex2bytes(arbitrary_encrypted_payload));
    ptx.set_private();
    let msg = ptx.as_message(&FromTwo).unwrap();
    let header = dual_state_test_header();
    let ctx = quorum_core::evm::new_evm_block_context(&header, None, Some(&Address::ZERO));
    let tx_ctx = quorum_core::evm::new_evm_tx_context(&msg);
    let public: StateHandle = public_state.clone();
    let private: StateHandle = private_state.clone();
    let chain = Arc::new(quorum_params::QUORUM_TEST_CHAIN_CONFIG.clone());
    let mut evm = Evm::new(ctx, tx_ctx, public, private, chain, VmConfig::default());

    let tx = Transaction::new_transaction(0, Address::ZERO, U256::ZERO, tx_gas_limit, U256::ZERO, hex2bytes(arbitrary_encrypted_payload));
    evm.set_current_tx(Some(Arc::new(tx)));

    let arbitrary_balance = U256::from(100000000u64);
    public_state.set_balance(&evm.context.coinbase, &arbitrary_balance);
    public_state.set_balance(&msg.from(), &arbitrary_balance);

    let result = StateTransition::new(&mut evm, &msg, &mut gas_pool).transition_db().expect("TransitionDb");
    assert!(!result.failed(), "Transaction receipt status is 'failed', error == [{:?}]", result.err);

    assert_eq!(gas_pool.gas(), expected_gas_pool, "gas pool must be calculated correctly");
    assert_eq!(public_state.get_balance(&evm.context.coinbase), arbitrary_balance, "balance must not be changed");
    assert_eq!(public_state.get_balance(&msg.from()), arbitrary_balance, "balance must not be changed");
}

/// `dualStateTestHeader` of dual_state_test.go
fn dual_state_test_header() -> quorum_types::Header {
    quorum_types::Header { number: U256::ZERO, time: 43, difficulty: U256::from(1000488u64), gas_limit: 4700000, ..Default::default() }
}

#[test]
fn state_transition_transition_db_gas_pool_calculation_when_non_party_node_processing_private_transactions() {
    verify_gas_pool_calculation(StubPm(Vec::new()));
}

#[test]
fn state_transition_transition_db_gas_pool_calculation_when_party_node_processing_private_transactions() {
    verify_gas_pool_calculation(StubPm(hex2bytes("600a6000526001601ff300")));
}
