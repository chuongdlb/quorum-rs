//! The `mockPrivateTransactionManager` and `mockPSMR` of the Go tests.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use quorum_accounts::abi::bind::{BindError, ContractCaller, ContractFilterer, ContractTransactor, PendingContractCaller};

use quorum_common::{DecryptRequest, EncryptedPayloadHash};
use quorum_core::mps::{PrivateStateMetadata, PrivateStateMetadataResolver, PrivateStateType};
use quorum_private::engine::{ExtraMetadata, Feature, PrivacyGroup, PtmError};
use quorum_private::PrivateTransactionManager;
use quorum_accounts::abi::bind::{ContractBackend, PrivateTxArgs};
use quorum_accounts::ethereum::{CallMsg, FilterQuery};
use quorum_accounts::event::Subscription;
use quorum_common::{Address, Hash, U256};
use quorum_rpc::Context;
use quorum_types::{Log, PrivateStateIdentifier, Transaction};

pub type ReceiveResult = Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError>;

/// The results of `Receive`, `IsSender` and `DecryptPayload` are set by the tests; everything
/// else is "not in use" as in Go (`notinuse.PrivateTransactionManager` returns an error).
pub struct MockPtm {
    pub receive: Mutex<Option<ReceiveResult>>,
    /// answers by hash, used before `receive` when present
    pub receive_by_hash: Mutex<HashMap<EncryptedPayloadHash, ReceiveResult>>,
    pub is_sender: Mutex<Option<Result<bool, PtmError>>>,
    /// answers of `IsSender` by hash, used before `is_sender` when present
    pub is_sender_by_hash: Mutex<HashMap<EncryptedPayloadHash, bool>>,
    pub decrypt: Mutex<Option<Result<(Vec<u8>, ExtraMetadata), PtmError>>>,
    /// what `Send` was given: (data, from, to, extra)
    pub sent: Mutex<Vec<(Vec<u8>, String, Vec<String>, ExtraMetadata)>>,
    pub send_hash: Mutex<EncryptedPayloadHash>,
    pub encrypted: Mutex<Vec<(Vec<u8>, String, Vec<String>)>>,
    pub participants: Mutex<Result<Vec<String>, PtmError>>,
    pub mandatory: Mutex<Result<Vec<String>, PtmError>>,
}


fn not_in_use<T>() -> Result<T, PtmError> {
    Err(PtmError::new("not in use"))
}

impl Default for MockPtm {
    fn default() -> Self {
        MockPtm {
            receive: Mutex::new(None),
            receive_by_hash: Mutex::new(HashMap::new()),
            is_sender: Mutex::new(None),
            is_sender_by_hash: Mutex::new(HashMap::new()),
            decrypt: Mutex::new(None),
            sent: Mutex::new(Vec::new()),
            send_hash: Mutex::new(EncryptedPayloadHash::from_bytes(&[0x5e; 64])),
            encrypted: Mutex::new(Vec::new()),
            participants: Mutex::new(Err(PtmError::new("not in use"))),
            mandatory: Mutex::new(Err(PtmError::new("not in use"))),
        }
    }
}

impl MockPtm {
    pub fn new() -> Arc<MockPtm> {
        Arc::new(MockPtm::default())
    }
    pub fn with_receive(self: Arc<Self>, r: ReceiveResult) -> Arc<Self> {
        *self.receive.lock().unwrap() = Some(r);
        self
    }
    pub fn with_is_sender(self: Arc<Self>, r: Result<bool, PtmError>) -> Arc<Self> {
        *self.is_sender.lock().unwrap() = Some(r);
        self
    }
    pub fn with_decrypt(self: Arc<Self>, r: Result<Vec<u8>, PtmError>) -> Arc<Self> {
        *self.decrypt.lock().unwrap() = Some(r.map(|d| (d, ExtraMetadata::default())));
        self
    }
}

impl PrivateTransactionManager for MockPtm {
    fn name(&self) -> String {
        "mock".into()
    }
    fn has_feature(&self, _f: Feature) -> bool {
        false
    }
    fn send(&self, d: &[u8], f: &str, t: &[String], e: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        self.sent.lock().unwrap().push((d.to_vec(), f.to_string(), t.to_vec(), e.clone()));
        Ok((f.to_string(), t.to_vec(), *self.send_hash.lock().unwrap()))
    }
    fn store_raw(&self, _d: &[u8], _f: &str) -> Result<EncryptedPayloadHash, PtmError> {
        not_in_use()
    }
    fn send_signed_tx(&self, _d: &EncryptedPayloadHash, _t: &[String], _e: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        not_in_use()
    }
    fn receive(&self, d: &EncryptedPayloadHash) -> ReceiveResult {
        if let Some(r) = self.receive_by_hash.lock().unwrap().get(d) {
            return r.clone();
        }
        self.receive.lock().unwrap().clone().expect("Receive not set")
    }
    fn receive_raw(&self, _d: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError> {
        not_in_use()
    }
    fn is_sender(&self, h: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        if let Some(b) = self.is_sender_by_hash.lock().unwrap().get(h) {
            return Ok(*b);
        }
        self.is_sender.lock().unwrap().clone().expect("IsSender not set")
    }
    fn get_participants(&self, _h: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        self.participants.lock().unwrap().clone()
    }
    fn get_mandatory(&self, _h: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        self.mandatory.lock().unwrap().clone()
    }
    fn encrypt_payload(&self, d: &[u8], f: &str, t: &[String], _e: &ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        self.encrypted.lock().unwrap().push((d.to_vec(), f.to_string(), t.to_vec()));
        Ok(d.to_vec())
    }
    fn decrypt_payload(&self, _p: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError> {
        self.decrypt.lock().unwrap().clone().expect("DecryptPayload not set")
    }
    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        not_in_use()
    }
}

/// `mockPSMR`: `ResolveForManagedParty` answers a fixed value; `ResolveForUserContext` gives the
/// PSI of the context (the default one without) as the real resolver does for a known PSI.
pub struct MockPsmr {
    pub resolved: Result<Arc<PrivateStateMetadata>, String>,
    pub psis: Vec<PrivateStateIdentifier>,
}

impl MockPsmr {
    pub fn resolving(psm: Arc<PrivateStateMetadata>) -> MockPsmr {
        MockPsmr { resolved: Ok(psm), psis: vec![PrivateStateIdentifier::default_psi()] }
    }
}

impl PrivateStateMetadataResolver for MockPsmr {
    fn resolve_for_managed_party(&self, _managed_party: &str) -> Result<Arc<PrivateStateMetadata>, String> {
        self.resolved.clone()
    }
    fn resolve_for_user_context(&self, psi: Option<&PrivateStateIdentifier>) -> Result<Arc<PrivateStateMetadata>, String> {
        let id = psi.cloned().unwrap_or_else(PrivateStateIdentifier::default_psi);
        Ok(Arc::new(PrivateStateMetadata::new(id, "", "", PrivateStateType::Resident, Vec::new())))
    }
    fn psis(&self) -> Vec<PrivateStateIdentifier> {
        self.psis.clone()
    }
    fn not_include_any(&self, _psm: &PrivateStateMetadata, _managed_parties: &[String]) -> bool {
        false
    }
}

/// A backend that records the calls and transactions, and answers calls with canned data.
#[derive(Default)]
pub struct Recorder {
    pub answers: Mutex<BTreeMap<Vec<u8>, Vec<u8>>>,
    pub calls: Mutex<Vec<Vec<u8>>>,
    pub sent: Mutex<Vec<(Transaction, PrivateTxArgs)>>,
    /// what `PreparePrivateTransaction` was given: (data, privateFrom)
    pub prepared: Mutex<Vec<(Vec<u8>, String)>>,
    /// the log subscriptions: (query, sink)
    pub subs: Mutex<Vec<(FilterQuery, SyncSender<Log>)>>,
    pub unsubscribed: Arc<std::sync::atomic::AtomicUsize>,
}

impl ContractCaller for Recorder {
    fn code_at(&self, _: &Context, _: &Address, _: Option<&U256>) -> Result<Vec<u8>, BindError> {
        Ok(vec![1])
    }
    fn call_contract(&self, _: &Context, call: &CallMsg, _: Option<&U256>) -> Result<Vec<u8>, BindError> {
        self.calls.lock().unwrap().push(call.data.clone());
        Ok(self.answers.lock().unwrap().get(&call.data[..4].to_vec()).cloned().unwrap_or_default())
    }
    fn as_pending(&self) -> Option<&dyn PendingContractCaller> {
        Some(self)
    }
}

impl PendingContractCaller for Recorder {
    fn pending_code_at(&self, _: &Context, _: &Address) -> Result<Vec<u8>, BindError> {
        Ok(vec![1])
    }
    fn pending_call_contract(&self, ctx: &Context, call: &CallMsg) -> Result<Vec<u8>, BindError> {
        self.call_contract(ctx, call, None)
    }
}

impl ContractTransactor for Recorder {
    fn pending_code_at(&self, _: &Context, _: &Address) -> Result<Vec<u8>, BindError> {
        Ok(vec![1])
    }
    fn pending_nonce_at(&self, _: &Context, _: &Address) -> Result<u64, BindError> {
        Ok(7)
    }
    fn suggest_gas_price(&self, _: &Context) -> Result<U256, BindError> {
        Ok(U256::ZERO)
    }
    fn estimate_gas(&self, _: &Context, _: &CallMsg) -> Result<u64, BindError> {
        Ok(100000)
    }
    fn send_transaction(&self, _: &Context, tx: &Transaction, args: &PrivateTxArgs) -> Result<(), BindError> {
        self.sent.lock().unwrap().push((tx.clone(), args.clone()));
        Ok(())
    }
    fn prepare_private_transaction(&self, d: &[u8], f: &str) -> Result<EncryptedPayloadHash, BindError> {
        self.prepared.lock().unwrap().push((d.to_vec(), f.to_string()));
        Ok(EncryptedPayloadHash::from_bytes(&[0xaa]))
    }
    fn distribute_transaction(&self, _: &Context, _: &Transaction, _: &PrivateTxArgs) -> Result<String, BindError> {
        Ok(String::new())
    }
}

impl ContractFilterer for Recorder {
    fn filter_logs(&self, _: &Context, _: &FilterQuery) -> Result<Vec<Log>, BindError> {
        Ok(Vec::new())
    }
    fn subscribe_filter_logs(&self, _: &Context, q: &FilterQuery, sink: std::sync::mpsc::SyncSender<Log>) -> Result<Arc<dyn Subscription>, BindError> {
        self.subs.lock().unwrap().push((q.clone(), sink));
        let n = self.unsubscribed.clone();
        Ok(quorum_accounts::event::FuncSubscription::new(move || {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }))
    }
}


// ------------------------------------------------------------------------------------------
// the node: wallets, accounts manager, client, API backend, chain

use quorum_accounts::{Account, Error as AccountsError, Url, Wallet};

/// Go `MockWallet`: contains every account, signs by returning the transaction as is.
pub struct MockWallet {
    pub contains: bool,
}

impl Wallet for MockWallet {
    fn url(&self) -> Url {
        Url::default()
    }
    fn status(&self) -> Result<String, AccountsError> {
        unimplemented!()
    }
    fn open(&self, _p: &str) -> Result<(), AccountsError> {
        unimplemented!()
    }
    fn close(&self) -> Result<(), AccountsError> {
        unimplemented!()
    }
    fn accounts(&self) -> Vec<Account> {
        unimplemented!()
    }
    fn contains(&self, _a: &Account) -> bool {
        self.contains
    }
    fn derive(&self, _p: &quorum_accounts::DerivationPath, _pin: bool) -> Result<Account, AccountsError> {
        unimplemented!()
    }
    fn self_derive(&self, _b: Vec<quorum_accounts::DerivationPath>, _c: Option<Arc<dyn quorum_accounts::ethereum::ChainStateReader>>) {
        unimplemented!()
    }
    fn sign_data(&self, _a: &Account, _m: &str, _d: &[u8]) -> Result<Vec<u8>, AccountsError> {
        unimplemented!()
    }
    fn sign_data_with_passphrase(&self, _a: &Account, _p: &str, _m: &str, _d: &[u8]) -> Result<Vec<u8>, AccountsError> {
        unimplemented!()
    }
    fn sign_text(&self, _a: &Account, _t: &[u8]) -> Result<Vec<u8>, AccountsError> {
        unimplemented!()
    }
    fn sign_text_with_passphrase(&self, _a: &Account, _p: &str, _h: &[u8]) -> Result<Vec<u8>, AccountsError> {
        unimplemented!()
    }
    fn sign_tx(&self, _a: &Account, tx: &Transaction, _c: Option<&U256>) -> Result<Transaction, AccountsError> {
        Ok(tx.clone())
    }
    fn sign_tx_with_passphrase(&self, _a: &Account, _p: &str, _tx: &Transaction, _c: Option<&U256>) -> Result<Transaction, AccountsError> {
        unimplemented!()
    }
}

/// Go `MockBackend` (accounts backend).
pub struct MockWalletBackend {
    pub wallets: Vec<Arc<dyn Wallet>>,
}

impl quorum_accounts::Backend for MockWalletBackend {
    fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        self.wallets.clone()
    }
    fn subscribe(&self, _sink: SyncSender<quorum_accounts::WalletEvent>) -> Arc<dyn Subscription> {
        quorum_accounts::event::FuncSubscription::new(|| {})
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub fn account_manager(wallets: Vec<Arc<dyn Wallet>>) -> Arc<quorum_accounts::Manager> {
    Arc::new(quorum_accounts::Manager::new(quorum_accounts::Config { insecure_unlock_allowed: true }, vec![Arc::new(MockWalletBackend { wallets })]))
}

/// The in-process client of a PSI: the recording backend and the creation transaction.
pub struct MockNode {
    pub recorder: Arc<Recorder>,
    pub creation_tx: Mutex<Option<Transaction>>,
}

impl crate::backend::NodeClient for MockNode {
    fn backend(&self) -> Arc<dyn ContractBackend> {
        self.recorder.clone()
    }
    fn transaction_in_block(&self, _block_hash: &Hash, _tx_index: u64) -> Result<Transaction, String> {
        self.creation_tx.lock().unwrap().clone().ok_or_else(|| "not found".to_string())
    }
}

impl crate::backend::NodeConnector for MockNode {
    fn attach_with_psi(&self, _psi: &PrivateStateIdentifier) -> Arc<dyn crate::backend::NodeClient> {
        Arc::new(MockNode { recorder: self.recorder.clone(), creation_tx: Mutex::new(self.creation_tx.lock().unwrap().clone()) })
    }
}

/// `MockEthAPIBackend`.
pub struct MockHelper {
    pub psmr: Arc<MockPsmr>,
    pub privacy_marker: bool,
    pub multitenant: bool,
    pub proxy: Option<Arc<dyn quorum_ethapi::tx_api::ProxyClient>>,
}

impl crate::backend::ApiBackendHelper for MockHelper {
    fn psmr(&self) -> Arc<dyn PrivateStateMetadataResolver> {
        self.psmr.clone()
    }
    fn multi_tenant_enabled(&self) -> bool {
        self.multitenant
    }
    fn is_privacy_marker_transaction_creation_enabled(&self) -> bool {
        self.privacy_marker
    }
    fn proxy_client(&self) -> Option<Arc<dyn quorum_ethapi::tx_api::ProxyClient>> {
        self.proxy.clone()
    }
}

/// A chain with one state (the private state of every PSI is that state, the public one an empty state).
pub struct MockChain {
    pub sdb: Arc<quorum_state::StateDatabase>,
    pub private_root: Hash,
    pub public_root: Hash,
    pub block: Arc<quorum_types::Block>,
}

impl crate::state_fetcher::ChainAccessor for MockChain {
    fn get_block_by_hash(&self, _hash: &Hash) -> Option<Arc<quorum_types::Block>> {
        Some(self.block.clone())
    }
    fn state_at_psi(&self, root: &Hash, _psi: &PrivateStateIdentifier) -> Result<(Rc<quorum_state::StateDb>, Rc<quorum_state::StateDb>), String> {
        assert_eq!(*root, self.block.root());
        let public = quorum_state::StateDb::new(self.public_root, self.sdb.clone())?;
        let private = quorum_state::StateDb::new(self.private_root, self.sdb.clone())?;
        Ok((Rc::new(public), Rc::new(private)))
    }
    fn current_block(&self) -> Arc<quorum_types::Block> {
        self.block.clone()
    }
}

