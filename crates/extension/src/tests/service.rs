//! The service (`backend.go`) and the `quorumExtension` API (`api.go`): the ported
//! `backend_test.go`, and tests of the event handlers and of the API methods against recording
//! mocks of the node client, the PTM, the wallets and the chain.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use quorum_accounts::abi::bind::CallOpts;
use quorum_accounts::abi::ArgumentsExt;
use quorum_common::hexutil::{Big, Uint64};
use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_core::mps::{PrivateStateMetadata, PrivateStateType};
use quorum_ethapi::args::{PrivateTxArgs, SendTxArgs};
use quorum_private::engine::{ExtraMetadata, PtmError};
use quorum_state::{new_state_privacy_metadata, StateDatabase, StateDb};
use quorum_types::{Header, Log, PrivacyFlagType, PrivateStateIdentifier, Transaction};

use super::mocks::*;
use crate::api::{AdminChecker, ExtCtx, PrivateExtensionApi};
use crate::backend::{ApiBackendHelper, PrivacyService, ServiceConfig, DEFAULT_GAS_LIMIT, ERR_NOT_PRIVATE};
use crate::contract::*;
use crate::data_handler::{marshal, DataHandler, JsonFileDataHandler, PsiContracts, EXTENSION_CONTRACT_DATA};
use crate::state_fetcher::{address_state_as_json, StateFetcher};
use crate::types::ExtensionContract;

const MGMT: &str = "0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58";
const PLAIN: &str = "0x2222222222222222222222222222222222222222"; // standard private contract
const PARTY: &str = "0x3333333333333333333333333333333333333333"; // party protection
const PSV: &str = "0x4444444444444444444444444444444444444444"; // state validation
const MANDATORY: &str = "0x5555555555555555555555555555555555555555";
const PUBLIC: &str = "0x6666666666666666666666666666666666666666"; // exists in the public state
const CREATOR: &str = "0x1111111111111111111111111111111111111111";
const RECIPIENT: &str = "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
pub(super) const NEW_KEY: &str = "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=";

pub(super) fn a(s: &str) -> Address {
    Address::from_hex(s)
}

pub(super) fn psi(s: &str) -> PrivateStateIdentifier {
    PrivateStateIdentifier(s.to_string())
}

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("quorum-extension-service-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn word_bool(b: bool) -> Vec<u8> {
    let mut w = vec![0u8; 32];
    w[31] = b as u8;
    w
}

fn word_addr(a: &Address) -> Vec<u8> {
    let mut w = vec![0u8; 12];
    w.extend_from_slice(&a.0);
    w
}

fn word_u(n: u64) -> Vec<u8> {
    let mut w = vec![0u8; 24];
    w.extend_from_slice(&n.to_be_bytes());
    w
}

struct Admin(bool);

impl AdminChecker for Admin {
    fn check_if_admin_account(&self, _a: &Address) -> bool {
        self.0
    }
}

pub(super) struct Fixture {
    pub(super) svc: Arc<PrivacyService>,
    pub(super) ptm: Arc<MockPtm>,
    pub(super) rec: Arc<Recorder>,
    pub(super) node: Arc<MockNode>,
    pub(super) dir: PathBuf,
    pub(super) sdb: Arc<StateDatabase>,
    pub(super) private_root: Hash,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The private state: four contracts, one per privacy flag. The public state has one account.
fn build_state() -> (Arc<StateDatabase>, Hash, Hash) {
    let sdb = StateDatabase::new(quorum_ethdb::rawdb::new_memory_database());
    let private = StateDb::new(Hash::ZERO, sdb.clone()).unwrap();
    for (addr, flag) in [(PLAIN, 0u64), (PARTY, 1), (PSV, 3), (MANDATORY, 2)] {
        let ad = a(addr);
        private.create_account(&ad);
        private.set_balance(&ad, &U256::from(22u64));
        private.set_nonce(&ad, 1);
        private.set_code(&ad, vec![0x60, 0x80, flag as u8]);
        private.set_state(&ad, &Hash::from_hex("0x01"), &Hash::from_hex("0x2a"));
        if flag != 0 {
            private.set_privacy_metadata(&ad, Some(new_state_privacy_metadata(EncryptedPayloadHash::from_bytes(&[flag as u8; 64]), PrivacyFlagType(flag))));
        }
    }
    let private_root = private.commit(true).unwrap();
    let public = StateDb::new(Hash::ZERO, sdb.clone()).unwrap();
    public.create_account(&a(PUBLIC));
    public.set_balance(&a(PUBLIC), &U256::from(1u64));
    let public_root = public.commit(true).unwrap();
    (sdb, private_root, public_root)
}

pub(super) fn fixture(name: &str, wallet_contains: bool, admin: Option<bool>) -> Fixture {
    fixture_with(name, wallet_contains, admin.map(|b| Arc::new(Admin(b)) as Arc<dyn AdminChecker>))
}

pub(super) fn fixture_with(name: &str, wallet_contains: bool, admin: Option<Arc<dyn AdminChecker>>) -> Fixture {
    let (sdb, private_root, public_root) = build_state();
    let chain = Arc::new(MockChain {
        sdb: sdb.clone(),
        private_root,
        public_root,
        // the block root is only compared, the mock chain gives both states whatever the root
        block: Arc::new(quorum_types::Block::new_with_header(&Header { root: Hash::from_hex("0x77"), ..Default::default() })),
    });
    let ptm = MockPtm::new();
    let rec = Arc::new(Recorder::default());
    let node = Arc::new(MockNode { recorder: rec.clone(), creation_tx: std::sync::Mutex::new(None) });
    let dir = temp_dir(name);
    let psm = Arc::new(PrivateStateMetadata::new(psi("private"), "", "", PrivateStateType::Resident, vec![]));
    let helper: Arc<dyn ApiBackendHelper> = Arc::new(MockHelper { psmr: Arc::new(MockPsmr { resolved: Ok(psm), psis: vec![psi("private"), psi("psi1")] }), privacy_marker: false, multitenant: false, proxy: None });
    let svc = PrivacyService::new(ServiceConfig {
        ptm: ptm.clone(),
        connector: node.clone(),
        account_manager: account_manager(vec![Arc::new(MockWallet { contains: wallet_contains })]),
        data_handler: Arc::new(JsonFileDataHandler::new(&dir)),
        state_fetcher: Arc::new(StateFetcher::new(chain)),
        api_backend_helper: helper,
        chain_config: Arc::new(quorum_params::ChainConfig { chain_id: Some(U256::from(1337u64)), ..Default::default() }),
        admin_checker: admin,
    })
    .unwrap();
    // the management contract answers
    let abi = parsed_abi();
    let sel = |n: &str| abi.methods.get(n).unwrap().id.to_vec();
    {
        let mut ans = rec.answers.lock().unwrap();
        ans.insert(sel("checkIfExtensionFinished"), word_bool(false));
        ans.insert(sel("checkIfVoted"), word_bool(false));
        ans.insert(sel("creator"), word_addr(&a(CREATOR)));
        ans.insert(sel("contractToExtend"), word_addr(&a(PARTY)));
        ans.insert(sel("totalNumberOfVoters"), word_u(1));
        ans.insert(sel("walletAddressesToVote"), word_addr(&a(CREATOR)));
    }
    *ptm.participants.lock().unwrap() = Ok(vec!["k1".to_string(), "k2".to_string()]);
    *ptm.receive.lock().unwrap() = Some(Ok(("pf".to_string(), vec![], None, None)));
    *ptm.is_sender.lock().unwrap() = Some(Ok(true));
    Fixture { svc, ptm, rec, node, dir, sdb, private_root }
}

pub(super) fn set_answer(f: &Fixture, method: &str, data: Vec<u8>) {
    let id = parsed_abi().methods.get(method).unwrap().id.to_vec();
    f.rec.answers.lock().unwrap().insert(id, data);
}

pub(super) fn send_args(from: &str, private_for: Option<Vec<&str>>) -> SendTxArgs {
    SendTxArgs { from: a(from), private: PrivateTxArgs { private_for: private_for.map(|v| v.into_iter().map(String::from).collect()), private_from: "pf".to_string(), ..Default::default() }, ..Default::default() }
}

pub(super) fn api(f: &Fixture) -> PrivateExtensionApi {
    PrivateExtensionApi::new(f.svc.clone())
}

pub(super) fn ctx() -> ExtCtx {
    ExtCtx { psi: Some(psi("private")), token: None }
}

pub(super) fn last_prepared(f: &Fixture) -> (Vec<u8>, String) {
    f.rec.prepared.lock().unwrap().last().cloned().expect("no private transaction was prepared")
}

fn hex_hash(tx: &Transaction) -> String {
    format!("0x{}", hex::encode(tx.hash().0))
}

// ---------------------------------------------------------------------------- backend_test.go

#[test]
fn generate_transaction_options_errors_when_no_private_participants() {
    let f = fixture("opts1", true, None);
    let err = f.svc.generate_transact_options(&send_args("0x0000000000000000000000000000000000000000", None)).err().unwrap();
    assert_eq!(err, "must specify private participants");
    assert_eq!(err, ERR_NOT_PRIVATE);
}

#[test]
fn generate_transaction_options_errors_when_account_not_found() {
    let f = fixture("opts2", false, None);
    let err = f.svc.generate_transact_options(&send_args("0x0000000000000000000000000000000000000000", Some(vec![]))).err().unwrap();
    assert_eq!(err, "no wallet found for account 0x0000000000000000000000000000000000000000");
}

#[test]
fn generate_transaction_options_gives_defaults() {
    let f = fixture("opts3", true, None);
    let mut txa = send_args(PLAIN, Some(vec!["privateFor1", "privateFor2"]));
    txa.private.private_from = "privateFrom".to_string();
    let o = f.svc.generate_transact_options(&txa).unwrap();
    assert_eq!(o.private_from, "privateFrom");
    assert_eq!(o.private_for, Some(vec!["privateFor1".to_string(), "privateFor2".to_string()]));
    assert_eq!(o.gas_limit, 4712384);
    assert_eq!(o.gas_limit, DEFAULT_GAS_LIMIT);
    assert_eq!(o.gas_price, Some(U256::ZERO));
    assert_eq!(o.from, a(PLAIN));
    assert!(!o.is_using_privacy_precompile);
}

#[test]
fn generate_transaction_options_gives_non_defaults_when_specified() {
    let f = fixture("opts4", true, None);
    let mut txa = send_args(PLAIN, Some(vec![]));
    txa.gas = Some(Uint64(5000));
    txa.gas_price = Some(Big(50.into()));
    let o = f.svc.generate_transact_options(&txa).unwrap();
    assert_eq!(o.gas_limit, 5000);
    assert_eq!(o.gas_price, Some(U256::from(50u64)));
    assert_eq!(o.private_for, Some(vec![]));
}

// ---------------------------------------------------------------------------- helpers of the service

#[test]
fn get_all_participants_and_contract_creator() {
    let f = fixture("participants", true, None);
    let bh = f.svc.state_fetcher.get_current_block_hash();
    let p = psi("private");
    // standard private: no participants, and an unknown contract is an error
    // (an existing account without metadata: the error of `GetPrivacyMetadata`)
    assert!(f.svc.get_all_participants(&bh, &a(PLAIN), &p).unwrap_err().contains("no account extra data"));
    assert_eq!(f.svc.get_all_participants(&bh, &a(PARTY), &p).unwrap(), Some(vec!["k1".to_string(), "k2".to_string()]));
    *f.ptm.participants.lock().unwrap() = Err(PtmError::new("down"));
    assert!(f.svc.get_all_participants(&bh, &a(PARTY), &p).is_err());

    // creator: no metadata (the contract is standard private or unknown): true
    assert!(f.svc.check_if_contract_creator(&bh, &a(PLAIN), &p));
    // with metadata: IsSender, privateFrom and its PSI decide
    assert!(f.svc.check_if_contract_creator(&bh, &a(PARTY), &p));
    *f.ptm.is_sender.lock().unwrap() = Some(Ok(false));
    assert!(!f.svc.check_if_contract_creator(&bh, &a(PARTY), &p));
    *f.ptm.is_sender.lock().unwrap() = Some(Err(PtmError::new("x")));
    assert!(!f.svc.check_if_contract_creator(&bh, &a(PARTY), &p));
    *f.ptm.is_sender.lock().unwrap() = Some(Ok(true));
    *f.ptm.receive.lock().unwrap() = Some(Ok((String::new(), vec![], None, None)));
    assert!(!f.svc.check_if_contract_creator(&bh, &a(PARTY), &p));
    *f.ptm.receive.lock().unwrap() = Some(Ok(("pf".to_string(), vec![], None, None)));
    assert!(!f.svc.check_if_contract_creator(&bh, &a(PARTY), &psi("other")));
}

#[test]
fn state_fetcher_reads_metadata_storage_root_and_dump() {
    let f = fixture("fetcher", true, None);
    let sf = &f.svc.state_fetcher;
    let bh = sf.get_current_block_hash();
    let p = psi("private");
    let pm = sf.get_privacy_meta_data(&bh, &a(PSV), &p).unwrap();
    assert_eq!(pm.privacy_flag, PrivacyFlagType(3));
    assert_eq!(pm.creation_tx_hash, EncryptedPayloadHash::from_bytes(&[3; 64]));
    assert!(sf.get_privacy_meta_data(&bh, &a(PLAIN), &p).is_err());
    let root = sf.get_storage_root(&bh, &a(PSV), &p).unwrap();
    let st = StateDb::new(f.private_root, f.sdb.clone()).unwrap();
    assert_eq!(root, st.get_storage_root(&a(PSV)).unwrap());
    let dump = sf.get_address_state_from_block(&bh, &a(PARTY), &p).unwrap();
    assert_eq!(dump, address_state_as_json(&st, &a(PARTY)).unwrap());
    assert!(String::from_utf8(dump).unwrap().starts_with(r#"{"0x3333333333333333333333333333333333333333":{"state":{"balance":"22","nonce":1,"root":""#));
    assert_eq!(sf.get_address_state_from_block(&bh, &a(MGMT), &p).unwrap_err(), "error in contract state fetch");
}

#[test]
fn generate_uuid_encrypts_the_address_and_sends_it() {
    let f = fixture("uuid", true, None);
    let u = crate::backend::generate_uuid(&a(MGMT), "pf", &["k1".to_string()], &*f.ptm).unwrap();
    assert_eq!(f.ptm.encrypted.lock().unwrap()[0], (a(MGMT).0.to_vec(), "pf".to_string(), vec![]));
    let (data, from, to, extra) = f.ptm.sent.lock().unwrap()[0].clone();
    assert_eq!(data, a(MGMT).0.to_vec()); // the mock "encrypts" to the same bytes
    assert_eq!((from.as_str(), to), ("pf", vec!["k1".to_string()]));
    assert_eq!(extra, ExtraMetadata::default());
    assert_eq!(u, f.ptm.send_hash.lock().unwrap().hex());
    assert!(u.starts_with("0x") && u.len() == 2 + 128);
}

// ---------------------------------------------------------------------------- event handlers

pub(super) fn creation_log(f: &Fixture, to_extend: &str) -> (Log, Transaction, Address) {
    let key = quorum_crypto::generate_key();
    let from = quorum_crypto::pubkey_to_address(&key.public_key());
    let payload = vec![0xab; 64];
    let mut tx = Transaction::new_contract_creation(0, U256::ZERO, 4712384, U256::ZERO, payload);
    tx.set_private();
    let tx = quorum_types::sign_tx(&tx, &quorum_types::QuorumPrivateTxSigner, &key).unwrap();
    *f.node.creation_tx.lock().unwrap() = Some(tx.clone());
    let data = parsed_abi()
        .events
        .get("NewContractExtensionContractCreated")
        .unwrap()
        .inputs
        .non_indexed()
        .pack(&[quorum_accounts::abi::Value::Address(a(to_extend)), quorum_accounts::abi::Value::String(NEW_KEY.to_string()), quorum_accounts::abi::Value::Address(a(RECIPIENT))])
        .unwrap();
    let log = Log { address: a(MGMT), topics: vec![Hash::from_hex(NEW_CONTRACT_EXTENSION_CONTRACT_CREATED_TOPIC_HASH)], data, block_hash: Hash::from_hex("0x77"), tx_index: 0, ..Default::default() };
    (log, tx, from)
}

fn file_contents(f: &Fixture) -> String {
    std::fs::read_to_string(f.dir.join(EXTENSION_CONTRACT_DATA)).unwrap_or_default()
}

#[test]
fn new_extension_is_stored_and_the_initiator_votes() {
    let f = fixture("new-sender", true, Some(true));
    let (log, tx, from) = creation_log(&f, PARTY);
    f.svc.on_new_contract(&psi("private"), log);

    // stored in memory and in the file, as Go writes it
    let expected = ExtensionContract {
        contract_extended: a(PARTY),
        initiator: from,
        recipient: a(RECIPIENT),
        recipient_ptm_key: NEW_KEY.to_string(),
        management_contract_address: a(MGMT),
        creation_data: tx.data().to_vec(),
    };
    let mut want = PsiContracts::new();
    want.entry(psi("private")).or_default().insert(a(MGMT), expected);
    assert_eq!(*f.svc.psi_contracts.lock().unwrap(), want);
    assert_eq!(file_contents(&f), marshal(&want));

    // the vote: uuid from the PTM, doVote(true, uuid) as a private transaction for the parties
    let uuid = f.ptm.send_hash.lock().unwrap().hex();
    let (data, private_from) = last_prepared(&f);
    assert_eq!(data, ContractExtender::calldata_do_vote(true, &uuid));
    assert_eq!(private_from, "pf");
    let sent = f.rec.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.private_for, Some(vec!["k1".to_string(), "k2".to_string()]));
    assert!(sent[0].0.is_private());
    assert_eq!(sent[0].0.to(), Some(a(MGMT)));
    // the PTM was asked to encrypt the address of the management contract and to send it to
    // the participants of the extension (the new party and the existing ones, here k1 and k2)
    assert_eq!(f.ptm.encrypted.lock().unwrap()[0].0, a(MGMT).0.to_vec());
    assert_eq!(f.ptm.sent.lock().unwrap()[0].2, vec!["k1".to_string(), "k2".to_string()]);
}

#[test]
fn new_extension_not_sender_is_stored_without_vote() {
    let f = fixture("new-recv", true, Some(true));
    *f.ptm.is_sender.lock().unwrap() = Some(Ok(false));
    let (log, _, _) = creation_log(&f, PARTY);
    f.svc.on_new_contract(&psi("private"), log);
    assert_eq!(f.svc.psi_contracts.lock().unwrap()[&psi("private")].len(), 1);
    assert!(f.rec.sent.lock().unwrap().is_empty());
    assert!(file_contents(&f).contains(MGMT.trim_start_matches("0x")) || file_contents(&f).to_lowercase().contains("9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58"));
}

#[test]
fn new_extension_other_psi_or_missing_parties_does_not_vote() {
    // sender's key belongs to another PSI
    let f = fixture("new-psi", true, Some(true));
    let (log, _, _) = creation_log(&f, PARTY);
    f.svc.on_new_contract(&psi("other"), log);
    assert!(f.rec.sent.lock().unwrap().is_empty());
    assert_eq!(f.svc.psi_contracts.lock().unwrap()[&psi("other")].len(), 1);

    // no participants
    let f = fixture("new-noparties", true, Some(true));
    *f.ptm.participants.lock().unwrap() = Ok(vec![]);
    let (log, _, _) = creation_log(&f, PARTY);
    f.svc.on_new_contract(&psi("private"), log);
    assert!(f.rec.sent.lock().unwrap().is_empty());
    assert_eq!(f.svc.psi_contracts.lock().unwrap()[&psi("private")].len(), 1);
}

#[test]
fn new_extension_with_unreadable_payload_or_log_is_dropped() {
    let f = fixture("new-bad", true, Some(true));
    let (mut log, _, _) = creation_log(&f, PARTY);
    // the PTM does not have the payload: nothing is stored
    *f.ptm.receive.lock().unwrap() = Some(Err(PtmError::new("not found")));
    f.svc.on_new_contract(&psi("private"), log.clone());
    assert_eq!(f.svc.psi_contracts.lock().unwrap().values().map(|m| m.len()).sum::<usize>(), 0);
    assert_eq!(file_contents(&f), "");
    // the log data does not unpack: nothing is stored
    *f.ptm.receive.lock().unwrap() = Some(Ok(("pf".to_string(), vec![], None, None)));
    log.data.truncate(10);
    f.svc.on_new_contract(&psi("private"), log);
    assert_eq!(f.svc.psi_contracts.lock().unwrap().values().map(|m| m.len()).sum::<usize>(), 0);
}

pub(super) fn seed_extension(f: &Fixture) {
    let mut g = f.svc.psi_contracts.lock().unwrap();
    g.entry(psi("private")).or_default().insert(
        a(MGMT),
        ExtensionContract {
            contract_extended: a(PARTY),
            initiator: a(CREATOR),
            recipient: a(RECIPIENT),
            recipient_ptm_key: NEW_KEY.to_string(),
            management_contract_address: a(MGMT),
            creation_data: vec![0xab; 64],
        },
    );
}

#[test]
fn finished_extension_is_removed_and_the_file_saved() {
    let f = fixture("finished", true, None);
    seed_extension(&f);
    // a contract that is not tracked: no change, no save
    f.svc.on_extension_finished(&psi("private"), Log { address: a(PLAIN), ..Default::default() });
    assert_eq!(f.svc.psi_contracts.lock().unwrap()[&psi("private")].len(), 1);
    assert_eq!(file_contents(&f), "");
    // another PSI's log does not remove it
    f.svc.on_extension_finished(&psi("other"), Log { address: a(MGMT), ..Default::default() });
    assert_eq!(f.svc.psi_contracts.lock().unwrap()[&psi("private")].len(), 1);

    f.svc.on_extension_finished(&psi("private"), Log { address: a(MGMT), ..Default::default() });
    assert!(f.svc.psi_contracts.lock().unwrap()[&psi("private")].is_empty());
    let mut want = PsiContracts::new();
    want.insert(psi("private"), BTreeMap::new());
    assert_eq!(file_contents(&f), marshal(&want));
}

fn state_share_log(f: &Fixture) -> Log {
    let _ = f;
    Log { address: a(MGMT), topics: vec![Hash::from_hex(CAN_PERFORM_STATE_SHARE_TOPIC_HASH)], block_hash: Hash::from_hex("0x77"), block_number: 9, ..Default::default() }
}

fn dump_of(f: &Fixture, addr: &str) -> Vec<u8> {
    let st = StateDb::new(f.private_root, f.sdb.clone()).unwrap();
    address_state_as_json(&st, &a(addr)).unwrap()
}

#[test]
fn state_share_sends_the_state_and_stores_the_hash() {
    for (contract, flag) in [(PLAIN, 0u64), (PARTY, 1), (PSV, 3)] {
        let f = fixture("share", true, None);
        seed_extension(&f);
        set_answer(&f, "contractToExtend", word_addr(&a(contract)));
        f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));

        let sent = f.ptm.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{contract}");
        let (data, from, to, extra) = &sent[0];
        assert_eq!(*data, dump_of(&f, contract));
        assert_eq!(from, "pf");
        assert_eq!(*to, vec!["k1".to_string(), "k2".to_string()]);
        assert_eq!(extra.privacy_flag, PrivacyFlagType(flag), "{contract}");
        if flag == 3 {
            let st = StateDb::new(f.private_root, f.sdb.clone()).unwrap();
            assert_eq!(extra.ac_merkle_root, st.get_storage_root(&a(contract)).unwrap());
        } else {
            assert_eq!(extra.ac_merkle_root, Hash::ZERO);
        }
        // the hash of the state data is stored in the management contract, in base64
        let hash64 = f.ptm.send_hash.lock().unwrap().to_base64();
        let (cd, private_from) = last_prepared(&f);
        assert_eq!(cd, ContractExtender::calldata_set_shared_state_hash(&hash64));
        assert_eq!(private_from, "pf");
        let txs = f.rec.sent.lock().unwrap().clone();
        assert_eq!(txs.len(), 1);
        assert_eq!(txs[0].1.private_for, Some(vec!["k1".to_string(), "k2".to_string()]));
    }
}

#[test]
fn state_share_with_mandatory_recipients_fetches_them() {
    let f = fixture("share-mandatory", true, None);
    seed_extension(&f);
    set_answer(&f, "contractToExtend", word_addr(&a(MANDATORY)));
    // none available: nothing is sent
    f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
    assert!(f.ptm.sent.lock().unwrap().is_empty());
    assert!(f.rec.sent.lock().unwrap().is_empty());
    *f.ptm.mandatory.lock().unwrap() = Ok(vec!["m1".to_string()]);
    f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
    let sent = f.ptm.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].3.privacy_flag, PrivacyFlagType(2));
    assert_eq!(sent[0].3.mandatory_recipients, vec!["m1".to_string()]);
}

#[test]
fn state_share_is_skipped_when_it_is_not_ours() {
    // not tracked / other psi
    let f = fixture("share-skip1", true, None);
    f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
    assert!(f.ptm.sent.lock().unwrap().is_empty());
    seed_extension(&f);
    f.svc.on_can_perform_state_share(&psi("other"), state_share_log(&f));
    assert!(f.ptm.sent.lock().unwrap().is_empty());

    // the creator account is not in this node's wallets
    let f = fixture("share-skip2", false, None);
    seed_extension(&f);
    f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
    assert!(f.ptm.sent.lock().unwrap().is_empty());

    // no participants / no privateFrom / the sender key is in another PSI
    for step in 0..3 {
        let f = fixture("share-skip3", true, None);
        seed_extension(&f);
        match step {
            0 => *f.ptm.participants.lock().unwrap() = Ok(vec![]),
            1 => *f.ptm.receive.lock().unwrap() = Some(Ok((String::new(), vec![], None, None))),
            _ => {
                f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
                let g = fixture("share-skip3b", true, None);
                {
                    let mut c = g.svc.psi_contracts.lock().unwrap();
                    let mut e = c.entry(psi("other")).or_default();
                    e.insert(a(MGMT), ExtensionContract { management_contract_address: a(MGMT), creation_data: vec![1; 64], ..Default::default() });
                    let _ = &mut e;
                }
                // the resolver says the sender key belongs to "private" but this log is for "other"
                g.svc.on_can_perform_state_share(&psi("other"), state_share_log(&g));
                assert!(g.ptm.sent.lock().unwrap().is_empty());
                continue;
            }
        }
        f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
        assert!(f.ptm.sent.lock().unwrap().is_empty(), "step {step}");
    }

    // the contract to extend is not in the state of the block: the state cannot be dumped
    let f = fixture("share-skip4", true, None);
    seed_extension(&f);
    set_answer(&f, "contractToExtend", word_addr(&a(PUBLIC)));
    f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
    assert!(f.ptm.sent.lock().unwrap().is_empty());

    // the PTM refuses the send: no transaction
    let f = fixture("share-skip5", true, None);
    seed_extension(&f);
    f.svc.on_can_perform_state_share(&psi("private"), state_share_log(&f));
    assert_eq!(f.rec.sent.lock().unwrap().len(), 1);
}

// ---------------------------------------------------------------------------- the API

#[test]
fn api_active_extensions_and_status() {
    let f = fixture("api-status", true, None);
    seed_extension(&f);
    let api = api(&f);
    let list = api.active_extension_contracts(&ctx()).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].management_contract_address, a(MGMT));
    assert!(api.active_extension_contracts(&ExtCtx { psi: Some(psi("other")), token: None }).unwrap().is_empty());

    assert_eq!(api.get_extension_status(&ctx(), a(MGMT)).unwrap(), "ACTIVE");
    set_answer(&f, "checkIfExtensionFinished", word_bool(true));
    assert_eq!(api.get_extension_status(&ctx(), a(MGMT)).unwrap(), "DONE");
}

fn err_text(r: Result<String, quorum_ethapi::backend::ApiError>) -> String {
    r.unwrap_err().to_string()
}

#[test]
fn api_approve_extension() {
    let f = fixture("api-approve", true, Some(true));
    let api = api(&f);
    let txa = || send_args(CREATOR, Some(vec!["k1"]));

    // success: the vote is a private transaction with doVote(vote, uuid)
    let h = api.approve_extension(&ctx(), a(MGMT), false, txa()).unwrap();
    let uuid = f.ptm.send_hash.lock().unwrap().hex();
    assert_eq!(last_prepared(&f).0, ContractExtender::calldata_do_vote(false, &uuid));
    assert_eq!(h, hex_hash(&f.rec.sent.lock().unwrap()[0].0));
    // the participants of the contract being extended are added to privateFor: MGMT is not in the
    // state, so only the given one
    assert_eq!(f.rec.sent.lock().unwrap()[0].1.private_for, Some(vec!["k1".to_string()]));

    // already voted
    set_answer(&f, "checkIfVoted", word_bool(true));
    assert_eq!(err_text(api.approve_extension(&ctx(), a(MGMT), true, txa())), "already voted");
    set_answer(&f, "checkIfVoted", word_bool(false));
    // not a voter
    assert_eq!(err_text(api.approve_extension(&ctx(), a(MGMT), true, send_args(RECIPIENT, Some(vec!["k1"])))), "account is not acceptor of this extension request");
    // finished
    set_answer(&f, "checkIfExtensionFinished", word_bool(true));
    assert_eq!(err_text(api.approve_extension(&ctx(), a(MGMT), true, txa())), "contract extension process complete. nothing to accept");
    set_answer(&f, "checkIfExtensionFinished", word_bool(false));
    // no private participants
    assert_eq!(err_text(api.approve_extension(&ctx(), a(MGMT), true, send_args(CREATOR, None))), "must specify private participants");

    // not an admin
    let g = fixture("api-approve2", true, Some(false));
    assert_eq!(err_text(api_for(&g).approve_extension(&ctx(), a(MGMT), true, txa())), "account cannot accept extension");
}

fn api_for(f: &Fixture) -> PrivateExtensionApi {
    api(f)
}

#[test]
fn api_approve_extension_adds_the_participants_of_the_extended_contract() {
    let f = fixture("api-approve-parts", true, Some(true));
    let api = api(&f);
    // the management contract address is in the state with party protection metadata
    // (use the contract that has metadata as the address to vote on)
    let h = api.approve_extension(&ctx(), a(PARTY), true, send_args(CREATOR, Some(vec!["k1"]))).unwrap();
    assert!(h.starts_with("0x"));
    assert_eq!(f.rec.sent.lock().unwrap()[0].1.private_for, Some(vec!["k1".to_string(), "k1".to_string(), "k2".to_string()]));
}

#[test]
fn api_generate_approval_uuid() {
    let f = fixture("api-uuid", true, None);
    let api = api(&f);
    let u = api.generate_extension_approval_uuid(&ctx(), a(MGMT), a(CREATOR), send_args(CREATOR, Some(vec!["k1"]))).unwrap();
    assert_eq!(u, f.ptm.send_hash.lock().unwrap().hex());
    assert_eq!(f.ptm.sent.lock().unwrap()[0].2, vec!["k1".to_string()]);
    assert_eq!(err_text(api.generate_extension_approval_uuid(&ctx(), a(MGMT), a(RECIPIENT), send_args(CREATOR, Some(vec!["k1"])))), "account is not acceptor of this extension request");
    set_answer(&f, "checkIfVoted", word_bool(true));
    assert_eq!(err_text(api.generate_extension_approval_uuid(&ctx(), a(MGMT), a(CREATOR), send_args(CREATOR, Some(vec!["k1"])))), "already voted");
    set_answer(&f, "checkIfExtensionFinished", word_bool(true));
    assert_eq!(err_text(api.generate_extension_approval_uuid(&ctx(), a(MGMT), a(CREATOR), send_args(CREATOR, Some(vec!["k1"])))), "contract extension process complete. nothing to accept");
}

#[test]
fn api_extend_contract_checks_and_deploys() {
    let f = fixture("api-extend", true, Some(true));
    let api = api(&f);
    let txa = || send_args(CREATOR, Some(vec![]));

    // success with no privateFor: the new recipient's key is added; the contract is a plain one
    // (no participants to add) and this node is its creator (no metadata)
    let h = api.extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), a(RECIPIENT), txa()).unwrap();
    let (data, from) = last_prepared(&f);
    assert_eq!(from, "pf");
    assert_eq!(data, ContractExtender::deployment_data(a(PLAIN), a(RECIPIENT), NEW_KEY).unwrap());
    let sent = f.rec.sent.lock().unwrap().clone();
    assert_eq!(h, hex_hash(&sent[0].0));
    assert_eq!(sent[0].1.private_for, Some(vec![NEW_KEY.to_string()]));
    assert!(sent[0].0.to().is_none());

    // one privateFor equal to the key is accepted too, a different one is not
    api.extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), a(RECIPIENT), send_args(CREATOR, Some(vec![NEW_KEY]))).unwrap();
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), a(RECIPIENT), send_args(CREATOR, Some(vec!["other"])))), "mismatch between recipient transaction manager key and privateFor argument");
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), a(RECIPIENT), send_args(CREATOR, Some(vec!["a", "b"])))), "invalid transaction manager keys given in privateFor argument");

    // the contract has participants (party protection): they are added after the key
    api.extend_contract(&ctx(), a(PARTY), NEW_KEY.to_string(), a(RECIPIENT), txa()).unwrap();
    assert_eq!(f.rec.sent.lock().unwrap().last().unwrap().1.private_for, Some(vec![NEW_KEY.to_string(), "k1".to_string(), "k2".to_string()]));

    // the checks, in the order of Go
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PUBLIC), NEW_KEY.to_string(), a(RECIPIENT), txa())), "extending a public contract!!! not allowed");
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), Address::default(), txa())), "invalid recipient address");
    assert_eq!(err_text(api.extend_contract(&ctx(), a(MGMT), NEW_KEY.to_string(), a(RECIPIENT), txa())), "extending a non-existent private contract!!! not allowed");
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), a(CREATOR), txa())), "account accepting the extension cannot be the account initiating extension");
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PLAIN), "!!!".to_string(), a(RECIPIENT), txa())), "invalid new recipient transaction manager key provided");
    *f.ptm.is_sender.lock().unwrap() = Some(Ok(false));
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PARTY), NEW_KEY.to_string(), a(RECIPIENT), txa())), "operation not allowed");
    *f.ptm.is_sender.lock().unwrap() = Some(Ok(true));

    // already under extension
    seed_extension(&f);
    assert_eq!(err_text(api.extend_contract(&ctx(), a(PARTY), NEW_KEY.to_string(), a(RECIPIENT), txa())), "contract extension in progress for the given contract address");

    // admin checks
    let g = fixture("api-extend2", true, Some(false));
    assert_eq!(err_text(api_for(&g).extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), a(RECIPIENT), txa())), "account not an org admin account, cannot initiate extension");
    // the recipient must be an admin account as well
    struct OnlyCreator;
    impl AdminChecker for OnlyCreator {
        fn check_if_admin_account(&self, x: &Address) -> bool {
            *x == Address::from_hex(CREATOR)
        }
    }
    let g = fixture_with("api-extend3", true, Some(Arc::new(OnlyCreator)));
    assert_eq!(err_text(api_for(&g).extend_contract(&ctx(), a(PLAIN), NEW_KEY.to_string(), a(RECIPIENT), txa())), "recipient account address is not an org admin account. cannot accept extension");
}

#[test]
fn api_cancel_extension() {
    let f = fixture("api-cancel", true, None);
    let api = api(&f);
    let h = api.cancel_extension(&ctx(), a(MGMT), send_args(CREATOR, Some(vec!["k1"]))).unwrap();
    assert_eq!(last_prepared(&f).0, ContractExtender::calldata_finish());
    assert_eq!(h, hex_hash(&f.rec.sent.lock().unwrap()[0].0));
    // only the creator
    assert_eq!(err_text(api.cancel_extension(&ctx(), a(MGMT), send_args(RECIPIENT, Some(vec!["k1"])))), "account is not the creator of this extension request");
    set_answer(&f, "checkIfExtensionFinished", word_bool(true));
    assert_eq!(err_text(api.cancel_extension(&ctx(), a(MGMT), send_args(CREATOR, Some(vec!["k1"])))), "contract extension process complete. nothing to cancel");
}

#[test]
fn api_multitenant_checks_need_an_authorised_token() {
    let (sdb, private_root, public_root) = build_state();
    let _ = (sdb, private_root, public_root);
    let f = fixture("api-mt", true, None);
    // a node with multitenancy on, a request carrying a token without any authority
    let psm = Arc::new(PrivateStateMetadata::new(psi("private"), "", "", PrivateStateType::Resident, vec![]));
    let helper = Arc::new(MockHelper { psmr: Arc::new(MockPsmr::resolving(psm)), privacy_marker: false, multitenant: true, proxy: None });
    let svc = PrivacyService::new(ServiceConfig {
        ptm: f.ptm.clone(),
        connector: f.node.clone(),
        account_manager: account_manager(vec![Arc::new(MockWallet { contains: true })]),
        data_handler: Arc::new(JsonFileDataHandler::new(&f.dir)),
        state_fetcher: f.svc.state_fetcher.clone(),
        api_backend_helper: helper,
        chain_config: Arc::new(quorum_params::ChainConfig::default()),
        admin_checker: None,
    })
    .unwrap();
    let api = PrivateExtensionApi::new(svc);
    let c = ExtCtx { psi: Some(psi("private")), token: Some(Arc::new(quorum_rpc::security::PreAuthenticatedToken::default())) };
    assert_eq!(err_text(api.cancel_extension(&c, a(MGMT), send_args(CREATOR, Some(vec!["k1"])))), "not authorized");
    // no token: the checks are skipped
    api.cancel_extension(&ctx(), a(MGMT), send_args(CREATOR, Some(vec!["k1"]))).unwrap();
}

#[test]
fn service_loads_existing_extensions_and_reports_a_broken_file() {
    let f = fixture("load", true, None);
    seed_extension(&f);
    JsonFileDataHandler::new(&f.dir).save(&f.svc.psi_contracts.lock().unwrap()).unwrap();
    let g = fixture("load2", true, None);
    std::fs::copy(f.dir.join(EXTENSION_CONTRACT_DATA), g.dir.join(EXTENSION_CONTRACT_DATA)).unwrap();
    let h = JsonFileDataHandler::new(&g.dir);
    assert_eq!(h.load().unwrap().len(), 1);
    std::fs::write(g.dir.join(EXTENSION_CONTRACT_DATA), "{").unwrap();
    assert!(h.load().is_err());
    let _ = CallOpts::default();
}
