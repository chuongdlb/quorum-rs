//! Port of `core/state_prefetcher_private_test.go` (a child of `blockchain.rs`: it uses the state
//! cache and the snapshots of the chain).
//!
//! Differences from Go: `QuorumTestChainConfig.PrivacyPrecompileBlock` is a global mutated by the PMT
//! tests, here the chain gets a copy of the configuration with the block set; the JSON tracer of the
//! chain's vm config is not used (it only prints).

use super::blockchain_psm_tests::{b64, hex, psi, psi1_psm, psi2_psm, MockPtm, PtmGuard};
use super::*;
use crate::chain_makers::{generate_chain, BlockGen};
use crate::genesis::{Genesis, GenesisAccount, GenesisAlloc};
use crate::state_prefetcher::StatePrefetcher;
use crate::state_transition_tests::{c1, Arg};
use crate::types::Prefetcher;
use quorum_common::EncryptedPayloadHash;
use quorum_consensus::ethash::Ethash;
use quorum_crypto::{generate_key, pubkey_to_address, PrivateKey};
use quorum_ethdb::rawdb::new_memory_database;
use quorum_params::{QUORUM_MPS_TEST_CHAIN_CONFIG, QUORUM_TEST_CHAIN_CONFIG};
use quorum_private::engine::{PrivacyGroup, PRIVACY_GROUP_RESIDENT};
use quorum_types::{quorum_privacy_precompile_contract_address, sign_tx, HomesteadSigner, QuorumPrivateTxSigner, Signer, Transaction};
use std::sync::atomic::AtomicU32;

const CONTRACT_DEPLOYMENT_COUNT: usize = 100;
const CONTRACT_ARGUMENT_INIT_VALUE: u64 = 10;
const CONTRACT_ARGUMENT_SET_VALUE: u64 = 15;

fn enc_hash_for_contract_deployment() -> EncryptedPayloadHash {
    EncryptedPayloadHash::from_bytes(&hex("41a982be5d1f3d92d57487d7d9a905c1d92d3353570730464639affc964bcc83ea24e5b449140a2216ecc3f1d11d3dfd3663c6a9a4f18a7c837a9e4d8bfc81ce"))
}

fn enc_hash_for_set_function() -> EncryptedPayloadHash {
    EncryptedPayloadHash::from_bytes(&hex("93f769208aa744b6d65310ab191f1fe22f8508ad069810f06889381b89d8c03ade785c7b14230439673f76e08ec84bad611d95d1cbb66dbcf548acbf93db0296"))
}

fn contract_create_abi_payload_bytes() -> Vec<u8> {
    c1().create(&[Arg::Uint(CONTRACT_ARGUMENT_INIT_VALUE)])
}

fn contract_set_abi_payload_bytes() -> Vec<u8> {
    c1().set(CONTRACT_ARGUMENT_SET_VALUE)
}

fn hash_of(n: u64) -> Hash {
    let mut h = [0u8; 32];
    h[24..].copy_from_slice(&n.to_be_bytes());
    Hash(h)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TxType {
    Public,
    Private,
    Pmt,
}

/// `mockTxData`
struct MockTxData {
    from_address: Address,
    from_private_key: PrivateKey,
    to_address: Address,
    funds: U256,
    tx_type: TxType,
}

fn create_mock_tx_data(n: usize, tx_type: TxType) -> Vec<MockTxData> {
    (0..n)
        .map(|_| {
            let key = generate_key();
            MockTxData { from_address: pubkey_to_address(&key.public_key()), from_private_key: key, to_address: Address::ZERO, funds: U256::from(1000000000u64), tx_type }
        })
        .collect()
}

fn create_blockchain(chain_config: &ChainConfig, mock_tx_data: &[MockTxData]) -> (Arc<BlockChain>, Genesis) {
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    // Disable prefetching. We are going to manually run prefetch
    let cache_config = CacheConfig { trie_clean_no_prefetch: true, ..CacheConfig::default() };

    let mut alloc = GenesisAlloc::new();
    for data in mock_tx_data {
        alloc.insert(data.from_address, GenesisAccount { balance: data.funds, nonce: 0, ..Default::default() });
    }
    let gspec = Genesis { config: Some(chain_config.clone()), alloc, ..Default::default() };
    let diskdb = new_memory_database();
    gspec.must_commit(&diskdb);
    let chain = BlockChain::new(diskdb, Some(cache_config), Arc::new(chain_config.clone()), engine, VmConfig::default(), None, None, None).unwrap();
    (chain, gspec)
}

/// `createBlocks`: the block with the contract deployments and the block with the `set` calls
fn create_blocks(chain: &Arc<BlockChain>, gspec: &Genesis, mock_tx_data: &mut [MockTxData], decorate_set_transaction: Option<&dyn Fn(&Transaction, &MockTxData)>) -> (Arc<Block>, Arc<Block>) {
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    let temporary_db = new_memory_database();
    let genesis_block = Arc::new(gspec.must_commit(&temporary_db));
    let config = Arc::new(gspec.config.clone().unwrap());

    let mut gen = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(Address(addr_bytes(1)));
        let mut signer: Box<dyn Signer> = Box::new(HomesteadSigner);
        for data in mock_tx_data.iter_mut() {
            let payload = match data.tx_type {
                TxType::Public => contract_create_abi_payload_bytes(),
                TxType::Private | TxType::Pmt => enc_hash_for_contract_deployment().bytes().to_vec(),
            };

            let mut create_transaction = Transaction::new_contract_creation(0, U256::ZERO, 3000000, U256::ZERO, payload);
            if matches!(data.tx_type, TxType::Private | TxType::Pmt) {
                create_transaction.set_private();
                signer = Box::new(QuorumPrivateTxSigner);
            }
            let signed_tx = sign_tx(&create_transaction, &*signer, &data.from_private_key).unwrap();
            b.add_tx_with_chain(chain, Arc::new(signed_tx));

            // save the contract address to use when calling `set()` (Go reads `b.receipts[0]`:
            // every account is given the contract address of the first transaction)
            data.to_address = b.receipts()[0].contract_address;
        }
    };
    let (mined_blocks, _) = generate_chain(Some(config.clone()), &genesis_block, &engine, &temporary_db, 1, Some(&mut gen));

    let mut gen = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(Address(addr_bytes(1)));
        let mut signer: Box<dyn Signer> = Box::new(HomesteadSigner);
        for data in mock_tx_data.iter() {
            let mut set_transaction = match data.tx_type {
                TxType::Public => Transaction::new_transaction(1, data.to_address, U256::ZERO, 3000000, U256::ZERO, contract_set_abi_payload_bytes()),
                TxType::Private => {
                    let mut t = Transaction::new_transaction(1, data.to_address, U256::ZERO, 3000000, U256::ZERO, enc_hash_for_set_function().bytes().to_vec());
                    t.set_private();
                    signer = Box::new(QuorumPrivateTxSigner);
                    t
                }
                TxType::Pmt => {
                    let d = quorum_common::bytes::left_pad_bytes(&data.to_address.0, 64).into_owned();
                    Transaction::new_transaction(1, quorum_privacy_precompile_contract_address(), U256::ZERO, 3000000, U256::ZERO, d)
                }
            };
            if let Some(decorate) = decorate_set_transaction {
                decorate(&set_transaction, data);
            }
            let _ = &mut set_transaction;
            let signed_tx = sign_tx(&set_transaction, &*signer, &data.from_private_key).unwrap();
            b.add_tx_with_chain(chain, Arc::new(signed_tx));
        }
    };
    let (future_blocks, _) = generate_chain(Some(config), &mined_blocks[0], &engine, &temporary_db, 1, Some(&mut gen));

    (mined_blocks[0].clone(), future_blocks[0].clone())
}

fn addr_bytes(b: u8) -> [u8; 20] {
    let mut a = [0u8; 20];
    a[0] = b;
    a
}

/// `createThrowawayStates`: the states the prefetcher warms up, thrown away after
fn create_throwaway_states(mined_block: &Block, chain: &Arc<BlockChain>) -> (Rc<StateDb>, Rc<dyn PrivateStateRepository>) {
    let throwaway = Rc::new(StateDb::new_with_snaps(mined_block.root(), chain.state_cache().clone(), chain.snaps()).unwrap());
    let private_repo = chain.private_state_manager().state_repository(&mined_block.root()).unwrap();
    let throwaway_repo: Rc<dyn PrivateStateRepository> = Rc::from(private_repo.copy());
    (throwaway, throwaway_repo)
}

/// `createDualStatePrivateTransactionManagerMock`
fn dual_state_ptm() -> MockPtm {
    MockPtm {
        rules: vec![
            (enc_hash_for_contract_deployment(), Vec::new(), contract_create_abi_payload_bytes()),
            (enc_hash_for_set_function(), Vec::new(), contract_set_abi_payload_bytes()),
        ],
        ..Default::default()
    }
}

/// `createMPSPrivateTransactionManagerMock`
fn mps_ptm() -> MockPtm {
    let group = |psm: &Arc<crate::mps::PrivateStateMetadata>, desc: &str, member: &str| PrivacyGroup {
        type_: PRIVACY_GROUP_RESIDENT.into(),
        name: psm.name.clone(),
        privacy_group_id: b64(&psm.id.0),
        description: desc.into(),
        from: String::new(),
        members: Some(vec![member.to_string()]),
    };
    MockPtm {
        rules: vec![
            (enc_hash_for_contract_deployment(), vec!["BBB".into()], contract_create_abi_payload_bytes()),
            (enc_hash_for_set_function(), vec!["BBB".into()], contract_set_abi_payload_bytes()),
        ],
        zero_nil: true,
        mps: true,
        groups: vec![group(&psi1_psm(), "Resident Group 1", "AAA"), group(&psi2_psm(), "Resident Group 2", "BBB")],
        ..Default::default()
    }
}

/// `createInnerTransactionHandlerMock`: the `Receive()` of the private transaction inside a PMT tx
fn register_inner_transaction(ptm: &Arc<MockPtm>, outer_tx: &Transaction, data: &MockTxData) {
    let enclave_hash = EncryptedPayloadHash::from_bytes(outer_tx.data());
    let mut inner_tx = Transaction::new_transaction(1, data.to_address, U256::ZERO, 3000000, U256::ZERO, enc_hash_for_set_function().bytes().to_vec());
    inner_tx.set_private();
    let signed_tx = sign_tx(&inner_tx, &QuorumPrivateTxSigner, &data.from_private_key).unwrap();
    let json_signed_tx = serde_json::to_vec(&signed_tx).unwrap();
    ptm.dynamic.lock().unwrap().push((enclave_hash, Vec::new(), json_signed_tx));
}

fn run_prefetch(chain: &Arc<BlockChain>, gspec: &Genesis, mined_block: &Arc<Block>, future_block: &Arc<Block>) -> (Rc<StateDb>, Rc<dyn PrivateStateRepository>) {
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    // Import the canonical chain
    let (_, err) = chain.insert_chain(&[mined_block.clone()]);
    assert!(err.is_ok(), "{err:?}");
    let prefetcher = StatePrefetcher::new(Arc::new(gspec.config.clone().unwrap()), Arc::downgrade(chain), engine);
    let (throwaway, throwaway_repo) = create_throwaway_states(mined_block, chain);

    // When
    prefetcher.prefetch(future_block, &throwaway, &throwaway_repo, VmConfig::default(), &Arc::new(AtomicU32::new(0)));
    (throwaway, throwaway_repo)
}

fn slot0() -> Hash {
    Hash::ZERO
}

fn assert_prefetched_dual_state(mock_tx_data: &[MockTxData], throwaway: &StateDb, throwaway_repo: &Rc<dyn PrivateStateRepository>) {
    let throwaway_private_state = throwaway_repo.default_state().unwrap();
    for data in mock_tx_data {
        assert_eq!(2, throwaway.get_nonce(&data.from_address));
        assert_eq!(Hash::ZERO, throwaway.get_state(&data.to_address, &slot0()));
        assert_eq!(hash_of(CONTRACT_ARGUMENT_SET_VALUE), throwaway_private_state.get_state(&data.to_address, &slot0()));
    }
}

fn assert_prefetched_mps_state(mock_tx_data: &[MockTxData], throwaway: &StateDb, throwaway_repo: &Rc<dyn PrivateStateRepository>) {
    let throwaway_default_private_state = throwaway_repo.default_state().unwrap();
    let throwaway_ps1_private_state = throwaway_repo.state_psi(&psi1_psm().id).unwrap();
    let throwaway_ps2_private_state = throwaway_repo.state_psi(&psi2_psm().id).unwrap();
    for data in mock_tx_data {
        assert_eq!(2, throwaway.get_nonce(&data.from_address));
        assert_eq!(Hash::ZERO, throwaway.get_state(&data.to_address, &slot0()));
        assert_eq!(Hash::ZERO, throwaway_default_private_state.get_state(&data.to_address, &slot0()));
        assert_eq!(Hash::ZERO, throwaway_ps1_private_state.get_state(&data.to_address, &slot0()));
        assert_eq!(hash_of(CONTRACT_ARGUMENT_SET_VALUE), throwaway_ps2_private_state.get_state(&data.to_address, &slot0()));
    }
}

#[test]
fn test_prefetch_public_transaction() {
    let _g = PtmGuard::install(MockPtm::default());
    let mut mock_tx_data = create_mock_tx_data(CONTRACT_DEPLOYMENT_COUNT, TxType::Public);
    let (chain, gspec) = create_blockchain(&QUORUM_TEST_CHAIN_CONFIG, &mock_tx_data);
    let (mined_block, future_block) = create_blocks(&chain, &gspec, &mut mock_tx_data, None);

    let (throwaway, _) = run_prefetch(&chain, &gspec, &mined_block, &future_block);

    // Then
    for data in &mock_tx_data {
        assert_eq!(2, throwaway.get_nonce(&data.from_address));
        assert_eq!(hash_of(CONTRACT_ARGUMENT_SET_VALUE), throwaway.get_state(&data.to_address, &slot0()));
    }
}

#[test]
fn test_prefetch_private_dual_state_transaction() {
    let _g = PtmGuard::install(dual_state_ptm());
    let mut mock_tx_data = create_mock_tx_data(CONTRACT_DEPLOYMENT_COUNT, TxType::Private);
    let (chain, gspec) = create_blockchain(&QUORUM_TEST_CHAIN_CONFIG, &mock_tx_data);
    let (mined_block, future_block) = create_blocks(&chain, &gspec, &mut mock_tx_data, None);

    let (throwaway, throwaway_repo) = run_prefetch(&chain, &gspec, &mined_block, &future_block);

    assert_prefetched_dual_state(&mock_tx_data, &throwaway, &throwaway_repo);
}

#[test]
fn test_prefetch_private_mps_transaction() {
    let _g = PtmGuard::install(mps_ptm());
    let mut mock_tx_data = create_mock_tx_data(CONTRACT_DEPLOYMENT_COUNT, TxType::Private);
    let (chain, gspec) = create_blockchain(&QUORUM_MPS_TEST_CHAIN_CONFIG, &mock_tx_data);
    let (mined_block, future_block) = create_blocks(&chain, &gspec, &mut mock_tx_data, None);

    let (throwaway, throwaway_repo) = run_prefetch(&chain, &gspec, &mined_block, &future_block);

    assert_prefetched_mps_state(&mock_tx_data, &throwaway, &throwaway_repo);
}

#[test]
fn test_prefetch_private_dual_state_pmt_transaction() {
    let g = PtmGuard::install(dual_state_ptm());
    // Activate PMT
    let mut config = QUORUM_TEST_CHAIN_CONFIG.clone();
    config.privacy_precompile_block = Some(U256::ZERO);

    let mut mock_tx_data = create_mock_tx_data(CONTRACT_DEPLOYMENT_COUNT, TxType::Pmt);
    let (chain, gspec) = create_blockchain(&config, &mock_tx_data);
    let ptm = g.ptm.clone();
    let (mined_block, future_block) = create_blocks(&chain, &gspec, &mut mock_tx_data, Some(&|tx, data| register_inner_transaction(&ptm, tx, data)));

    let (throwaway, throwaway_repo) = run_prefetch(&chain, &gspec, &mined_block, &future_block);

    assert_prefetched_dual_state(&mock_tx_data, &throwaway, &throwaway_repo);
}

#[test]
fn test_prefetch_private_mps_pmt_transaction() {
    let g = PtmGuard::install(mps_ptm());
    // Activate PMT
    let mut config = QUORUM_MPS_TEST_CHAIN_CONFIG.clone();
    config.privacy_precompile_block = Some(U256::ZERO);

    let mut mock_tx_data = create_mock_tx_data(CONTRACT_DEPLOYMENT_COUNT, TxType::Pmt);
    let (chain, gspec) = create_blockchain(&config, &mock_tx_data);
    let ptm = g.ptm.clone();
    let (mined_block, future_block) = create_blocks(&chain, &gspec, &mut mock_tx_data, Some(&|tx, data| register_inner_transaction(&ptm, tx, data)));

    let (throwaway, throwaway_repo) = run_prefetch(&chain, &gspec, &mined_block, &future_block);

    assert_prefetched_mps_state(&mock_tx_data, &throwaway, &throwaway_repo);
}

#[allow(dead_code)]
fn _unused() {
    let _ = psi("x");
}
