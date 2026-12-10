//! The range filter over the bloom bit index (Go `eth/filters/filter_test.go` `TestFilters`,
//! but on a chain of real blocks: an emitter contract is called in blocks around the section
//! boundaries of the 4096-block bloombits sections). The same queries run with and without the
//! indexer behind `BloomStatus`; the results must be equal, and the indexed run must read the
//! stored bloom bits (a section whose bits are deleted makes the query fail).

use quorum_accounts::{Config as ManagerConfig, Manager};
use quorum_common::{Address, Hash, U256};
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::bloom_indexer::start_bloom_indexer;
use quorum_core::blockchain::BlockChain;
use quorum_core::chain_makers::{generate_chain, BlockGen};
use quorum_core::genesis::{Genesis, GenesisAccount};
use quorum_ethapi::backend::Backend;
use quorum_ethapi::chain_backend::{ChainBackend, ChainBackendConfig};
use quorum_ethapi::filters::Filter;
use quorum_ethdb::rawdb::new_memory_database;
use quorum_ethdb::Database;
use quorum_params::TEST_CHAIN_CONFIG;
use quorum_rpc::CallContext;
use quorum_types::{Log, PrivateStateIdentifier, Transaction};
use quorum_vm::Config as VmConfig;
use std::sync::Arc;
use std::time::{Duration, Instant};

const KEY: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";
/// `PUSH1 0 CALLDATALOAD  PUSH1 0 MSTORE  PUSH1 0 CALLDATALOAD  PUSH2 0xbeef  PUSH1 32 PUSH1 0 LOG2  STOP`:
/// LOG2 with topic 0 = 0xbeef, topic 1 = the first calldata word, data = that word
const EMITTER: &str = "60003560005260003561beef60206000a200";

fn topic(n: u64) -> Hash {
    let mut h = [0u8; 32];
    h[24..].copy_from_slice(&n.to_be_bytes());
    Hash(h)
}

struct Fixture {
    db: Arc<dyn Database>,
    chain: Arc<BlockChain>,
    emitter: Address,
    emit_blocks: Vec<u64>,
}

fn fixture(blocks: usize) -> Fixture {
    let key = quorum_crypto::hex_to_ecdsa(KEY).unwrap();
    let addr = quorum_crypto::pubkey_to_address(&key.public_key());
    let emitter = Address::from_slice(&[0xe0; 20]);
    let mut alloc = quorum_core::genesis::GenesisAlloc::new();
    alloc.insert(addr, GenesisAccount { balance: U256::from(1_000_000_000_000_000u64), ..Default::default() });
    alloc.insert(emitter, GenesisAccount { code: hex::decode(EMITTER).unwrap(), ..Default::default() });
    let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() };
    let db = new_memory_database();
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);
    let engine: Arc<dyn Engine> = Ethash::new_faker();

    // blocks just before, on and after the section boundaries (4095/4096) and some more
    let emit_blocks: Vec<u64> = vec![1, 2, 4094, 4095, 4096, 4097, 4500, 4700];
    let marks = emit_blocks.clone();
    let mut gen = |i: usize, block: &mut BlockGen| {
        let number = i as u64 + 1;
        if marks.contains(&number) {
            let mut data = vec![0u8; 32];
            data[24..].copy_from_slice(&(number % 3).to_be_bytes());
            let tx = Transaction::new_transaction(block.tx_nonce(&addr), emitter, U256::ZERO, 100_000, U256::ZERO, data);
            block.add_tx(Arc::new(quorum_types::sign_tx(&tx, &*signer, &key).unwrap()));
        }
    };
    let (chain_blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, blocks, Some(&mut gen));
    let chain = BlockChain::new(db.clone(), None, config, engine, VmConfig::default(), None, None, None).unwrap();
    let (_, r) = chain.insert_chain(&chain_blocks);
    r.unwrap();
    assert_eq!(chain.current_block().number_u64(), blocks as u64);
    Fixture { db, chain, emitter, emit_blocks }
}

fn backend(f: &Fixture, indexer: Option<Arc<quorum_core::chain_indexer::ChainIndexer>>) -> ChainBackend {
    let am = Arc::new(Manager::new(ManagerConfig { insecure_unlock_allowed: true }, vec![]));
    let b = ChainBackend::new(f.chain.clone(), f.db.clone(), am, ChainBackendConfig::default());
    match indexer {
        Some(i) => b.with_bloom_indexer(i),
        None => b,
    }
}

fn logs(b: &dyn Backend, begin: i64, end: i64, addresses: Vec<Address>, topics: Vec<Vec<Hash>>) -> Result<Vec<Log>, quorum_rpc::Error> {
    let mut filter = Filter::new_range(b, begin, end, addresses, topics, PrivateStateIdentifier::default());
    filter.logs(&CallContext::background())
}

#[test]
fn indexed_and_unindexed_filters_agree() {
    let f = fixture(4800);
    let idx = start_bloom_indexer(f.db.clone(), &*f.chain);
    let t = Instant::now();
    // 4800 blocks, 256 confirmations: section 0 (blocks 0..4096) is complete
    while idx.sections().0 != 1 {
        assert!(t.elapsed() < Duration::from_secs(60), "indexer at {} sections", idx.sections().0);
        std::thread::sleep(Duration::from_millis(20));
    }
    let plain = backend(&f, None);
    let indexed = backend(&f, Some(idx.clone()));
    assert_eq!(plain.bloom_status(), (4096, 0));
    assert_eq!(indexed.bloom_status(), (4096, 1));

    let e = f.emitter;
    let beef = topic(0xbeef);
    let cases: Vec<(&str, i64, i64, Vec<Address>, Vec<Vec<Hash>>, usize)> = vec![
        ("whole by address", 0, -1, vec![e], vec![], 8),
        ("whole by topic0", 0, -1, vec![], vec![vec![beef]], 8),
        ("whole by topic1 or", 0, -1, vec![e], vec![vec![], vec![topic(1), topic(2)]], 6),
        ("whole by topic1", 0, -1, vec![], vec![vec![beef], vec![topic(0)]], 2),
        ("narrow in the index", 1, 2, vec![e], vec![], 2),
        ("around the section boundary", 4090, 4100, vec![e], vec![], 4),
        ("crossing indexed into unindexed", 4000, 4600, vec![e], vec![], 5),
        ("inside the unindexed tail", 4400, 4800, vec![e], vec![], 2),
        ("last indexed block", 4095, 4095, vec![e], vec![], 1),
        ("no match", 0, -1, vec![Address::from_slice(&[0x11; 20])], vec![], 0),
        ("unknown topic", 0, -1, vec![], vec![vec![topic(0x1234)]], 0),
    ];
    for (name, begin, end, addrs, topics, want) in cases {
        let a = logs(&plain, begin, end, addrs.clone(), topics.clone()).unwrap();
        let b = logs(&indexed, begin, end, addrs, topics).unwrap();
        assert_eq!(a.len(), want, "{name}: unindexed");
        assert_eq!(a, b, "{name}: indexed result differs");
        let numbers: Vec<u64> = a.iter().map(|l| l.block_number).collect();
        assert!(numbers.windows(2).all(|w| w[0] <= w[1]), "{name}: not in block order");
        assert!(numbers.iter().all(|n| f.emit_blocks.contains(n)), "{name}");
    }

    // the indexed run reads the stored bits: without the bits of section 0 a query over it fails,
    // one above the index (which scans the headers) works
    let head = idx.section_head(0);
    for bit in 0..quorum_types::BLOOM_BIT_LENGTH as u16 {
        let mut key = vec![b'B'];
        key.extend_from_slice(&bit.to_be_bytes());
        key.extend_from_slice(&0u64.to_be_bytes());
        key.extend_from_slice(&head.0);
        f.db.delete(&key).unwrap();
    }
    assert!(logs(&indexed, 0, 4000, vec![e], vec![]).is_err(), "section 0 was not read from the index");
    assert_eq!(logs(&indexed, 4100, 4800, vec![e], vec![]).unwrap().len(), 2);
    assert_eq!(logs(&plain, 0, 4000, vec![e], vec![]).unwrap().len(), 2);
    idx.close().unwrap();
}
