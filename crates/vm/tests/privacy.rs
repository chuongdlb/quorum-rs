//! Ports of `core/vm/contracts_quorum_test.go` (privacy marker precompile) and
//! `core/vm/runtime/evm_privacy_test.go` (privacy enhancements, affected/created contracts).
//!
//! The Go tests use gomock expectations for the public state and a mocked private transaction
//! manager; here the public state is the in-memory state with its nonce call log, and the private
//! transaction manager is a stub `PrivateTransactionFetcher` (the `private` crate owns the real
//! `FetchPrivateTransaction`: `Receive` + JSON decoding).

use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_params::ChainConfig;
use quorum_types::{
    new_tx_privacy_metadata, HomesteadSigner, QuorumPrivateTxSigner, Signer, Transaction, PRIVACY_FLAG_STANDARD_PRIVATE, PRIVACY_FLAG_STATE_VALIDATION,
};
use quorum_vm::contract::AccountRef;
use quorum_vm::contracts_quorum::{set_private_transaction_fetcher, PrivacyMarker, PrivateTransactionFetcher};
use quorum_vm::evm::{BlockContext, Evm, InnerApplyFunc, TxContext};
use quorum_vm::interface::{MinimalApiState, StateDB};
use quorum_vm::interpreter::Config as VmConfig;
use quorum_vm::memstate::{MemoryStateDB, NonceCall};
use quorum_vm::runtime::{can_transfer, default_chain_config, transfer};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------------------------
// contracts_quorum_test.go

static FETCHER_LOCK: Mutex<()> = Mutex::new(());

fn sender() -> Address {
    let b = hex::decode("ed9d02e382b34818e88b88a309c7fe71e65f419d").unwrap();
    Address::from_slice(&b)
}

fn sender_key() -> quorum_crypto::PrivateKey {
    quorum_crypto::hex_to_ecdsa("e6181caaffff94a09d7e332fc8da9884d99902c7874eb74354bdcadf411929f1").unwrap()
}

fn tm_private_tx_hash() -> EncryptedPayloadHash {
    let h = quorum_crypto::keccak512(&[b"encrypted-private-tx"]);
    EncryptedPayloadHash::from_slice(&h)
}

fn pmt_data() -> Vec<u8> {
    let mut d = sender().0.to_vec();
    d.extend_from_slice(&quorum_crypto::keccak512(&[b"encrypted-private-tx"]));
    d
}

fn privacy_precompile() -> Address {
    quorum_vm::ext::quorum_common_privacy_precompile_address()
}

fn new_tx(data: Vec<u8>) -> Transaction {
    Transaction::new_transaction(0, privacy_precompile(), U256::ZERO, 0, U256::ZERO, data)
}

fn sign_with(tx: &Transaction, signer: &dyn Signer) -> Transaction {
    let hash = signer.hash(tx);
    let sig = quorum_crypto::sign(&hash.0, &sender_key()).unwrap();
    tx.with_signature(signer, &sig).unwrap()
}

fn signed_pmt() -> Transaction {
    let tx = sign_with(&new_tx(pmt_data()), &HomesteadSigner);
    assert!(tx.is_privacy_marker());
    tx
}

fn signed_private_tx() -> Transaction {
    let mut tx = new_tx(vec![]);
    tx.set_private();
    let signed = sign_with(&tx, &QuorumPrivateTxSigner);
    assert!(signed.is_private());
    signed
}

type FetchFn = dyn Fn() -> Result<Option<Transaction>, String> + Send + Sync;

struct StubFetcher(Box<FetchFn>);

impl PrivateTransactionFetcher for StubFetcher {
    fn fetch_private_transaction(&self, data: &[u8]) -> Result<Option<Transaction>, String> {
        // privacyManager.EXPECT().Receive(tmPrivateTxHash)
        assert_eq!(EncryptedPayloadHash::from_slice(data), tm_private_tx_hash());
        (self.0)()
    }
}

#[derive(Default)]
struct ApplierLog {
    called: bool,
    tx: Option<String>,
}

/// `stubInnerApplier` / `failingInnerApplier` / `nonceIncrementingInnerApplier`.
fn applier(log: Rc<RefCell<ApplierLog>>, fail: bool, state: Option<(Rc<MemoryStateDB>, u64)>) -> InnerApplyFunc {
    Rc::new(move |_evm: &mut Evm, tx: &Transaction| {
        let mut l = log.borrow_mut();
        l.called = true;
        l.tx = Some(tx.to_string());
        if let Some((st, nonce)) = &state {
            st.set_nonce(&sender(), *nonce);
        }
        if fail {
            Err("some error".to_string())
        } else {
            Ok(())
        }
    })
}

fn test_block_context() -> BlockContext {
    BlockContext {
        can_transfer: Arc::new(|db, a, v| can_transfer(db, a, v)),
        transfer: Arc::new(|db, s, r, v| transfer(db, s, r, v)),
        get_hash: Arc::new(|_| Hash::ZERO),
        coinbase: Address::ZERO,
        gas_limit: 0,
        block_number: U256::ZERO,
        time: U256::ZERO,
        difficulty: U256::ZERO,
    }
}

fn bare_evm(public: &Rc<MemoryStateDB>, tx: Option<Transaction>, inner: Option<InnerApplyFunc>) -> Evm {
    let mut evm = Evm::new(test_block_context(), TxContext::default(), public.clone(), public.clone(), Arc::new(default_chain_config()), VmConfig::default());
    evm.set_current_tx(tx.map(Arc::new));
    evm.inner_apply = inner;
    evm
}

fn run_pm(evm: &mut Evm) -> Result<Vec<u8>, quorum_vm::errors::VmError> {
    use quorum_vm::contracts_quorum::QuorumPrecompiledContract;
    PrivacyMarker.run(evm, &[])
}

#[test]
fn privacy_marker_run_unsupported_transaction_does_nothing() {
    let _g = FETCHER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_private_transaction_fetcher(Some(Box::new(StubFetcher(Box::new(|| panic!("fetcher must not be called"))))));

    let mut private_pmt = Transaction::new_transaction(0, privacy_precompile(), U256::ZERO, 0, U256::ZERO, vec![]);
    private_pmt.set_private();
    assert!(private_pmt.is_privacy_marker());
    assert!(private_pmt.is_private());

    let cases: Vec<(&str, Option<Transaction>)> = vec![
        ("is-nil", None),
        ("is-not-privacy-marker-tx", Some(Transaction::new_contract_creation(0, U256::ZERO, 0, U256::ZERO, vec![]))),
        ("is-private-privacy-marker-tx", Some(private_pmt)),
    ];
    for (name, tx) in cases {
        let public = Rc::new(MemoryStateDB::new());
        public.record_nonce_calls();
        let log = Rc::new(RefCell::new(ApplierLog::default()));
        let mut evm = bare_evm(&public, tx, Some(applier(log.clone(), false, None)));
        let got = run_pm(&mut evm).unwrap();
        assert!(!log.borrow().called, "{}", name);
        assert!(got.is_empty(), "{}", name);
        assert!(public.take_nonce_calls().is_empty(), "{}: SetNonce must not be called", name);
    }
    set_private_transaction_fetcher(None);
}

#[test]
fn privacy_marker_run_non_zero_evm_depth_does_nothing() {
    let _g = FETCHER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_private_transaction_fetcher(Some(Box::new(StubFetcher(Box::new(|| panic!("fetcher must not be called"))))));
    let pmt = Transaction::new_transaction(0, privacy_precompile(), U256::ZERO, 0, U256::ZERO, vec![]);
    assert!(pmt.is_privacy_marker());
    let public = Rc::new(MemoryStateDB::new());
    public.record_nonce_calls();
    let log = Rc::new(RefCell::new(ApplierLog::default()));
    let mut evm = bare_evm(&public, Some(pmt), Some(applier(log.clone(), false, None)));
    evm.set_depth(1);
    let got = run_pm(&mut evm).unwrap();
    assert!(!log.borrow().called);
    assert!(got.is_empty());
    assert!(public.take_nonce_calls().is_empty());
    set_private_transaction_fetcher(None);
}

#[test]
fn privacy_marker_run_invalid_transaction_nonce_unchanged() {
    let _g = FETCHER_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let public_tx = || Transaction::new_transaction(0, privacy_precompile(), U256::ZERO, 0, U256::ZERO, vec![]);
    assert!(!public_tx().is_private());
    let incorrectly_signed = || {
        let mut tx = Transaction::new_transaction(0, privacy_precompile(), U256::ZERO, 0, U256::ZERO, vec![]);
        tx.set_private();
        let invalid_sig = hex::decode("9bea4c4daac7c7c52e093e6a4c35dbbcf8856f1af7b059ba20253e70848d094f8a8fae537ce25ed8cb5af9adac3f141af69bd515bd2ba031522df09b97dd72b100").unwrap();
        let signed = tx.with_signature(&QuorumPrivateTxSigner, &invalid_sig).unwrap();
        assert!(signed.is_private());
        signed
    };

    type Resp = Box<FetchFn>;
    let cases: Vec<(&str, Resp)> = vec![
        ("privacy-manager-error", Box::new(|| Err("some error like node is down".to_string()))),
        ("non-participant", Box::new(|| Ok(None))),
        ("internal-tx-is-not-private", Box::new(move || Ok(Some(public_tx())))),
        ("internal-private-tx-has-invalid-signature", Box::new(move || Ok(Some(incorrectly_signed())))),
    ];
    for (name, resp) in cases {
        set_private_transaction_fetcher(Some(Box::new(StubFetcher(resp))));
        let public = Rc::new(MemoryStateDB::new());
        public.record_nonce_calls();
        let log = Rc::new(RefCell::new(ApplierLog::default()));
        // incrementNonceFunc must not be called
        let mut evm = bare_evm(&public, Some(signed_pmt()), Some(applier(log.clone(), false, Some((public.clone(), 1)))));
        let got = run_pm(&mut evm).unwrap();
        assert!(!log.borrow().called, "{}", name);
        assert!(got.is_empty(), "{}", name);
        assert!(public.take_nonce_calls().is_empty(), "{}: GetNonce/SetNonce must not be called", name);
    }
    set_private_transaction_fetcher(None);
}

#[test]
fn privacy_marker_run_supported_transaction_execution_fails_nonce_unchanged() {
    let _g = FETCHER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (name, fail) in [("internal-private-tx-execution-fails", true), ("internal-private-tx-execution-does-not-increment-nonce", false)] {
        set_private_transaction_fetcher(Some(Box::new(StubFetcher(Box::new(|| Ok(Some(signed_private_tx())))))));
        let public = Rc::new(MemoryStateDB::new());
        public.set_nonce(&sender(), 10);
        public.record_nonce_calls();
        let log = Rc::new(RefCell::new(ApplierLog::default()));
        let mut evm = bare_evm(&public, Some(signed_pmt()), Some(applier(log.clone(), fail, None)));
        let got = run_pm(&mut evm).unwrap();
        assert!(log.borrow().called, "{}", name);
        assert!(got.is_empty(), "{}", name);
        assert_eq!(
            public.take_nonce_calls(),
            vec![NonceCall::Get(sender()), NonceCall::Set(sender(), 9), NonceCall::Set(sender(), 10)],
            "{}",
            name
        );
        assert_eq!(log.borrow().tx.as_deref(), Some(signed_private_tx().to_string().as_str()), "{}", name);
    }
    set_private_transaction_fetcher(None);
}

#[test]
fn privacy_marker_run_supported_transaction_execution_succeeds_nonce_unchanged() {
    let _g = FETCHER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_private_transaction_fetcher(Some(Box::new(StubFetcher(Box::new(|| Ok(Some(signed_private_tx())))))));
    let public = Rc::new(MemoryStateDB::new());
    public.set_nonce(&sender(), 10);
    public.record_nonce_calls();
    let log = Rc::new(RefCell::new(ApplierLog::default()));
    // nonceIncrementingInnerApplier: SetNonce(sender, previous+1)
    let mut evm = bare_evm(&public, Some(signed_pmt()), Some(applier(log.clone(), false, Some((public.clone(), 10)))));
    let got = run_pm(&mut evm).unwrap();
    assert!(log.borrow().called);
    assert!(got.is_empty());
    assert_eq!(
        public.take_nonce_calls(),
        vec![NonceCall::Get(sender()), NonceCall::Set(sender(), 9), NonceCall::Set(sender(), 10), NonceCall::Set(sender(), 10)]
    );
    assert_eq!(log.borrow().tx.as_deref(), Some(signed_private_tx().to_string().as_str()));
    set_private_transaction_fetcher(None);
}

// ---------------------------------------------------------------------------------------------
// runtime/evm_privacy_test.go

const C1_SET: &str = "60fe47b1";
const C1_GET: &str = "6d4ce63c";
const C1_NEW_CONTRACT_C2: &str = "d7139463";

fn word(v: u64) -> Vec<u8> {
    let mut w = vec![0u8; 24];
    w.extend_from_slice(&v.to_be_bytes());
    w
}

fn addr_word(a: &Address) -> Vec<u8> {
    let mut w = vec![0u8; 12];
    w.extend_from_slice(&a.0);
    w
}

struct PrivCfg {
    public: Rc<MemoryStateDB>,
    private: Rc<MemoryStateDB>,
    chain: Arc<ChainConfig>,
    origin: Address,
    gas_limit: u64,
    stub_tx: Option<Arc<Transaction>>,
}

fn new_config() -> PrivCfg {
    let mut chain = default_chain_config();
    chain.is_quorum = true;
    chain.byzantium_block = Some(U256::ZERO);
    PrivCfg {
        public: Rc::new(MemoryStateDB::new()),
        private: Rc::new(MemoryStateDB::new()),
        chain: Arc::new(chain),
        origin: Address::ZERO,
        gas_limit: u64::MAX,
        stub_tx: None,
    }
}

fn typical_private_tx(cfg: &PrivCfg, flag: quorum_types::PrivacyFlagType) -> Arc<Transaction> {
    let mut tx = Transaction::new_transaction(0, Address::ZERO, U256::ZERO, cfg.gas_limit, U256::ZERO, b"arbitrary payload".to_vec());
    tx.set_private();
    tx.set_tx_privacy_metadata(Some(new_tx_privacy_metadata(flag)));
    Arc::new(tx)
}

fn new_evm(cfg: &PrivCfg) -> Evm {
    let mut evm = Evm::new(
        test_block_context(),
        TxContext { origin: cfg.origin, gas_price: U256::ZERO },
        cfg.public.clone(),
        cfg.private.clone(),
        cfg.chain.clone(),
        VmConfig::default(),
    );
    evm.set_current_tx(cfg.stub_tx.clone());
    evm
}

/// Returns the created address, and the EVM (for `AffectedContracts`).
fn create(cfg: &PrivCfg, input: Vec<u8>) -> (Address, Evm) {
    let mut evm = new_evm(cfg);
    let (_, address, _, err) = evm.create(&AccountRef(cfg.origin), input, cfg.gas_limit, &U256::ZERO);
    assert!(err.is_none(), "Create contract: {:?}", err);
    (address, evm)
}

fn call_fn(cfg: &PrivCfg, address: Address, input: Vec<u8>) -> (i64, Evm) {
    let mut evm = new_evm(cfg);
    // cfg.State.GetOrNewStateObject(cfg.Origin)
    cfg.public.add_balance(&cfg.origin, &U256::ZERO);
    let (ret, _, err) = evm.call(&AccountRef(cfg.origin), address, &input, cfg.gas_limit, &U256::ZERO);
    assert!(err.is_none(), "Execute: {:?}", err);
    let ret: Vec<u8> = ret.into_iter().skip_while(|b| *b == 0).collect();
    if ret.is_empty() {
        return (-1, evm);
    }
    let mut v = 0i64;
    for b in ret {
        v = (v << 8) | b as i64;
    }
    (v, evm)
}

fn c1_bytes() -> Vec<u8> {
    hex::decode(include_str!("data/privacy_c1.hex").trim()).unwrap()
}

fn c2_bytes() -> Vec<u8> {
    hex::decode(include_str!("data/privacy_c2.hex").trim()).unwrap()
}

fn create_c1(cfg: &PrivCfg, initial: u64) -> (Address, Evm) {
    let mut code = c1_bytes();
    code.extend(word(initial));
    create(cfg, code)
}

fn create_c2(cfg: &PrivCfg, c1: &Address) -> (Address, Evm) {
    let mut code = c2_bytes();
    code.extend(addr_word(c1));
    create(cfg, code)
}

fn sel(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

#[test]
fn privacy_enhancements_create_c1() {
    let mut cfg = new_config();
    cfg.stub_tx = Some(typical_private_tx(&cfg, PRIVACY_FLAG_STATE_VALIDATION));
    let initial = 42;

    let (c1, evm) = create_c1(&cfg, initial);
    assert!(evm.affected_contracts().is_empty(), "Contract C1 creation doesn't affect any other contract");
    let pm = evm.state_db.get_privacy_metadata(&c1).expect("Privacy Metadata must exist").expect("some");
    assert!(pm.privacy_flag.has(PRIVACY_FLAG_STATE_VALIDATION), "PrivacyFlag must be set");
    assert_eq!(EncryptedPayloadHash::from_slice(cfg.stub_tx.as_ref().unwrap().data()), pm.creation_tx_hash, "CreationTxHash must be set correctly");

    let (v, evm) = call_fn(&cfg, c1, sel(C1_GET));
    assert_eq!(v, initial as i64);
    let affected = evm.affected_contracts();
    assert_eq!(affected, vec![c1], "Calling C1.get() affects C1 contract itself");
}

#[test]
fn privacy_enhancements_create_c2() {
    let cfg = new_config();
    let initial = 30;
    let (c1, _) = create_c1(&cfg, initial);

    let (c2, evm) = create_c2(&cfg, &c1);
    assert!(evm.affected_contracts().is_empty(), "Contract C2 creation doesn't affect any other contract");

    let (v, evm) = call_fn(&cfg, c2, sel(C1_GET));
    assert_eq!(v, initial as i64);
    let affected = evm.affected_contracts();
    assert_eq!(affected.len(), 2, "Calling C2.get() affects 2 contracts");
    assert!(affected.contains(&c1), "Calling C2.get() affects C1");
    assert!(affected.contains(&c2), "Calling C2.get() affects C2");
}

#[test]
fn privacy_enhancements_create_c2_from_c1_function() {
    let cfg = new_config();
    let (c1, _) = create_c1(&cfg, 30);
    let mut input = sel(C1_NEW_CONTRACT_C2);
    input.extend(word(40));
    let (_, evm) = call_fn(&cfg, c1, input);
    assert_eq!(evm.affected_contracts(), vec![c1], "Calling C1.newContractC2() affects C1");
    let _ = C1_SET;
}

#[test]
fn privacy_enhancements_create_c1_standard_private() {
    let mut cfg = new_config();
    cfg.stub_tx = Some(typical_private_tx(&cfg, PRIVACY_FLAG_STANDARD_PRIVATE));
    let initial = 42;

    let (c1, evm) = create_c1(&cfg, initial);
    assert!(evm.affected_contracts().is_empty());
    assert!(evm.state_db.get_privacy_metadata(&c1).is_err(), "Privacy Metadata must not exist");

    let (v, evm) = call_fn(&cfg, c1, sel(C1_GET));
    assert_eq!(v, initial as i64);
    assert_eq!(evm.affected_contracts(), vec![c1], "Calling C1.get() affects C1 contract itself");
}
