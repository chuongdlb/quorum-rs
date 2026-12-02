//! The chain harness of the Go backend tests: `testutils.GenesisAndKeys`, `newBlockChain`,
//! `makeBlock` and friends (backend/engine_test.go, backend/backend_test.go), over the Rust
//! `quorum_core::BlockChain`.

use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;

use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, Engine, Istanbul, Signal};
use quorum_core::genesis::{default_genesis_block, Genesis};
use quorum_core::blockchain::BlockChain;
use quorum_crypto::PrivateKey;
use quorum_params::{ChainConfig, IstanbulConfig, TEST_CHAIN_CONFIG};
use quorum_types::{Block, Header, IstanbulExtra, QBFTExtra, ISTANBUL_DIGEST, ISTANBUL_EXTRA_VANITY};

use crate::common::{default_difficulty, EMPTY_BLOCK_NONCE};
use crate::config::Config;
use crate::istanbul_backend::IstanbulBackend;
use crate::validator::new_set;

/// A deterministic key (the Go tests use `crypto.GenerateKey`).
pub fn test_key(seed: u64) -> PrivateKey {
    let mut b = b"istanbul-backend-test".to_vec();
    b.extend(seed.to_be_bytes());
    quorum_crypto::to_ecdsa(&quorum_common::keccak256(&b).0).unwrap()
}

pub fn key_address(k: &PrivateKey) -> Address {
    quorum_crypto::pubkey_to_address(&k.public_key())
}

/// Go `testutils.Genesis`.
pub fn genesis(validators: &[Address], is_qbft: bool) -> Genesis {
    let mut g = default_genesis_block();
    let mut cc: ChainConfig = TEST_CHAIN_CONFIG.clone();
    // force enable Istanbul engine
    cc.istanbul = Some(IstanbulConfig::default());
    cc.ethash = None;
    g.config = Some(cc);
    g.difficulty = Some(default_difficulty());
    g.nonce = u64::from_be_bytes(EMPTY_BLOCK_NONCE.0);
    g.mixhash = ISTANBUL_DIGEST;
    if is_qbft {
        // appendValidators
        let mut vanity = g.extra_data.clone();
        vanity.extend(vec![0u8; ISTANBUL_EXTRA_VANITY - vanity.len()]);
        let ist = QBFTExtra { vanity_data: vanity, validators: validators.to_vec(), vote: None, round: 0, committed_seal: Vec::new() };
        g.extra_data = quorum_rlp::encode(&ist);
    } else {
        // appendValidatorsIstanbulExtra
        if g.extra_data.len() < ISTANBUL_EXTRA_VANITY {
            g.extra_data.extend(vec![0u8; ISTANBUL_EXTRA_VANITY]);
        }
        g.extra_data.truncate(ISTANBUL_EXTRA_VANITY);
        let ist = IstanbulExtra { validators: validators.to_vec(), seal: Vec::new(), committed_seal: Vec::new() };
        g.extra_data.extend(quorum_rlp::encode(&ist));
    }
    g
}

/// Go `testutils.GenesisAndKeys`.
pub fn genesis_and_keys(n: usize, is_qbft: bool, seed: u64) -> (Genesis, Vec<PrivateKey>) {
    let keys: Vec<PrivateKey> = (0..n).map(|i| test_key(seed * 1000 + i as u64)).collect();
    let addrs: Vec<Address> = keys.iter().map(key_address).collect();
    (genesis(&addrs, is_qbft), keys)
}

/// Go `newBlockchainFromConfig`: the backend uses the key of the proposer of the genesis
/// validator set.
pub fn new_blockchain_from_config(genesis: &Genesis, node_keys: &[PrivateKey], cfg: Config) -> (Arc<BlockChain>, Arc<IstanbulBackend>) {
    new_blockchain_with_key(genesis, node_keys, cfg, None)
}

/// [`new_blockchain_from_config`] with the backend key replaced afterwards (Go tests assign
/// `backend.privateKey`).
pub fn new_blockchain_with_key(genesis: &Genesis, node_keys: &[PrivateKey], cfg: Config, key_override: Option<PrivateKey>) -> (Arc<BlockChain>, Arc<IstanbulBackend>) {
    new_blockchain_with_db(genesis, node_keys, cfg, key_override, quorum_ethdb::rawdb::new_memory_database())
}

/// [`new_blockchain_with_key`] over the given database (a LevelDB with freezer on disk for the
/// tests that let Go read what Rust wrote).
pub fn new_blockchain_with_db(
    genesis: &Genesis,
    node_keys: &[PrivateKey],
    cfg: Config,
    key_override: Option<PrivateKey>,
    mem_db: Arc<dyn quorum_ethdb::Database>,
) -> (Arc<BlockChain>, Arc<IstanbulBackend>) {
    let cfg = Arc::new(cfg);

    // the validators of the genesis block and their proposer
    let genesis_validators = {
        let ext = &genesis.extra_data;
        if cfg.test_qbft_block.map_or(false, |b| b == U256::ZERO) {
            let e: QBFTExtra = quorum_rlp::decode(ext).unwrap();
            e.validators
        } else {
            let e: IstanbulExtra = quorum_rlp::decode(&ext[ISTANBUL_EXTRA_VANITY..]).unwrap();
            e.validators
        }
    };
    let proposer = new_set(&genesis_validators, &cfg.proposer_policy).get_proposer().unwrap().address();
    let key = key_override.unwrap_or_else(|| node_keys.iter().find(|k| key_address(k) == proposer).unwrap_or(&node_keys[0]).clone());

    let backend = IstanbulBackend::new(cfg, key, mem_db.clone());
    genesis.must_commit(&mem_db);

    let chain_config = Arc::new(genesis.config.clone().unwrap());
    let chain = BlockChain::new(mem_db, None, chain_config, backend.clone() as Arc<dyn Engine>, quorum_vm::Config::default(), None, None, None).expect("blockchain");
    let c2 = chain.clone();
    backend
        .start(chain.clone() as Arc<dyn ChainHeaderReader>, Box::new(move || c2.current_block()), Box::new(|db, h| quorum_ethdb::rawdb::has_bad_block(db, h)))
        .expect("start");

    let snap = backend.snapshot(&*chain, 0, Hash::default(), &[]).expect("snapshot");
    (chain, backend)
}

/// Go `newBlockChain`: `n` validators; `qbft_block` is the QBFT fork block (None: IBFT).
pub fn new_block_chain(n: usize, qbft_block: Option<u64>) -> (Arc<BlockChain>, Arc<IstanbulBackend>) {
    new_block_chain_with(n, qbft_block, |_| {})
}

/// [`new_block_chain`] with a tweak of the istanbul config (Go tests assign `engine.config`).
pub fn new_block_chain_with(n: usize, qbft_block: Option<u64>, tweak: impl FnOnce(&mut Config)) -> (Arc<BlockChain>, Arc<IstanbulBackend>) {
    let is_qbft = qbft_block == Some(0);
    let (genesis, keys) = genesis_and_keys(n, is_qbft, 1);
    let mut config = Config::default();
    config.test_qbft_block = qbft_block.map(U256::from);
    tweak(&mut config);
    new_blockchain_from_config(&genesis, &keys, config)
}

/// Go `makeHeader`.
pub fn make_header(parent: &Block, config: &Config) -> Header {
    let number = parent.number() + U256::from(1u64);
    Header {
        parent_hash: parent.hash(),
        number,
        gas_limit: quorum_core::block_validator::calc_gas_limit(parent, parent.gas_limit(), parent.gas_limit(), parent.gas_limit()),
        gas_used: 0,
        time: parent.time() + config.get_config(&number).block_period,
        difficulty: default_difficulty(),
        ..Default::default()
    }
}

/// Go `makeBlockWithoutSeal`.
pub fn make_block_without_seal(chain: &Arc<BlockChain>, engine: &Arc<IstanbulBackend>, parent: &Block) -> Block {
    let mut header = make_header(parent, engine.config());
    engine.prepare(&**chain, &mut header).ok();
    let (state, _) = chain.state_at(&parent.root()).expect("state");
    engine.finalize_and_assemble(&**chain, &mut header, &state, &[], &[], &[]).expect("assemble")
}

/// Go `makeBlock`: the block sealed by the engine.
pub fn make_block(chain: &Arc<BlockChain>, engine: &Arc<IstanbulBackend>, parent: &Block) -> Arc<Block> {
    let block = Arc::new(make_block_without_seal(chain, engine, parent));
    let (tx, rx) = channel();
    let stop = Signal::new();
    engine.seal(chain.clone() as Arc<dyn ChainHeaderReader>, block, tx, stop).expect("seal");
    rx.recv_timeout(Duration::from_secs(10)).expect("sealed block")
}

/// Go `updateQBFTBlock`.
pub fn update_qbft_block(block: &Block, addr: Address) -> Block {
    let mut header = block.header();
    header.coinbase = addr;
    block.with_seal(&header)
}
