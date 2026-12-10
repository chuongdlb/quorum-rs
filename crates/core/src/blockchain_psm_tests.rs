//! Ports of `core/default_psm_test.go` and `core/multiple_psm_test.go` (children of `blockchain.rs`:
//! they use the database of the chain).
//!
//! Differences from Go: the manager mocks (gomock) are small hand written types. gomock's
//! `mockpsm.EXPECT().StateRepository(gomock.Any()).Return(repo).AnyTimes()` is registered once per
//! block but the first expectation keeps matching, so every call returns the repository of the first
//! block: [`MockPsm`] hands out one shared repository. The repositories hold `Rc` states and are not
//! `Send`; the mock keeps the one it shares in a wrapper declared `Send` that is only used from the
//! test thread (test only).

use super::*;
use crate::chain_makers::generate_chain;
use crate::genesis::genesis_block_for_testing;
use crate::mps::{
    default_private_state_metadata, MultiplePrivateStateRepository, PrivateStateManager, PrivateStateMetadata, PrivateStateMetadataResolver, PrivateStateRepository, PrivateStateType,
};
use crate::private_state_manager::DefaultPrivateStateManager;
use crate::privatecache::new_private_cache_provider;
use quorum_common::EncryptedPayloadHash;
use quorum_consensus::ethash::Ethash;
use quorum_crypto::hex_to_ecdsa;
use quorum_ethdb::rawdb::new_memory_database;
use quorum_params::QUORUM_MPS_TEST_CHAIN_CONFIG;
use quorum_params::QUORUM_TEST_CHAIN_CONFIG;
use quorum_private::engine::{ExtraMetadata as PtmExtra, Feature, PrivacyGroup, MULTIPLE_PRIVATE_STATES};
use quorum_private::engine::PtmError;
use quorum_private::PrivateTransactionManager as Ptm;
use quorum_types::{sign_tx, to_private_state_identifier, PrivateStateIdentifier, QuorumPrivateTxSigner, Transaction};
use std::collections::HashMap;
use std::sync::Mutex as StdMutex;

pub(crate) const TEST_CODE: &str = "60806040527fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff0060005534801561003457600080fd5b5060fc806100436000396000f3fe6080604052348015600f57600080fd5b506004361060325760003560e01c80630c4dae8814603757806398a213cf146053575b600080fd5b603d607e565b6040518082815260200191505060405180910390f35b607c60048036036020811015606757600080fd5b81019080803590602001909291905050506084565b005b60005481565b806000819055507fe9e44f9f7da8c559de847a3232b57364adc0354f15a2cd8dc636d54396f9587a6000546040518082815260200191505060405180910390a15056fea265627a7a723058208ae31d9424f2d0bc2a3da1a5dd659db2d71ec322a17db8f87e19e209e3a1ff4a64736f6c634300050a0032";

/// testGas is the gas required for contract deployment.
pub(crate) const TEST_GAS: u64 = 144109;

pub(crate) fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

pub(crate) fn test_key() -> (quorum_crypto::PrivateKey, Address) {
    let key = hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap();
    let addr = quorum_crypto::pubkey_to_address(&key.public_key());
    (key, addr)
}

/// `private.P` is a global: the tests serialise on this lock and restore it.
pub(crate) static P_LOCK: StdMutex<()> = StdMutex::new(());

/// The mock `private.PrivateTransactionManager` (`Receive`, `HasFeature`, `Groups`).
#[derive(Default)]
pub(crate) struct MockPtm {
    /// the managed parties returned by `Receive` of a payload hash without a rule (with `TEST_CODE`)
    pub parties: Vec<String>,
    pub groups: Vec<PrivacyGroup>,
    /// `Receive(hash)` returns these managed parties and payload
    pub rules: Vec<(EncryptedPayloadHash, Vec<String>, Vec<u8>)>,
    /// rules added while the mock is installed
    pub dynamic: StdMutex<Vec<(EncryptedPayloadHash, Vec<String>, Vec<u8>)>>,
    /// `Receive` of the zero hash returns a nil payload (instead of the zero hash bytes)
    pub zero_nil: bool,
    /// `HasFeature(MultiplePrivateStates)`
    pub mps: bool,
}

impl Ptm for MockPtm {
    fn name(&self) -> String {
        "mock".into()
    }
    fn has_feature(&self, f: Feature) -> bool {
        f == MULTIPLE_PRIVATE_STATES && (self.mps || !self.groups.is_empty())
    }
    fn send(&self, _: &[u8], _: &str, _: &[String], _: &PtmExtra) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        unimplemented!()
    }
    fn store_raw(&self, _: &[u8], _: &str) -> Result<EncryptedPayloadHash, PtmError> {
        unimplemented!()
    }
    fn send_signed_tx(&self, _: &EncryptedPayloadHash, _: &[String], _: &PtmExtra) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        unimplemented!()
    }
    fn receive(&self, data: &EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<PtmExtra>), PtmError> {
        if *data == EncryptedPayloadHash::default() {
            if self.zero_nil {
                return Ok((String::new(), Vec::new(), None, None));
            }
            // `Receive(common.EncryptedPayloadHash{})`: returns the zero hash bytes
            return Ok((String::new(), Vec::new(), Some(EncryptedPayloadHash::default().bytes().to_vec()), None));
        }
        if let Some((_, parties, payload)) = self.rules.iter().find(|(h, _, _)| h == data) {
            return Ok((String::new(), parties.clone(), Some(payload.clone()), None));
        }
        if let Some((_, parties, payload)) = self.dynamic.lock().unwrap().iter().find(|(h, _, _)| h == data) {
            return Ok((String::new(), parties.clone(), Some(payload.clone()), None));
        }
        Ok((String::new(), self.parties.clone(), Some(hex(TEST_CODE)), None))
    }
    fn receive_raw(&self, _: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<PtmExtra>), PtmError> {
        unimplemented!()
    }
    fn is_sender(&self, _: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        unimplemented!()
    }
    fn get_participants(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        unimplemented!()
    }
    fn get_mandatory(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        unimplemented!()
    }
    fn encrypt_payload(&self, _: &[u8], _: &str, _: &[String], _: &PtmExtra) -> Result<Vec<u8>, PtmError> {
        unimplemented!()
    }
    fn decrypt_payload(&self, _: &quorum_common::DecryptRequest) -> Result<(Vec<u8>, PtmExtra), PtmError> {
        unimplemented!()
    }
    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        Ok(self.groups.clone())
    }
}

/// Installs the mock as `private.P` for the lifetime of the value.
pub(crate) struct PtmGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    pub ptm: Arc<MockPtm>,
}

impl PtmGuard {
    pub(crate) fn install(ptm: MockPtm) -> PtmGuard {
        let lock = P_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ptm = Arc::new(ptm);
        quorum_private::set_p(Some(ptm.clone()));
        PtmGuard { _lock: lock, ptm }
    }
}

impl Drop for PtmGuard {
    fn drop(&mut self) {
        quorum_private::set_p(None);
    }
}

/// buildTestChain
pub(crate) fn build_test_chain(n: usize, config: &ChainConfig) -> (Vec<Arc<Block>>, HashMap<Hash, Arc<Block>>, Arc<BlockChain>) {
    let testdb = new_memory_database();
    let (test_key, test_address) = test_key();
    let genesis = Arc::new(genesis_block_for_testing(&testdb, test_address, U256::from(1000000000u64)));
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    let cfg = Arc::new(config.clone());
    let mut gen = |_i: usize, block: &mut crate::chain_makers::BlockGen| {
        block.set_coinbase(Address::ZERO);

        let tx = Transaction::new_contract_creation(block.tx_nonce(&test_address), U256::ZERO, TEST_GAS, U256::ZERO, hex(TEST_CODE));
        let tx = sign_tx(&tx, &QuorumPrivateTxSigner, &test_key).unwrap();
        block.add_tx(Arc::new(tx));
    };
    let (blocks, _) = generate_chain(Some(cfg.clone()), &genesis, &engine, &testdb, n, Some(&mut gen));

    let mut blockm: HashMap<Hash, Arc<Block>> = HashMap::new();
    blockm.insert(genesis.hash(), genesis.clone());
    for b in &blocks {
        blockm.insert(b.hash(), b.clone());
    }

    let blockchain = BlockChain::new(testdb, None, cfg, engine, VmConfig::default(), None, None, None).unwrap();
    (blocks, blockm, blockchain)
}

pub(crate) fn psi(s: &str) -> PrivateStateIdentifier {
    PrivateStateIdentifier(s.to_string())
}

// ------------------------------------------------------------------------- default_psm_test.go

/// Tests DefaultState, StatePSI, CommitAndWrite
#[test]
fn test_legacy_private_state_created() {
    let _g = PtmGuard::install(MockPtm { parties: vec!["psi1".into(), "psi2".into()], ..Default::default() });

    let (blocks, blockmap, blockchain) = build_test_chain(2, &QUORUM_TEST_CHAIN_CONFIG);

    for block in &blocks {
        let parent = &blockmap[&block.parent_hash()];
        let statedb = Rc::new(StateDb::new(parent.root(), blockchain.state_cache().clone()).unwrap());
        let private_state_repo: Rc<dyn PrivateStateRepository> = Rc::from(blockchain.private_state_manager().state_repository(&parent.root()).unwrap());

        let (_, private_receipts, _, _) = blockchain.processor().process(block, &statedb, &private_state_repo, VmConfig::default()).unwrap();
        assert!(!private_receipts.is_empty(), "the block has a private transaction");

        for private_receipt in &private_receipts {
            let expected_contract_address = private_receipt.contract_address;

            assert!(!private_state_repo.is_mps());
            let private_state = private_state_repo.default_state().unwrap();
            assert!(private_state.exist(&expected_contract_address));
            assert_ne!(private_state.get_code_size(&expected_contract_address), 0);
            let default_private_state = private_state_repo.state_psi(&PrivateStateIdentifier::default_psi()).unwrap();
            assert!(default_private_state.exist(&expected_contract_address));
            assert_ne!(default_private_state.get_code_size(&expected_contract_address), 0);
            assert!(private_state_repo.state_psi(&psi("empty")).is_err(), "only the 'private' psi is supported by the default private state manager");
        }
        // CommitAndWrite to db
        private_state_repo.commit_and_write(false, block).unwrap();

        for private_receipt in &private_receipts {
            let expected_contract_address = private_receipt.contract_address;
            let latest_block_root = block.root();
            // contract exists on default state
            let (_, priv_db) = blockchain.state_at_psi(&latest_block_root, &PrivateStateIdentifier::default_psi()).unwrap();
            assert!(priv_db.exist(&expected_contract_address));
            assert_ne!(priv_db.get_code_size(&expected_contract_address), 0);
            // legacy psm doesnt have concept of emptystate
            assert!(blockchain.state_at_psi(&latest_block_root, &to_private_state_identifier("empty")).is_err(), "only the 'private' psi is supported by the default private state manager");
            // legacy psm doesnt support other private states
            assert!(blockchain.state_at_psi(&latest_block_root, &to_private_state_identifier("other")).is_err(), "only the 'private' psi is supported by the default private state manager");
        }
    }
}

#[test]
fn test_default_resolver() {
    let _g = PtmGuard::install(MockPtm::default());

    let (_, _, blockchain) = build_test_chain(1, &QUORUM_TEST_CHAIN_CONFIG);

    let private_cache_provider = new_private_cache_provider(blockchain.db.clone(), None, None, false);

    let mpsm = DefaultPrivateStateManager::new(blockchain.db.clone(), private_cache_provider);

    let psm1 = mpsm.resolve_for_managed_party("TEST").unwrap();
    assert_eq!(psm1, default_private_state_metadata());

    let psm1 = mpsm.resolve_for_user_context(Some(&PrivateStateIdentifier::default_psi())).unwrap();
    assert_eq!(*psm1, PrivateStateMetadata::new(psi("private"), "", "", PrivateStateType::Resident, Vec::new()));
    let psm1 = mpsm.resolve_for_user_context(None).unwrap();
    assert_eq!(*psm1, PrivateStateMetadata::new(psi("private"), "", "", PrivateStateType::Resident, Vec::new()));

    assert_eq!(mpsm.psis(), vec![PrivateStateIdentifier::default_psi()]);
}

// ------------------------------------------------------------------------- multiple_psm_test.go

pub(crate) fn psi1_psm() -> Arc<PrivateStateMetadata> {
    Arc::new(PrivateStateMetadata::new(psi("psi1"), "psi1", "private state 1", PrivateStateType::Resident, Vec::new()))
}

pub(crate) fn psi2_psm() -> Arc<PrivateStateMetadata> {
    Arc::new(PrivateStateMetadata::new(psi("psi2"), "psi2", "private state 2", PrivateStateType::Resident, Vec::new()))
}

pub(crate) fn pg(type_: &str, name: &str, id: &str, desc: &str, members: &[&str]) -> PrivacyGroup {
    PrivacyGroup {
        type_: type_.into(),
        name: name.into(),
        privacy_group_id: id.into(),
        description: desc.into(),
        from: String::new(),
        members: Some(members.iter().map(|s| s.to_string()).collect()),
    }
}

pub(crate) fn b64(s: &str) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `PrivacyGroups`
fn privacy_groups() -> Vec<PrivacyGroup> {
    vec![
        pg("RESIDENT", "RG1", &b64("RG1"), "Resident Group 1", &["AAA", "BBB"]),
        pg("RESIDENT", "RG2", &b64("RG2"), "Resident Group 2", &["CCC", "DDD"]),
        pg("LEGACY", "LEGACY1", "LEGACY1", "Legacy Group 1", &["LEG1", "LEG2"]),
    ]
}

/// `privacyGroupToPrivateStateMetadata(PG1)`
fn pg1_metadata() -> PrivateStateMetadata {
    PrivateStateMetadata::new(psi("RG1"), "RG1", "Resident Group 1", PrivateStateType::Resident, vec!["AAA".into(), "BBB".into()])
}

fn pg2_metadata() -> PrivateStateMetadata {
    PrivateStateMetadata::new(psi("RG2"), "RG2", "Resident Group 2", PrivateStateType::Resident, vec!["CCC".into(), "DDD".into()])
}

/// A `Send` holder of the repository the mock manager shares (test only, see the module doc).
struct SharedRepo(Rc<MultiplePrivateStateRepository>);
// SAFETY: test only; the repository is only touched by the test thread.
unsafe impl Send for SharedRepo {}

/// `mps.MockPrivateStateManager` with the expectations of the tests
struct MockPsm {
    shared: StdMutex<Option<SharedRepo>>,
    psis: Vec<PrivateStateIdentifier>,
}

struct SharedHandle(Rc<MultiplePrivateStateRepository>);

impl PrivateStateRepository for SharedHandle {
    fn private_state_root(&self, p: &PrivateStateIdentifier) -> Result<Hash, String> {
        self.0.private_state_root(p)
    }
    fn state_psi(&self, p: &PrivateStateIdentifier) -> Result<Rc<StateDb>, String> {
        self.0.state_psi(p)
    }
    fn commit_and_write(&self, is_eip158: bool, block: &Block) -> Result<(), String> {
        self.0.commit_and_write(is_eip158, block)
    }
    fn commit(&self, is_eip158: bool, block: &Block) -> Result<(), String> {
        self.0.commit(is_eip158, block)
    }
    fn copy(&self) -> Box<dyn PrivateStateRepository> {
        self.0.copy()
    }
    fn reset(&self) -> Result<(), String> {
        self.0.reset()
    }
    fn default_state(&self) -> Result<Rc<StateDb>, String> {
        self.0.default_state()
    }
    fn default_state_metadata(&self) -> Arc<PrivateStateMetadata> {
        self.0.default_state_metadata()
    }
    fn is_mps(&self) -> bool {
        self.0.is_mps()
    }
    fn merge_receipts(&self, pub_: &[Receipt], priv_: &[Receipt]) -> Vec<Receipt> {
        self.0.merge_receipts(pub_, priv_)
    }
}

impl PrivateStateMetadataResolver for MockPsm {
    fn resolve_for_managed_party(&self, managed_party: &str) -> Result<Arc<PrivateStateMetadata>, String> {
        match managed_party {
            "psi1" => Ok(psi1_psm()),
            "psi2" => Ok(psi2_psm()),
            other => panic!("unexpected call ResolveForManagedParty({other})"),
        }
    }
    fn resolve_for_user_context(&self, _: Option<&PrivateStateIdentifier>) -> Result<Arc<PrivateStateMetadata>, String> {
        unimplemented!("unexpected call ResolveForUserContext")
    }
    fn psis(&self) -> Vec<PrivateStateIdentifier> {
        self.psis.clone()
    }
    fn not_include_any(&self, psm: &PrivateStateMetadata, managed_parties: &[String]) -> bool {
        psm.not_include_any(managed_parties)
    }
}

impl PrivateStateManager for MockPsm {
    fn state_repository(&self, _block_hash: &Hash) -> Result<Box<dyn PrivateStateRepository>, String> {
        let g = self.shared.lock().unwrap();
        Ok(Box::new(SharedHandle(g.as_ref().expect("repository not set").0.clone())))
    }
    fn check_at(&self, _: &Hash) -> Result<(), String> {
        Ok(())
    }
    fn trie_db(&self) -> Arc<quorum_trie::Database> {
        unimplemented!()
    }
}

/// The common set up: the MPS chain, the mock manager with one shared repository.
fn mps_setup(n: usize, psis: Vec<PrivateStateIdentifier>) -> (PtmGuard, Vec<Arc<Block>>, HashMap<Hash, Arc<Block>>, Arc<BlockChain>) {
    let guard = PtmGuard::install(MockPtm { parties: vec!["psi1".into(), "psi2".into()], groups: privacy_groups(), ..Default::default() });
    let (blocks, blockmap, blockchain) = build_test_chain(n, &QUORUM_MPS_TEST_CHAIN_CONFIG);
    let cache = StateDatabase::new(blockchain.db.clone());
    let private_cache_provider = new_private_cache_provider(blockchain.db.clone(), None, Some(cache.clone()), false);
    let repo = Rc::new(MultiplePrivateStateRepository::new(blockchain.db.clone(), cache, Hash::ZERO, private_cache_provider).unwrap());
    blockchain.set_private_state_manager(Arc::new(MockPsm { shared: StdMutex::new(Some(SharedRepo(repo))), psis }));
    (guard, blocks, blockmap, blockchain)
}

#[test]
fn test_multiple_psmr_state_created() {
    let psis = vec![psi("psi1"), psi("psi2"), PrivateStateIdentifier::default_psi(), to_private_state_identifier("other")];
    let (_g, blocks, blockmap, blockchain) = mps_setup(2, psis);

    for block in &blocks {
        let parent = &blockmap[&block.parent_hash()];
        let statedb = Rc::new(StateDb::new(parent.root(), blockchain.state_cache().clone()).unwrap());

        let private_state_repo: Rc<dyn PrivateStateRepository> = Rc::from(blockchain.private_state_manager().state_repository(&parent.root()).unwrap());

        let (public_receipts, private_receipts, _, _) = blockchain.processor().process(block, &statedb, &private_state_repo, VmConfig::default()).unwrap();
        assert!(!private_receipts.is_empty(), "the block has a private transaction");

        // managed states tests
        for private_receipt in &private_receipts {
            let expected_contract_address = private_receipt.contract_address;

            let empty_state = private_state_repo.default_state().unwrap();
            assert!(empty_state.exist(&expected_contract_address));
            assert_eq!(empty_state.get_code_size(&expected_contract_address), 0);
            let ps1 = private_state_repo.state_psi(&psi("psi1")).unwrap();
            assert!(ps1.exist(&expected_contract_address));
            assert_ne!(ps1.get_code_size(&expected_contract_address), 0);
            let ps2 = private_state_repo.state_psi(&psi("psi2")).unwrap();
            assert!(ps2.exist(&expected_contract_address));
            assert_ne!(ps2.get_code_size(&expected_contract_address), 0);
        }
        // CommitAndWrite to db
        private_state_repo.commit_and_write(false, block).unwrap();

        // managed states test
        for private_receipt in &private_receipts {
            let expected_contract_address = private_receipt.contract_address;
            let latest_block_root = block.root();
            let (_, priv_db) = blockchain.state_at_psi(&latest_block_root, &to_private_state_identifier("empty")).unwrap();
            assert!(priv_db.exist(&expected_contract_address));
            assert_eq!(priv_db.get_code_size(&expected_contract_address), 0);
            // contract exists on both psi states
            let (_, priv_db) = blockchain.state_at_psi(&latest_block_root, &psi("psi1")).unwrap();
            assert!(priv_db.exist(&expected_contract_address));
            assert_ne!(priv_db.get_code_size(&expected_contract_address), 0);
            let (_, priv_db) = blockchain.state_at_psi(&latest_block_root, &psi("psi2")).unwrap();
            assert!(priv_db.exist(&expected_contract_address));
            assert_ne!(priv_db.get_code_size(&expected_contract_address), 0);
            // contract should exist on default private state but no contract code
            let (_, priv_db) = blockchain.state_at_psi(&latest_block_root, &PrivateStateIdentifier::default_psi()).unwrap();
            assert!(priv_db.exist(&expected_contract_address));
            assert_eq!(priv_db.get_code_size(&expected_contract_address), 0);
            // contract should exist on random state but no contract code
            let (_, priv_db) = blockchain.state_at_psi(&latest_block_root, &to_private_state_identifier("other")).unwrap();
            assert!(priv_db.exist(&expected_contract_address));
            assert_eq!(priv_db.get_code_size(&expected_contract_address), 0);
        }

        // mergeReceipts test
        for pub_receipt in &public_receipts {
            assert_eq!(pub_receipt.ps_receipts.as_ref().map_or(0, |m| m.len()), 0);
        }
        for priv_receipt in &private_receipts {
            let m = priv_receipt.ps_receipts.as_ref().expect("PSReceipts");
            assert_eq!(m.len(), 2);
            assert!(m.contains_key(&psi("psi1")));
            assert!(m.contains_key(&psi("psi2")));
        }

        let all_receipts = private_state_repo.merge_receipts(&public_receipts, &private_receipts);
        for receipt in &all_receipts {
            let m = receipt.ps_receipts.as_ref().expect("PSReceipts");
            assert_eq!(m.len(), 3);
            assert!(m.contains_key(&psi("empty")));
            assert!(m.contains_key(&psi("psi1")));
            assert!(m.contains_key(&psi("psi2")));
        }
    }
}

#[test]
fn test_mps_reset() {
    let (_g, blocks, blockmap, blockchain) = mps_setup(2, vec![psi("psi1"), psi("psi2")]);

    for block in &blocks {
        let parent = &blockmap[&block.parent_hash()];
        let statedb = Rc::new(StateDb::new(parent.root(), blockchain.state_cache().clone()).unwrap());

        let private_state_repo: Rc<dyn PrivateStateRepository> = Rc::from(blockchain.private_state_manager().state_repository(&parent.root()).unwrap());

        let (_, private_receipts, _, _) = blockchain.processor().process(block, &statedb, &private_state_repo, VmConfig::default()).unwrap();
        assert!(!private_receipts.is_empty(), "the block has a private transaction");

        for private_receipt in &private_receipts {
            let expected_contract_address = private_receipt.contract_address;

            let empty_state = private_state_repo.default_state().unwrap();
            assert!(empty_state.exist(&expected_contract_address));
            assert_eq!(empty_state.get_code_size(&expected_contract_address), 0);
            let ps1 = private_state_repo.state_psi(&psi("psi1")).unwrap();
            assert!(ps1.exist(&expected_contract_address));
            assert_ne!(ps1.get_code_size(&expected_contract_address), 0);
            let ps2 = private_state_repo.state_psi(&psi("psi2")).unwrap();
            assert!(ps2.exist(&expected_contract_address));
            assert_ne!(ps2.get_code_size(&expected_contract_address), 0);

            private_state_repo.reset().unwrap();

            let empty_state = private_state_repo.default_state().unwrap();
            assert!(!empty_state.exist(&expected_contract_address));
            assert_eq!(empty_state.get_code_size(&expected_contract_address), 0);
            let ps1 = private_state_repo.state_psi(&psi("psi1")).unwrap();
            assert!(!ps1.exist(&expected_contract_address));
            assert_eq!(ps1.get_code_size(&expected_contract_address), 0);
            let ps2 = private_state_repo.state_psi(&psi("psi2")).unwrap();
            assert!(!ps2.exist(&expected_contract_address));
            assert_eq!(ps2.get_code_size(&expected_contract_address), 0);
        }
    }
}

#[test]
fn test_private_state_metadata_resolver() {
    let _g = PtmGuard::install(MockPtm { parties: vec!["AAA".into(), "CCC".into()], groups: privacy_groups(), ..Default::default() });

    let (_, _, blockchain) = build_test_chain(1, &QUORUM_MPS_TEST_CHAIN_CONFIG);

    let mpsm = blockchain.private_state_manager();

    let psm1 = mpsm.resolve_for_managed_party("AAA").unwrap();
    let psm2 = mpsm.resolve_for_managed_party("CCC").unwrap();
    let err = mpsm.resolve_for_managed_party("TEST");
    assert_eq!(*psm1, pg1_metadata());
    assert_eq!(*psm2, pg2_metadata());
    assert!(err.is_err(), "unable to find private state metadata for managed party TEST");

    let psm1 = mpsm.resolve_for_user_context(Some(&to_private_state_identifier("RG1"))).unwrap();
    assert_eq!(*psm1, pg1_metadata());
    assert!(mpsm.resolve_for_user_context(Some(&to_private_state_identifier("OTHER"))).is_err(), "unable to find private state for context psi OTHER");
    assert!(mpsm.resolve_for_user_context(None).is_err(), "unable to find private state for context psi private");

    let psis = mpsm.psis();
    assert!(psis.contains(&psi("RG1")));
    assert!(psis.contains(&psi("RG2")));
    assert!(psis.contains(&psi("LEGACY1")));
}
