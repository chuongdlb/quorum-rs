//! Port of `core/blockchain_test.go` (the tests are children of `blockchain.rs`: they use the
//! private fields of the chain, like the Go tests of package `core`).
//!
//! Deviation: `testInsertNonceError` swaps `blockchain.engine` for `ethash.NewFakeFailer(failNum)`
//! after creating the chain; the Rust chain's engine is immutable, so the chain is created with
//! the failing engine (the pristine chain only has the genesis block, the engine is only used for
//! the verification of the inserted chain).

use super::*;
use crate::chain_makers::{generate_chain, make_block_chain, make_header_chain, BlockGen};
use crate::genesis::Genesis;
use quorum_consensus::ethash::Ethash;
use quorum_ethdb::rawdb::{self, new_memory_database};
use quorum_params::{ALL_ETHASH_PROTOCOL_CHANGES, TEST_CHAIN_CONFIG};
use quorum_types::Header;

/// Go runs the tests one after the other; the bad hash set is process wide and the four bad hash
/// tests ban the same hashes (the header and block chains of seed 10), so they must not overlap.
static BAD_HASH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const CANONICAL_SEED: u8 = 1;
const FORK_SEED: u8 = 2;

fn faker() -> Arc<dyn Engine> {
    Ethash::new_faker()
}

fn full_faker() -> Arc<dyn Engine> {
    Ethash::new_full_faker()
}

fn new_chain(db: &Arc<dyn Database>, engine: Arc<dyn Engine>) -> Arc<BlockChain> {
    BlockChain::new(db.clone(), None, Arc::new(ALL_ETHASH_PROTOCOL_CHANGES.clone()), engine, VmConfig::default(), None, None, None).unwrap()
}

/// newCanonical creates a chain database, and injects a deterministic canonical chain. Depending
/// on the full flag, if creates either a full block chain or a header only chain.
fn new_canonical(engine: Arc<dyn Engine>, n: usize, full: bool) -> (Arc<dyn Database>, Arc<BlockChain>, Result<(), Error>) {
    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));

    // Initialize a fresh chain with only a genesis block
    let blockchain = new_chain(&db, engine.clone());
    // Create and inject the requested chain
    if n == 0 {
        return (db, blockchain, Ok(()));
    }
    if full {
        // Full block-chain requested
        let blocks = make_block_chain(&genesis, n, &engine, &db, CANONICAL_SEED);
        let (_, r) = blockchain.insert_chain(&blocks);
        return (db, blockchain, r);
    }
    // Header-only chain requested
    let headers = make_header_chain(&genesis.header(), n, &engine, &db, CANONICAL_SEED);
    let (_, r) = blockchain.insert_header_chain(&headers, 1);
    (db, blockchain, r)
}

/// Test fork of length N starting from block i
fn test_fork(blockchain: &Arc<BlockChain>, i: usize, n: usize, full: bool, comparator: &dyn Fn(U256, U256)) {
    // Copy old chain up to #i into a new db
    let (db, blockchain2, err) = new_canonical(faker(), i, full);
    err.expect("could not make new canonical in testFork");

    // Assert the chains have the same header/block at #i
    let (hash1, hash2) = if full {
        (blockchain.get_block_by_number(i as u64).unwrap().hash(), blockchain2.get_block_by_number(i as u64).unwrap().hash())
    } else {
        (blockchain.get_header_by_number(i as u64).unwrap().hash(), blockchain2.get_header_by_number(i as u64).unwrap().hash())
    };
    assert_eq!(hash1, hash2, "chain content mismatch at {i}: have hash {hash2:?}, want hash {hash1:?}");
    // Extend the newly created chain
    let mut block_chain_b = Vec::new();
    let mut header_chain_b = Vec::new();
    if full {
        block_chain_b = make_block_chain(&blockchain2.current_block(), n, &faker(), &db, FORK_SEED);
        let (_, r) = blockchain2.insert_chain(&block_chain_b);
        r.expect("failed to insert forking chain");
    } else {
        header_chain_b = make_header_chain(&blockchain2.current_header(), n, &faker(), &db, FORK_SEED);
        let (_, r) = blockchain2.insert_header_chain(&header_chain_b, 1);
        r.expect("failed to insert forking chain");
    }
    // Sanity check that the forked chain can be imported into the original
    let (td_pre, td_post);
    if full {
        td_pre = blockchain.get_td_by_hash(&blockchain.current_block().hash()).unwrap();
        test_block_chain_import(&block_chain_b, blockchain).expect("failed to import forked block chain");
        td_post = blockchain.get_td_by_hash(&block_chain_b.last().unwrap().hash()).unwrap();
    } else {
        td_pre = blockchain.get_td_by_hash(&blockchain.current_header().hash()).unwrap();
        test_header_chain_import(&header_chain_b, blockchain).expect("failed to import forked header chain");
        td_post = blockchain.get_td_by_hash(&header_chain_b.last().unwrap().hash()).unwrap();
    }
    // Compare the total difficulties of the chains
    comparator(td_pre, td_post);
    blockchain2.stop();
}

/// testBlockChainImport tries to process a chain of blocks, writing them into the database if
/// successful.
fn test_block_chain_import(chain: &[Arc<Block>], blockchain: &Arc<BlockChain>) -> Result<(), Error> {
    for block in chain {
        // Try and process the block
        let mut err = blockchain.engine.verify_header(&**blockchain, &block.header(), true).map_err(Error::from).err();
        if err.is_none() {
            err = blockchain.validator.validate_body(block).err();
        }
        if let Some(e) = err {
            if e == Error::KnownBlock {
                continue;
            }
            return Err(e);
        }
        let parent = blockchain.get_block_by_hash(&block.parent_hash()).unwrap();
        let statedb = Rc::new(StateDb::new(parent.root(), blockchain.state_cache.clone()).map_err(Error::Other)?);
        let private_state_repo: Rc<dyn PrivateStateRepository> = Rc::from(blockchain.private_state_manager().state_repository(&block.parent_hash()).map_err(Error::Other)?);
        let res = blockchain.processor.process(block, &statedb, &private_state_repo, VmConfig::default());
        let (receipts, _, _, used_gas) = match res {
            Ok(r) => r,
            Err(e) => {
                blockchain.report_block(block, None, &e);
                return Err(e);
            }
        };
        if let Err(e) = blockchain.validator.validate_state(block, &statedb, &receipts, used_gas) {
            blockchain.report_block(block, Some(&receipts), &e);
            return Err(e);
        }
        let _g = blockchain.chainmu.write().unwrap();
        let td = block.difficulty() + blockchain.get_td_by_hash(&block.parent_hash()).unwrap();
        rawdb::write_td(&*blockchain.db, &block.hash(), block.number_u64(), &td);
        rawdb::write_block(&*blockchain.db, block);
        statedb.commit(false).map_err(Error::Other)?;
    }
    Ok(())
}

/// testHeaderChainImport tries to process a chain of header, writing them into the database if
/// successful.
fn test_header_chain_import(chain: &[Arc<Header>], blockchain: &Arc<BlockChain>) -> Result<(), Error> {
    for header in chain {
        // Try and validate the header
        blockchain.engine.verify_header(&**blockchain, header, false).map_err(Error::from)?;
        // Manually insert the header into the database, but don't reorganise (allows subsequent
        // testing)
        let _g = blockchain.chainmu.write().unwrap();
        let td = header.difficulty + blockchain.get_td_by_hash(&header.parent_hash).unwrap();
        rawdb::write_td(&*blockchain.db, &header.hash(), header.number.as_limbs()[0], &td);
        rawdb::write_header(&*blockchain.db, header);
    }
    Ok(())
}

#[test]
fn test_last_block() {
    let (_, blockchain, err) = new_canonical(faker(), 0, true);
    err.unwrap();

    let blocks = make_block_chain(&blockchain.current_block(), 1, &full_faker(), &blockchain.db, 0);
    let (_, r) = blockchain.insert_chain(&blocks);
    r.expect("Failed to insert block");
    assert_eq!(blocks.last().unwrap().hash(), rawdb::read_head_block_hash(&*blockchain.db), "Write/Get HeadBlockHash failed");
    blockchain.stop();
}

/// Tests that given a starting canonical chain of a given size, it can be extended with various
/// length chains.
#[test]
fn test_extend_canonical_headers() {
    test_extend_canonical(false)
}
#[test]
fn test_extend_canonical_blocks() {
    test_extend_canonical(true)
}

fn better(td1: U256, td2: U256) {
    assert!(td2 > td1, "total difficulty mismatch: have {td2}, expected more than {td1}");
}

fn worse(td1: U256, td2: U256) {
    assert!(td2 < td1, "total difficulty mismatch: have {td2}, expected less than {td1}");
}

fn equal(td1: U256, td2: U256) {
    assert_eq!(td2, td1, "total difficulty mismatch: have {td2}, want {td1}");
}

fn test_extend_canonical(full: bool) {
    let length = 5;

    // Make first chain starting from genesis
    let (_, processor, err) = new_canonical(faker(), length, full);
    err.expect("failed to make new canonical chain");

    // Start fork from current height
    test_fork(&processor, length, 1, full, &better);
    test_fork(&processor, length, 2, full, &better);
    test_fork(&processor, length, 5, full, &better);
    test_fork(&processor, length, 10, full, &better);
    processor.stop();
}

/// Tests that given a starting canonical chain of a given size, creating shorter forks do not
/// take canonical ownership.
#[test]
fn test_shorter_fork_headers() {
    test_shorter_fork(false)
}
#[test]
fn test_shorter_fork_blocks() {
    test_shorter_fork(true)
}

fn test_shorter_fork(full: bool) {
    let length = 10;

    // Make first chain starting from genesis
    let (_, processor, err) = new_canonical(faker(), length, full);
    err.expect("failed to make new canonical chain");

    // Sum of numbers must be less than `length` for this to be a shorter fork
    test_fork(&processor, 0, 3, full, &worse);
    test_fork(&processor, 0, 7, full, &worse);
    test_fork(&processor, 1, 1, full, &worse);
    test_fork(&processor, 1, 7, full, &worse);
    test_fork(&processor, 5, 3, full, &worse);
    test_fork(&processor, 5, 4, full, &worse);
    processor.stop();
}

/// Tests that given a starting canonical chain of a given size, creating longer forks do take
/// canonical ownership.
#[test]
fn test_longer_fork_headers() {
    test_longer_fork(false)
}
#[test]
fn test_longer_fork_blocks() {
    test_longer_fork(true)
}

fn test_longer_fork(full: bool) {
    let length = 10;

    // Make first chain starting from genesis
    let (_, processor, err) = new_canonical(faker(), length, full);
    err.expect("failed to make new canonical chain");

    // Sum of numbers must be greater than `length` for this to be a longer fork
    test_fork(&processor, 0, 11, full, &better);
    test_fork(&processor, 0, 15, full, &better);
    test_fork(&processor, 1, 10, full, &better);
    test_fork(&processor, 1, 12, full, &better);
    test_fork(&processor, 5, 6, full, &better);
    test_fork(&processor, 5, 8, full, &better);
    processor.stop();
}

/// Tests that given a starting canonical chain of a given size, creating equal forks do take
/// canonical ownership.
#[test]
fn test_equal_fork_headers() {
    test_equal_fork(false)
}
#[test]
fn test_equal_fork_blocks() {
    test_equal_fork(true)
}

fn test_equal_fork(full: bool) {
    let length = 10;

    // Make first chain starting from genesis
    let (_, processor, err) = new_canonical(faker(), length, full);
    err.expect("failed to make new canonical chain");

    // Sum of numbers must be equal to `length` for this to be an equal fork
    test_fork(&processor, 0, 10, full, &equal);
    test_fork(&processor, 1, 9, full, &equal);
    test_fork(&processor, 2, 8, full, &equal);
    test_fork(&processor, 5, 5, full, &equal);
    test_fork(&processor, 6, 4, full, &equal);
    test_fork(&processor, 9, 1, full, &equal);
    processor.stop();
}

/// Tests that chains missing links do not get accepted by the processor.
#[test]
fn test_broken_header_chain() {
    test_broken_chain(false)
}
#[test]
fn test_broken_block_chain() {
    test_broken_chain(true)
}

fn test_broken_chain(full: bool) {
    // Make chain starting from genesis
    let (db, blockchain, err) = new_canonical(faker(), 10, full);
    err.expect("failed to make new canonical chain");

    // Create a forked chain, and try to insert with a missing link
    if full {
        let chain = make_block_chain(&blockchain.current_block(), 5, &faker(), &db, FORK_SEED)[1..].to_vec();
        assert!(test_block_chain_import(&chain, &blockchain).is_err(), "broken block chain not reported");
    } else {
        let chain = make_header_chain(&blockchain.current_header(), 5, &faker(), &db, FORK_SEED)[1..].to_vec();
        assert!(test_header_chain_import(&chain, &blockchain).is_err(), "broken header chain not reported");
    }
    blockchain.stop();
}

/// Tests that reorganising a long difficult chain after a short easy one overwrites the
/// canonical numbers and links in the database.
#[test]
fn test_reorg_long_headers() {
    test_reorg_long(false)
}
#[test]
fn test_reorg_long_blocks() {
    test_reorg_long(true)
}

fn test_reorg_long(full: bool) {
    test_reorg(&[0, 0, -9], &[0, 0, 0, -9], 393280, full);
}

/// Tests that reorganising a short difficult chain after a long easy one overwrites the
/// canonical numbers and links in the database.
#[test]
fn test_reorg_short_headers() {
    test_reorg_short(false)
}
#[test]
fn test_reorg_short_blocks() {
    test_reorg_short(true)
}

fn test_reorg_short(full: bool) {
    // Create a long easy chain vs. a short heavy one. Due to difficulty adjustment we need a
    // fairly long chain of blocks with different difficulties for a short one to become heavyer
    // than a long one. The 96 is an empirical value.
    let easy = vec![60i64; 96];
    let diff = vec![-9i64; easy.len() - 1];
    test_reorg(&easy, &diff, 12615120, full);
}

fn test_reorg(first: &[i64], second: &[i64], td: u64, full: bool) {
    // Create a pristine chain and database
    let (db, blockchain, err) = new_canonical(faker(), 0, full);
    err.expect("failed to create pristine chain");

    // Insert an easy and a difficult chain afterwards
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));
    let mut gen_first = |i: usize, b: &mut BlockGen| b.offset_time(first[i]);
    let (easy_blocks, _) = generate_chain(cfg.clone(), &blockchain.current_block(), &faker(), &db, first.len(), Some(&mut gen_first));
    let mut gen_second = |i: usize, b: &mut BlockGen| b.offset_time(second[i]);
    let (diff_blocks, _) = generate_chain(cfg, &blockchain.current_block(), &faker(), &db, second.len(), Some(&mut gen_second));
    if full {
        blockchain.insert_chain(&easy_blocks).1.expect("failed to insert easy chain");
        blockchain.insert_chain(&diff_blocks).1.expect("failed to insert difficult chain");
    } else {
        let easy_headers: Vec<Arc<Header>> = easy_blocks.iter().map(|b| Arc::new(b.header())).collect();
        let diff_headers: Vec<Arc<Header>> = diff_blocks.iter().map(|b| Arc::new(b.header())).collect();
        blockchain.insert_header_chain(&easy_headers, 1).1.expect("failed to insert easy chain");
        blockchain.insert_header_chain(&diff_headers, 1).1.expect("failed to insert difficult chain");
    }
    // Check that the chain is valid number and link wise
    if full {
        let mut prev = blockchain.current_block();
        let mut block = blockchain.get_block_by_number(blockchain.current_block().number_u64() - 1).unwrap();
        while block.number_u64() != 0 {
            assert_eq!(prev.parent_hash(), block.hash(), "parent block hash mismatch");
            let next = blockchain.get_block_by_number(block.number_u64() - 1).unwrap();
            prev = block;
            block = next;
        }
    } else {
        let mut prev = blockchain.current_header();
        let mut header = blockchain.get_header_by_number(blockchain.current_header().number.as_limbs()[0] - 1).unwrap();
        while header.number.as_limbs()[0] != 0 {
            assert_eq!(prev.parent_hash, header.hash(), "parent header hash mismatch");
            let next = blockchain.get_header_by_number(header.number.as_limbs()[0] - 1).unwrap();
            prev = header;
            header = next;
        }
    }
    // Make sure the chain total difficulty is the correct one
    let want = blockchain.genesis_block.read().unwrap().difficulty() + U256::from(td);
    let have = if full { blockchain.get_td_by_hash(&blockchain.current_block().hash()) } else { blockchain.get_td_by_hash(&blockchain.current_header().hash()) }.unwrap();
    assert_eq!(have, want, "total difficulty mismatch");
    blockchain.stop();
}

/// Tests that the insertion functions detect banned hashes.
#[test]
fn test_bad_header_hashes() {
    test_bad_hashes(false)
}
#[test]
fn test_bad_block_hashes() {
    test_bad_hashes(true)
}

fn test_bad_hashes(full: bool) {
    let _serial = BAD_HASH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Create a pristine chain and database
    let (db, blockchain, err) = new_canonical(faker(), 0, full);
    err.expect("failed to create pristine chain");

    // Create a chain, ban a hash and try to import
    let (bad, r);
    if full {
        let blocks = make_block_chain(&blockchain.current_block(), 3, &faker(), &db, 10);
        bad = blocks[2].header().hash();
        crate::blocks::set_bad_hash(bad, true);
        r = blockchain.insert_chain(&blocks).1;
    } else {
        let headers = make_header_chain(&blockchain.current_header(), 3, &faker(), &db, 10);
        bad = headers[2].hash();
        crate::blocks::set_bad_hash(bad, true);
        r = blockchain.insert_header_chain(&headers, 1).1;
    }
    crate::blocks::set_bad_hash(bad, false);
    assert_eq!(r, Err(Error::BlacklistedHash), "error mismatch: have: {r:?}, want: {:?}", Error::BlacklistedHash);
    blockchain.stop();
}

/// Tests that bad hashes are detected on boot, and the chain rolled back to a good state prior
/// to the bad hash.
#[test]
fn test_reorg_bad_header_hashes() {
    test_reorg_bad_hashes(false)
}
#[test]
fn test_reorg_bad_block_hashes() {
    test_reorg_bad_hashes(true)
}

fn test_reorg_bad_hashes(full: bool) {
    let _serial = BAD_HASH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Create a pristine chain and database
    let (db, blockchain, err) = new_canonical(faker(), 0, full);
    err.expect("failed to create pristine chain");
    // Create a chain, import and ban afterwards
    let headers = make_header_chain(&blockchain.current_header(), 4, &faker(), &db, 10);
    let blocks = make_block_chain(&blockchain.current_block(), 4, &faker(), &db, 10);

    let bad;
    if full {
        blockchain.insert_chain(&blocks).1.expect("failed to import blocks");
        assert_eq!(blockchain.current_block().hash(), blocks[3].hash(), "last block hash mismatch");
        bad = blocks[3].header().hash();
    } else {
        blockchain.insert_header_chain(&headers, 1).1.expect("failed to import headers");
        assert_eq!(blockchain.current_header().hash(), headers[3].hash(), "last header hash mismatch");
        bad = headers[3].hash();
    }
    crate::blocks::set_bad_hash(bad, true);
    blockchain.stop();

    // Create a new BlockChain and check that it rolled back the state.
    let ncm = BlockChain::new(blockchain.db.clone(), None, blockchain.chain_config.clone(), faker(), VmConfig::default(), None, None, None);
    crate::blocks::set_bad_hash(bad, false);
    let ncm = ncm.expect("failed to create new chain manager");
    if full {
        assert_eq!(ncm.current_block().hash(), blocks[2].header().hash(), "last block hash mismatch");
        assert_eq!(blocks[2].header().gas_limit, ncm.gas_limit(), "last  block gasLimit mismatch");
    } else {
        assert_eq!(ncm.current_header().hash(), headers[2].hash(), "last header hash mismatch");
    }
    ncm.stop();
}

/// Tests chain insertions in the face of one entity containing an invalid nonce.
#[test]
fn test_headers_insert_nonce_error() {
    test_insert_nonce_error(false)
}
#[test]
fn test_blocks_insert_nonce_error() {
    test_insert_nonce_error(true)
}

fn test_insert_nonce_error(full: bool) {
    let mut rng = 0x9E3779B97F4A7C15u64;
    for i in 1..25usize {
        // Create a pristine chain and database
        let db = new_memory_database();
        let genesis = Arc::new(Genesis::default().must_commit(&db));
        // choose where the engine fails (Go: `rand.Int() % len`)
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let fail_at = (rng % i as u64) as usize;
        let (fail_num, blocks, headers);
        if full {
            blocks = make_block_chain(&genesis, i, &faker(), &db, 0);
            fail_num = blocks[fail_at].number_u64();
            headers = Vec::new();
        } else {
            headers = make_header_chain(&genesis.header(), i, &faker(), &db, 0);
            fail_num = headers[fail_at].number.as_limbs()[0];
            blocks = Vec::new();
        }
        // (Go swaps the engine after creating the chain, see the module comment)
        let blockchain = new_chain(&db, Ethash::new_fake_failer(fail_num) as Arc<dyn Engine>);
        let (fail_res, err) = if full { blockchain.insert_chain(&blocks) } else { blockchain.insert_header_chain(&headers, 1) };
        // Check that the returned error indicates the failure
        assert_eq!(fail_res, fail_at, "test {i}: failure ({err:?}) index mismatch: have {fail_res}, want {fail_at}");
        // Check that all blocks after the failing block have been inserted
        for j in 0..(i - fail_at) as u64 {
            if full {
                assert!(blockchain.get_block_by_number(fail_num + j).is_none(), "test {i}: invalid block in chain");
            } else {
                assert!(blockchain.get_header_by_number(fail_num + j).is_none(), "test {i}: invalid header in chain");
            }
        }
        blockchain.stop();
    }
}

const TEST_KEY: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";

fn test_key_address() -> (quorum_crypto::PrivateKey, Address) {
    let key = quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap();
    let address = quorum_crypto::pubkey_to_address(&key.public_key());
    (key, address)
}

fn gspec_with(address: Address, funds: u64) -> Genesis {
    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, crate::genesis::GenesisAccount { balance: U256::from(funds), ..Default::default() });
    Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() }
}

/// A database with a freezer in a fresh temporary directory (Go: `rawdb.NewDatabaseWithFreezer`
/// over a memory database).
fn make_freezer_db(gspec: &Genesis) -> (Arc<dyn Database>, std::path::PathBuf) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("quorum-core-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    let kv: Arc<dyn quorum_ethdb::KeyValueStore> = Arc::new(quorum_ethdb::memorydb::MemoryDb::new());
    let db: Arc<dyn Database> = rawdb::new_database_with_freezer(kv, &dir, "", false).expect("failed to create temp freezer db");
    gspec.must_commit(&db);
    (db, dir)
}

fn tx_trie_root(txs: &[Arc<quorum_types::Transaction>]) -> Hash {
    quorum_types::derive_sha(txs, &mut quorum_trie::StackTrie::new(None))
}

fn receipts_root(r: &[quorum_types::Receipt]) -> Hash {
    quorum_types::derive_sha(r, &mut quorum_trie::StackTrie::new(None))
}

/// Tests that fast importing a block chain produces the same chain data as the classical full
/// block processing.
#[test]
fn test_fast_vs_full_chains() {
    // Configure and generate a sample block chain
    let gendb = new_memory_database();
    let (key, address) = test_key_address();
    let gspec = gspec_with(address, 1000000000);
    let genesis = Arc::new(gspec.must_commit(&gendb));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);
    let mut gen = |i: usize, block: &mut BlockGen| {
        block.set_coinbase(Address::default());

        // If the block number is multiple of 3, send a few bonus transactions to the miner
        if i % 3 == 2 {
            for _ in 0..(i % 4 + 1) {
                let tx = quorum_types::Transaction::new_transaction(block.tx_nonce(&address), Address::default(), U256::from(1000u64), quorum_params::TX_GAS, U256::ZERO, Vec::new());
                block.add_tx(Arc::new(quorum_types::sign_tx(&tx, &*signer, &key).unwrap()));
            }
        }
        // (Go: `if i%5 == 5` never holds, no uncles are added)
    };
    let (blocks, receipts) = generate_chain(Some(config.clone()), &genesis, &faker(), &gendb, 1024, Some(&mut gen));
    // Import the chain as an archive node for the comparison baseline
    let archive_db = new_memory_database();
    gspec.must_commit(&archive_db);
    let archive = BlockChain::new(archive_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let (n, r) = archive.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("failed to process block {n}: {e}"));
    // Fast import the chain as a non-archive node to test
    let fast_db = new_memory_database();
    gspec.must_commit(&fast_db);
    let fast = BlockChain::new(fast_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = fast.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    let (n, r) = fast.insert_receipt_chain(&blocks, &receipts, 0);
    r.unwrap_or_else(|e| panic!("failed to insert receipt {n}: {e}"));
    // Freezer style fast import the chain.
    let (ancient_db, frdir) = make_freezer_db(&gspec);
    let ancient = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let (n, r) = ancient.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    let (n, r) = ancient.insert_receipt_chain(&blocks, &receipts, (blocks.len() / 2) as u64);
    r.unwrap_or_else(|e| panic!("failed to insert receipt {n}: {e}"));

    // Iterate over all chain data components, and cross reference
    for b in &blocks {
        let (num, hash) = (b.number_u64(), b.hash());

        let (ftd, atd) = (fast.get_td_by_hash(&hash), archive.get_td_by_hash(&hash));
        assert_eq!(ftd, atd, "block #{num} [{hash:?}]: td mismatch: fastdb {ftd:?}, archivedb {atd:?}");
        let (antd, artd) = (ancient.get_td_by_hash(&hash), archive.get_td_by_hash(&hash));
        assert_eq!(antd, artd, "block #{num} [{hash:?}]: td mismatch: ancientdb {antd:?}, archivedb {artd:?}");
        let (fheader, aheader) = (fast.get_header_by_hash(&hash).unwrap(), archive.get_header_by_hash(&hash).unwrap());
        assert_eq!(fheader.hash(), aheader.hash(), "block #{num} [{hash:?}]: header mismatch");
        let (anheader, arheader) = (ancient.get_header_by_hash(&hash).unwrap(), archive.get_header_by_hash(&hash).unwrap());
        assert_eq!(anheader.hash(), arheader.hash(), "block #{num} [{hash:?}]: header mismatch");
        let (fblock, arblock, anblock) = (fast.get_block_by_hash(&hash).unwrap(), archive.get_block_by_hash(&hash).unwrap(), ancient.get_block_by_hash(&hash).unwrap());
        assert!(fblock.hash() == arblock.hash() && anblock.hash() == arblock.hash(), "block #{num} [{hash:?}]: block mismatch");
        assert!(
            tx_trie_root(fblock.transactions()) == tx_trie_root(arblock.transactions()) && tx_trie_root(anblock.transactions()) == tx_trie_root(arblock.transactions()),
            "block #{num} [{hash:?}]: transactions mismatch"
        );
        assert!(
            quorum_types::calc_uncle_hash(fblock.uncles()) == quorum_types::calc_uncle_hash(arblock.uncles()) && quorum_types::calc_uncle_hash(anblock.uncles()) == quorum_types::calc_uncle_hash(arblock.uncles()),
            "block #{num} [{hash:?}]: uncles mismatch"
        );
        let rd = |db: &Arc<dyn Database>| rawdb::read_receipts(&**db, &hash, rawdb::read_header_number(&**db, &hash).unwrap(), &fast.config()).unwrap();
        let (freceipts, areceipts) = (rd(&fast_db), rd(&archive_db));
        let _anreceipts = rd(&ancient_db);
        assert_eq!(receipts_root(&freceipts), receipts_root(&areceipts), "block #{num} [{hash:?}]: receipts mismatch");
    }
    // Check that the canonical chains are the same between the databases
    for i in 0..(blocks.len() + 1) as u64 {
        let (fhash, ahash) = (rawdb::read_canonical_hash(&*fast_db, i), rawdb::read_canonical_hash(&*archive_db, i));
        assert_eq!(fhash, ahash, "block #{i}: canonical hash mismatch: fastdb {fhash:?}, archivedb {ahash:?}");
        let (anhash, arhash) = (rawdb::read_canonical_hash(&*ancient_db, i), rawdb::read_canonical_hash(&*archive_db, i));
        assert_eq!(anhash, arhash, "block #{i}: canonical hash mismatch: ancientdb {anhash:?}, archivedb {arhash:?}");
    }
    archive.stop();
    fast.stop();
    ancient.stop();
    let _ = std::fs::remove_dir_all(frdir);
}

/// Tests that various import methods move the chain head pointers to the correct positions.
#[test]
fn test_light_vs_fast_vs_full_chain_heads() {
    // Configure and generate a sample block chain
    let gendb = new_memory_database();
    let (_, address) = test_key_address();
    let gspec = gspec_with(address, 1000000000);
    let genesis = Arc::new(gspec.must_commit(&gendb));
    let config = Arc::new(gspec.config.clone().unwrap());
    let height = 1024u64;
    let (blocks, receipts) = generate_chain(Some(config.clone()), &genesis, &faker(), &gendb, height as usize, None);

    // makeDb creates a db instance for testing.
    let make_db = || make_freezer_db(&gspec);
    // Configure a subchain to roll back
    let remove = blocks[(height / 2) as usize].number_u64();

    // Create a small assertion method to check the three heads
    let check = |kind: &str, chain: &Arc<BlockChain>, header: u64, fast: u64, block: u64| {
        assert_eq!(chain.current_block().number_u64(), block, "{kind} head block mismatch");
        assert_eq!(chain.current_fast_block().number_u64(), fast, "{kind} head fast-block mismatch");
        assert_eq!(chain.current_header().number.as_limbs()[0], header, "{kind} head header mismatch");
    };
    // Import the chain as an archive node and ensure all pointers are updated
    let (archive_db, d1) = make_db();
    let mut archive_caching = CacheConfig::default();
    archive_caching.trie_dirty_disabled = true;

    let archive = BlockChain::new(archive_db.clone(), Some(archive_caching), config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();
    let (n, r) = archive.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("failed to process block {n}: {e}"));

    check("archive", &archive, height, height, height);
    archive.set_head(remove - 1).unwrap();
    check("archive", &archive, height / 2, height / 2, height / 2);

    // Import the chain as a non-archive node and ensure all pointers are updated
    let (fast_db, d2) = make_db();
    let fast = BlockChain::new(fast_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = fast.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    let (n, r) = fast.insert_receipt_chain(&blocks, &receipts, 0);
    r.unwrap_or_else(|e| panic!("failed to insert receipt {n}: {e}"));
    check("fast", &fast, height, height, 0);
    fast.set_head(remove - 1).unwrap();
    check("fast", &fast, height / 2, height / 2, 0);

    // Import the chain as a ancient-first node and ensure all pointers are updated
    let (ancient_db, d3) = make_db();
    let ancient = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let (n, r) = ancient.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    let (n, r) = ancient.insert_receipt_chain(&blocks, &receipts, (3 * blocks.len() / 4) as u64);
    r.unwrap_or_else(|e| panic!("failed to insert receipt {n}: {e}"));
    check("ancient", &ancient, height, height, 0);
    ancient.set_head(remove - 1).unwrap();
    check("ancient", &ancient, 0, 0, 0);

    let frozen = ancient_db.ancients().unwrap_or(u64::MAX);
    assert_eq!(frozen, 1, "failed to truncate ancient store, want 1, have {frozen}");
    // Import the chain as a light node and ensure all pointers are updated
    let (light_db, d4) = make_db();
    let light = BlockChain::new(light_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();
    let (n, r) = light.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));

    check("light", &light, height, 0, 0);
    light.set_head(remove - 1).unwrap();
    check("light", &light, height / 2, 0, 0);
    for c in [&archive, &fast, &ancient, &light] {
        c.stop();
    }
    for d in [d1, d2, d3, d4] {
        let _ = std::fs::remove_dir_all(d);
    }
}

fn key_addr(hexkey: &str) -> (quorum_crypto::PrivateKey, Address) {
    let key = quorum_crypto::hex_to_ecdsa(hexkey).unwrap();
    let address = quorum_crypto::pubkey_to_address(&key.public_key());
    (key, address)
}

fn sign(tx: quorum_types::Transaction, signer: &dyn quorum_types::Signer, key: &quorum_crypto::PrivateKey) -> Arc<quorum_types::Transaction> {
    Arc::new(quorum_types::sign_tx(&tx, signer, key).unwrap())
}

fn transfer(nonce: u64, to: Address, value: u64) -> quorum_types::Transaction {
    quorum_types::Transaction::new_transaction(nonce, to, U256::from(value), quorum_params::TX_GAS, U256::ZERO, Vec::new())
}

/// Tests that chain reorganisations handle transaction removals and reinsertions.
#[test]
fn test_chain_tx_reorgs() {
    let (key1, addr1) = key_addr("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291");
    let (key2, addr2) = key_addr("8a1f9a8f95be41cd7ccb6168179afb4504aefe388d1e14474d32c45c72ce7b7a");
    let (key3, addr3) = key_addr("49a7b37aa6f6645917e7b807e9d1c00d4fa71f18343b0d4122a4d2df64dd6fee");
    let db = new_memory_database();
    let mut alloc = crate::genesis::GenesisAlloc::new();
    for a in [addr1, addr2, addr3] {
        alloc.insert(a, crate::genesis::GenesisAccount { balance: U256::from(1000000u64), ..Default::default() });
    }
    let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), gas_limit: 700000000, alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);

    // Create two transactions shared between the chains:
    //  - postponed: transaction included at a later block in the forked chain
    //  - swapped: transaction included at the same block number in the forked chain
    let postponed = sign(transfer(0, addr1, 1000), &*signer, &key1);
    let swapped = sign(transfer(1, addr1, 1000), &*signer, &key1);

    // Create two transactions that will be dropped by the forked chain:
    //  - pastDrop: transaction dropped retroactively from a past block
    //  - freshDrop: transaction dropped exactly at the block where the reorg is detected
    let (mut past_drop, mut fresh_drop) = (None, None);

    // Create three transactions that will be added in the forked chain:
    //  - pastAdd:   transaction added before the reorganization is detected
    //  - freshAdd:  transaction added at the exact block the reorg is detected
    //  - futureAdd: transaction added after the reorg has already finished
    let (mut past_add, mut fresh_add, mut future_add) = (None, None, None);

    let mut gen1 = |i: usize, gen: &mut BlockGen| match i {
        0 => {
            let t = sign(transfer(gen.tx_nonce(&addr2), addr2, 1000), &*signer, &key2);
            past_drop = Some(t.clone());
            gen.add_tx(t); // This transaction will be dropped in the fork from below the split point
            gen.add_tx(postponed.clone()); // This transaction will be postponed till block #3 in the fork
        }
        2 => {
            let t = sign(transfer(gen.tx_nonce(&addr2), addr2, 1000), &*signer, &key2);
            fresh_drop = Some(t.clone());
            gen.add_tx(t); // This transaction will be dropped in the fork from exactly at the split point
            gen.add_tx(swapped.clone()); // This transaction will be swapped out at the exact height

            gen.offset_time(9); // Lower the block difficulty to simulate a weaker chain
        }
        _ => {}
    };
    let (chain, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 3, Some(&mut gen1));
    // Import the chain. This runs all block validation rules.
    let blockchain = BlockChain::new(db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();
    let (i, r) = blockchain.insert_chain(&chain);
    r.unwrap_or_else(|e| panic!("failed to insert original chain[{i}]: {e}"));

    // overwrite the old chain
    let mut gen2 = |i: usize, gen: &mut BlockGen| match i {
        0 => {
            let t = sign(transfer(gen.tx_nonce(&addr3), addr3, 1000), &*signer, &key3);
            past_add = Some(t.clone());
            gen.add_tx(t); // This transaction needs to be injected during reorg
        }
        2 => {
            gen.add_tx(postponed.clone()); // This transaction was postponed from block #1 in the original chain
            gen.add_tx(swapped.clone()); // This transaction was swapped from the exact current spot in the original chain

            let t = sign(transfer(gen.tx_nonce(&addr3), addr3, 1000), &*signer, &key3);
            fresh_add = Some(t.clone());
            gen.add_tx(t); // This transaction will be added exactly at reorg time
        }
        3 => {
            let t = sign(transfer(gen.tx_nonce(&addr3), addr3, 1000), &*signer, &key3);
            future_add = Some(t.clone());
            gen.add_tx(t); // This transaction will be added after a full reorg
        }
        _ => {}
    };
    let (chain, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 5, Some(&mut gen2));
    blockchain.insert_chain(&chain).1.expect("failed to insert forked chain");

    // removed tx
    for (i, tx) in [past_drop.unwrap(), fresh_drop.unwrap()].iter().enumerate() {
        assert!(rawdb::read_transaction(&*db, &tx.hash()).is_none(), "drop {i}: tx found while shouldn't have been");
        assert!(rawdb::read_receipt(&*db, &tx.hash(), &blockchain.config()).is_none(), "drop {i}: receipt found while shouldn't have been");
    }
    // added tx
    for (i, tx) in [past_add.unwrap(), fresh_add.unwrap(), future_add.unwrap()].iter().enumerate() {
        assert!(rawdb::read_transaction(&*db, &tx.hash()).is_some(), "add {i}: expected tx to be found");
        assert!(rawdb::read_receipt(&*db, &tx.hash(), &blockchain.config()).is_some(), "add {i}: expected receipt to be found");
    }
    // shared tx
    for (i, tx) in [postponed, swapped].iter().enumerate() {
        assert!(rawdb::read_transaction(&*db, &tx.hash()).is_some(), "share {i}: expected tx to be found");
        assert!(rawdb::read_receipt(&*db, &tx.hash(), &blockchain.config()).is_some(), "share {i}: expected receipt to be found");
    }
    blockchain.stop();
}

/// This EVM code generates a log when the contract is created.
fn log_code() -> Vec<u8> {
    quorum_common::bytes::hex2bytes("60606040525b7f24ec1d3ff24c2f6ff210738839dbc339cd45a5294d85c79361016243157aae7b60405180905060405180910390a15b600a8060416000396000f360606040526008565b00")
}

fn creation(nonce: u64, code: Vec<u8>) -> quorum_types::Transaction {
    quorum_types::Transaction::new_contract_creation(nonce, U256::ZERO, 1000000, U256::ZERO, code)
}

fn funded_genesis(addr: Address, balance: u128) -> Genesis {
    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(addr, crate::genesis::GenesisAccount { balance: U256::from(balance), ..Default::default() });
    Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() }
}

#[test]
fn test_log_reorgs() {
    let (key1, addr1) = key_addr("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291");
    let db = new_memory_database();
    // this code generates a log
    let code = log_code();
    let gspec = funded_genesis(addr1, 10000000000000);
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);

    let blockchain = BlockChain::new(db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let (rm_logs_ch, _sub) = blockchain.subscribe_removed_logs_event().unwrap();
    let mut gen = |i: usize, g: &mut BlockGen| {
        if i == 1 {
            g.add_tx(sign(creation(g.tx_nonce(&addr1), code.clone()), &*signer, &key1));
        }
    };
    let (chain, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 2, Some(&mut gen));
    blockchain.insert_chain(&chain).1.expect("failed to insert chain");

    let (chain, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 3, None);
    blockchain.insert_chain(&chain).1.expect("failed to insert forked chain");
    let ev = rm_logs_ch.recv_timeout(std::time::Duration::from_secs(1)).expect("Timeout. There is no RemovedLogsEvent has been sent.");
    assert!(!ev.logs.is_empty(), "expected logs");
    blockchain.stop();
}

fn check_log_events(logs_ch: &std::sync::mpsc::Receiver<Vec<quorum_types::Log>>, rm_logs_ch: &std::sync::mpsc::Receiver<crate::events::RemovedLogsEvent>, want_new: usize, want_removed: usize) {
    // (Go reads len(ch): the events queued so far; the Rust feed is unbounded and delivers
    // synchronously from the inserting thread, so draining gives the same count.)
    let new: Vec<_> = logs_ch.try_iter().collect();
    let removed: Vec<_> = rm_logs_ch.try_iter().collect();
    assert_eq!(new.len(), want_new, "wrong number of log events: got {}, want {want_new}", new.len());
    assert_eq!(removed.len(), want_removed, "wrong number of removed log events: got {}, want {want_removed}", removed.len());
}

/// This test checks that log events and RemovedLogsEvent are sent when the chain reorganizes.
#[test]
fn test_log_rebirth() {
    let (key1, addr1) = key_addr("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291");
    let db = new_memory_database();
    let gspec = funded_genesis(addr1, 10000000000000);
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);
    let engine = faker();
    let blockchain = BlockChain::new(db.clone(), None, config.clone(), engine.clone(), VmConfig::default(), None, None, None).unwrap();

    // The event channels.
    let (new_log_ch, _s1) = blockchain.subscribe_logs_event().unwrap();
    let (rm_logs_ch, _s2) = blockchain.subscribe_removed_logs_event().unwrap();

    // This chain contains a single log.
    let mut gen = |i: usize, g: &mut BlockGen| {
        if i == 1 {
            g.add_tx(sign(creation(g.tx_nonce(&addr1), log_code()), &*signer, &key1));
        }
    };
    let (chain, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 2, Some(&mut gen));
    blockchain.insert_chain(&chain).1.expect("failed to insert chain");
    check_log_events(&new_log_ch, &rm_logs_ch, 1, 0);

    // Generate long reorg chain containing another log. Inserting the chain removes one log and
    // adds one.
    let mut gen = |i: usize, g: &mut BlockGen| {
        if i == 1 {
            g.add_tx(sign(creation(g.tx_nonce(&addr1), log_code()), &*signer, &key1));
            g.offset_time(-9); // higher block difficulty
        }
    };
    let (fork_chain, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 2, Some(&mut gen));
    blockchain.insert_chain(&fork_chain).1.expect("failed to insert forked chain");
    check_log_events(&new_log_ch, &rm_logs_ch, 1, 1);

    // This chain segment is rooted in the original chain, but doesn't contain any logs. When
    // inserting it, the canonical chain switches away from forkChain and re-emits the log event
    // for the old chain, as well as a RemovedLogsEvent for forkChain.
    let (new_blocks, _) = generate_chain(Some(config.clone()), chain.last().unwrap(), &engine, &db, 1, None);
    blockchain.insert_chain(&new_blocks).1.expect("failed to insert forked chain");
    check_log_events(&new_log_ch, &rm_logs_ch, 1, 1);
    blockchain.stop();
}

/// This test is a variation of TestLogRebirth. It verifies that log events are emitted when a
/// side chain containing log events overtakes the canonical chain.
#[test]
fn test_side_log_rebirth() {
    let (key1, addr1) = key_addr("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291");
    let db = new_memory_database();
    let gspec = funded_genesis(addr1, 10000000000000);
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);
    let blockchain = BlockChain::new(db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let (new_log_ch, _s1) = blockchain.subscribe_logs_event().unwrap();
    let (rm_logs_ch, _s2) = blockchain.subscribe_removed_logs_event().unwrap();

    let mut gen = |i: usize, g: &mut BlockGen| {
        if i == 1 {
            g.offset_time(-9); // higher block difficulty
        }
    };
    let (chain, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 2, Some(&mut gen));
    blockchain.insert_chain(&chain).1.expect("failed to insert forked chain");
    check_log_events(&new_log_ch, &rm_logs_ch, 0, 0);

    // Generate side chain with lower difficulty
    let mut gen = |i: usize, g: &mut BlockGen| {
        if i == 1 {
            g.add_tx(sign(creation(g.tx_nonce(&addr1), log_code()), &*signer, &key1));
        }
    };
    let (side_chain, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 2, Some(&mut gen));
    blockchain.insert_chain(&side_chain).1.expect("failed to insert forked chain");
    check_log_events(&new_log_ch, &rm_logs_ch, 0, 0);

    // Generate a new block based on side chain.
    let (new_blocks, _) = generate_chain(Some(config.clone()), side_chain.last().unwrap(), &faker(), &db, 1, None);
    blockchain.insert_chain(&new_blocks).1.expect("failed to insert forked chain");
    check_log_events(&new_log_ch, &rm_logs_ch, 1, 0);
    blockchain.stop();
}

#[test]
fn test_reorg_side_event() {
    let db = new_memory_database();
    let (key1, addr1) = key_addr("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291");
    let gspec = funded_genesis(addr1, 10000000000000);
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);

    let blockchain = BlockChain::new(db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let (chain, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 3, None);
    blockchain.insert_chain(&chain).1.expect("failed to insert chain");

    let mut gen = |i: usize, g: &mut BlockGen| {
        let tx = sign(creation(g.tx_nonce(&addr1), Vec::new()), &*signer, &key1);
        if i == 2 {
            g.offset_time(-9);
        }
        g.add_tx(tx);
    };
    let (replacement_blocks, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 4, Some(&mut gen));
    let (chain_side_ch, _sub) = blockchain.subscribe_chain_side_event().unwrap();
    blockchain.insert_chain(&replacement_blocks).1.expect("failed to insert chain");

    // first two block of the secondary chain are for a brief moment considered side chains
    // because up to that point the first one is considered the heavier chain.
    let expected_side_hashes: std::collections::HashSet<Hash> = [replacement_blocks[0].hash(), replacement_blocks[1].hash(), chain[0].hash(), chain[1].hash(), chain[2].hash()].into_iter().collect();

    let mut i = 0;
    let timeout = std::time::Duration::from_secs(10);
    while i < expected_side_hashes.len() {
        let ev = chain_side_ch.recv_timeout(timeout).expect("Timeout. Possibly not all blocks were triggered for sideevent");
        assert!(expected_side_hashes.contains(&ev.block.hash()), "{i}: didn't expect {:?} to be in side chain", ev.block.hash());
        i += 1;
    }
    // make sure no more events are fired
    assert!(chain_side_ch.recv_timeout(std::time::Duration::from_millis(250)).is_err(), "unexpected event fired");
    blockchain.stop();
}

/// Tests if the canonical block can be fetched from the database during chain insertion.
#[test]
fn test_canonical_block_retrieval() {
    let (_, blockchain, err) = new_canonical(faker(), 0, true);
    err.unwrap();

    let genesis = blockchain.genesis_block.read().unwrap().clone();
    let (chain, _) = generate_chain(Some(blockchain.chain_config.clone()), &genesis, &faker(), &blockchain.db, 10, None);

    let mut pend = Vec::new();
    for (i, block) in chain.iter().enumerate() {
        let (bc, block) = (blockchain.clone(), block.clone());
        pend.push(std::thread::spawn(move || {
            // try to retrieve a block by its canonical hash and see if the block data can be retrieved.
            loop {
                let ch = rawdb::read_canonical_hash(&*bc.db, block.number_u64());
                if ch == Hash::default() {
                    std::thread::yield_now();
                    continue; // busy wait for canonical hash to be written
                }
                assert_eq!(ch, block.hash(), "unknown canonical hash, want {:?}, got {ch:?}", block.hash());
                let fb = rawdb::read_block(&*bc.db, &ch, block.number_u64()).unwrap_or_else(|| panic!("unable to retrieve block {} for canonical hash: {ch:?}", block.number_u64()));
                assert_eq!(fb.hash(), block.hash(), "invalid block hash for block {}", block.number_u64());
                return;
            }
        }));
        blockchain.insert_chain(&[chain[i].clone()]).1.unwrap_or_else(|e| panic!("failed to insert block {i}: {e}"));
    }
    for p in pend {
        p.join().unwrap();
    }
    blockchain.stop();
}

#[test]
fn test_eip155_transition() {
    // Configure and generate a sample block chain
    let db = new_memory_database();
    let (key, address) = key_addr("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291");
    let mut da = [0u8; 20];
    da[0] = 1;
    let delete_addr = Address::from(da);
    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, crate::genesis::GenesisAccount { balance: U256::from(1000000000u64), ..Default::default() });
    alloc.insert(delete_addr, crate::genesis::GenesisAccount::default());
    let cfg = quorum_params::ChainConfig { chain_id: Some(U256::from(10u64)), eip150_block: Some(U256::ZERO), eip155_block: Some(U256::from(2u64)), homestead_block: Some(U256::ZERO), ..Default::default() };
    let gspec = Genesis { config: Some(cfg.clone()), alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(cfg);

    let blockchain = BlockChain::new(db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let latest = quorum_types::latest_signer(&config);
    let mut gen = |i: usize, block: &mut BlockGen| {
        let basic_tx = |block: &BlockGen, signer: &dyn quorum_types::Signer| {
            sign(quorum_types::Transaction::new_transaction(block.tx_nonce(&address), Address::default(), U256::ZERO, 21000, U256::ZERO, Vec::new()), signer, &key)
        };
        match i {
            0 => {
                let tx = basic_tx(block, &quorum_types::HomesteadSigner);
                block.add_tx(tx);
            }
            2 | 3 => {
                let tx = basic_tx(block, &quorum_types::HomesteadSigner);
                block.add_tx(tx);
                let tx = basic_tx(block, &*latest);
                block.add_tx(tx);
            }
            _ => {}
        }
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 4, Some(&mut gen));

    blockchain.insert_chain(&blocks).1.unwrap();
    let block = blockchain.get_block_by_number(1).unwrap();
    assert!(!block.transactions()[0].protected(), "Expected block[0].txs[0] to not be replay protected");

    let block = blockchain.get_block_by_number(3).unwrap();
    assert!(!block.transactions()[0].protected(), "Expected block[3].txs[0] to not be replay protected");
    assert!(block.transactions()[1].protected(), "Expected block[3].txs[1] to be replay protected");
    blockchain.insert_chain(&blocks[4..]).1.unwrap();

    // generate an invalid chain id transaction
    let config2 = Arc::new(quorum_params::ChainConfig { chain_id: Some(U256::from(2u64)), eip150_block: Some(U256::ZERO), eip155_block: Some(U256::from(2u64)), homestead_block: Some(U256::ZERO), ..Default::default() });
    let signer2 = quorum_types::latest_signer(&config2);
    let mut gen = |i: usize, block: &mut BlockGen| {
        if i == 0 {
            let tx = sign(quorum_types::Transaction::new_transaction(block.tx_nonce(&address), Address::default(), U256::ZERO, 21000, U256::ZERO, Vec::new()), &*signer2, &key);
            block.add_tx(tx);
        }
    };
    let (blocks2, _) = generate_chain(Some(config2), blocks.last().unwrap(), &faker(), &db, 4, Some(&mut gen));
    let (_, r) = blockchain.insert_chain(&blocks2);
    let err = r.expect_err("expected an invalid chain id error");
    assert!(err.to_string().contains("invalid chain id for signer"), "unexpected error: {err}");
    blockchain.stop();
}

#[test]
fn test_eip161_account_removal() {
    // Configure and generate a sample block chain
    let db = new_memory_database();
    let (key, address) = key_addr("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291");
    let mut the_addr = [0u8; 20];
    the_addr[0] = 1;
    let the_addr = Address::from(the_addr);
    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, crate::genesis::GenesisAccount { balance: U256::from(1000000000u64), ..Default::default() });
    let cfg = quorum_params::ChainConfig {
        chain_id: Some(U256::from(10u64)),
        homestead_block: Some(U256::ZERO),
        eip155_block: Some(U256::ZERO),
        eip150_block: Some(U256::ZERO),
        eip158_block: Some(U256::from(2u64)),
        ..Default::default()
    };
    let gspec = Genesis { config: Some(cfg.clone()), alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(cfg);
    let blockchain = BlockChain::new(db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let signer = quorum_types::latest_signer(&config);
    let mut gen = |_i: usize, block: &mut BlockGen| {
        let tx = sign(quorum_types::Transaction::new_transaction(block.tx_nonce(&address), the_addr, U256::ZERO, 21000, U256::ZERO, Vec::new()), &*signer, &key);
        block.add_tx(tx);
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &faker(), &db, 3, Some(&mut gen));
    // account must exist pre eip 161
    blockchain.insert_chain(&blocks[..1]).1.unwrap();
    assert!(blockchain.state().unwrap().0.exist(&the_addr), "expected account to exist");

    // account needs to be deleted post eip 161
    blockchain.insert_chain(&blocks[1..2]).1.unwrap();
    assert!(!blockchain.state().unwrap().0.exist(&the_addr), "account should not exist");

    // account mustn't be created post eip 161
    blockchain.insert_chain(&blocks[2..3]).1.unwrap();
    assert!(!blockchain.state().unwrap().0.exist(&the_addr), "account should not exist");
    blockchain.stop();
}

fn coinbase_gen(b: u8) -> impl FnMut(usize, &mut BlockGen) {
    move |_i: usize, g: &mut BlockGen| {
        let mut a = [0u8; 20];
        a[0] = b;
        g.set_coinbase(Address::from(a));
    }
}

/// This is a regression test (i.e. as weird as it is, don't delete it ever), which tests that
/// under weird reorg conditions the blockchain and its internal header-chain return the same
/// latest block/header.
///
/// https://github.com/ethereum/go-ethereum/pull/15941
#[test]
fn test_blockchain_headerchain_reorg_consistency() {
    // Generate a canonical chain to act as the main dataset
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));

    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));
    let mut g1 = coinbase_gen(1);
    let (blocks, _) = generate_chain(cfg.clone(), &genesis, &engine, &db, 64, Some(&mut g1));

    // Generate a bunch of fork blocks, each side forking from the canonical chain
    let mut forks = Vec::new();
    for i in 0..blocks.len() {
        let parent = if i > 0 { blocks[i - 1].clone() } else { genesis.clone() };
        let mut g2 = coinbase_gen(2);
        let (fork, _) = generate_chain(cfg.clone(), &parent, &engine, &db, 1, Some(&mut g2));
        forks.push(fork[0].clone());
    }
    // Import the canonical and fork chain side by side, verifying the current block and current
    // header consistency
    let diskdb = new_memory_database();
    Genesis::default().must_commit(&diskdb);

    let chain = BlockChain::new(diskdb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create tester chain");
    for i in 0..blocks.len() {
        chain.insert_chain(&blocks[i..i + 1]).1.unwrap_or_else(|e| panic!("block {i}: failed to insert into chain: {e}"));
        assert_eq!(chain.current_block().hash(), chain.current_header().hash(), "block {i}: current block/header mismatch");
        chain.insert_chain(&forks[i..i + 1]).1.unwrap_or_else(|e| panic!(" fork {i}: failed to insert into chain: {e}"));
        assert_eq!(chain.current_block().hash(), chain.current_header().hash(), " fork {i}: current block/header mismatch");
    }
    chain.stop();
}

/// Tests that importing small side forks doesn't leave junk in the trie database cache (which
/// would eventually cause memory issues).
#[test]
fn test_trie_fork_gc() {
    // Generate a canonical chain to act as the main dataset
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));

    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));
    let mut g1 = coinbase_gen(1);
    let (blocks, _) = generate_chain(cfg.clone(), &genesis, &engine, &db, 2 * TRIES_IN_MEMORY as usize, Some(&mut g1));

    // Generate a bunch of fork blocks, each side forking from the canonical chain
    let mut forks = Vec::new();
    for i in 0..blocks.len() {
        let parent = if i > 0 { blocks[i - 1].clone() } else { genesis.clone() };
        let mut g2 = coinbase_gen(2);
        let (fork, _) = generate_chain(cfg.clone(), &parent, &engine, &db, 1, Some(&mut g2));
        forks.push(fork[0].clone());
    }
    // Import the canonical and fork chain side by side, forcing the trie cache to cache both
    let diskdb = new_memory_database();
    Genesis::default().must_commit(&diskdb);

    let chain = BlockChain::new(diskdb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create tester chain");
    for i in 0..blocks.len() {
        chain.insert_chain(&blocks[i..i + 1]).1.unwrap_or_else(|e| panic!("block {i}: failed to insert into chain: {e}"));
        chain.insert_chain(&forks[i..i + 1]).1.unwrap_or_else(|e| panic!("fork {i}: failed to insert into chain: {e}"));
    }
    // Dereference all the recent tries and ensure no past trie is left in
    for i in 0..TRIES_IN_MEMORY as usize {
        chain.state_cache.trie_db().dereference(blocks[blocks.len() - 1 - i].root());
        chain.state_cache.trie_db().dereference(forks[blocks.len() - 1 - i].root());
    }
    assert!(chain.state_cache.trie_db().nodes().is_empty(), "stale tries still alive after garbase collection");
    chain.stop();
}

/// Tests that doing large reorgs works even if the state associated with the forking point is not
/// available any more.
#[test]
fn test_large_reorg_trie_gc() {
    // Generate the original common chain segment and the two competing forks
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));
    let tim = TRIES_IN_MEMORY as usize;

    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));

    let mut g1 = coinbase_gen(1);
    let (shared, _) = generate_chain(cfg.clone(), &genesis, &engine, &db, 64, Some(&mut g1));
    let mut g2 = coinbase_gen(2);
    let (original, _) = generate_chain(cfg.clone(), shared.last().unwrap(), &engine, &db, 2 * tim, Some(&mut g2));
    let mut g3 = coinbase_gen(3);
    let (competitor, _) = generate_chain(cfg.clone(), shared.last().unwrap(), &engine, &db, 2 * tim + 1, Some(&mut g3));

    // Import the shared chain and the original canonical one
    let diskdb = new_memory_database();
    Genesis::default().must_commit(&diskdb);

    let chain = BlockChain::new(diskdb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create tester chain");
    chain.insert_chain(&shared).1.expect("failed to insert shared chain");
    chain.insert_chain(&original).1.expect("failed to insert original chain");
    // Ensure that the state associated with the forking point is pruned away
    assert!(chain.state_cache.trie_db().node(&shared.last().unwrap().root()).is_err(), "common-but-old ancestor still cache");
    // Import the competitor chain without exceeding the canonical's TD and ensure we have not
    // processed any of the blocks (protection against malicious blocks)
    chain.insert_chain(&competitor[..competitor.len() - 2]).1.expect("failed to insert competitor chain");
    for (i, block) in competitor[..competitor.len() - 2].iter().enumerate() {
        assert!(chain.state_cache.trie_db().node(&block.root()).is_err(), "competitor {i}: low TD chain became processed");
    }
    // Import the head of the competitor chain, triggering the reorg and ensure we successfully
    // reprocess all the stashed away blocks.
    chain.insert_chain(&competitor[competitor.len() - 2..]).1.expect("failed to finalize competitor chain");
    for (i, block) in competitor[..competitor.len() - tim].iter().enumerate() {
        assert!(chain.state_cache.trie_db().node(&block.root()).is_err(), "competitor {i}: competing chain state missing");
    }
    chain.stop();
}

#[test]
fn test_blockchain_recovery() {
    // Configure and generate a sample block chain
    let gendb = new_memory_database();
    let (_, address) = test_key_address();
    let gspec = gspec_with(address, 1000000000);
    let genesis = Arc::new(gspec.must_commit(&gendb));
    let config = Arc::new(gspec.config.clone().unwrap());
    let height = 1024usize;
    let (blocks, receipts) = generate_chain(Some(config.clone()), &genesis, &faker(), &gendb, height, None);

    // Import the chain as a ancient-first node and ensure all pointers are updated
    let (ancient_db, frdir) = make_freezer_db(&gspec);
    let ancient = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = ancient.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    let (n, r) = ancient.insert_receipt_chain(&blocks, &receipts, (3 * blocks.len() / 4) as u64);
    r.unwrap_or_else(|e| panic!("failed to insert receipt {n}: {e}"));
    rawdb::write_last_pivot_number(&*ancient_db, blocks.last().unwrap().number_u64()); // Force fast sync behavior
    ancient.stop();

    // Destroy head fast block manually
    let mid_block = &blocks[blocks.len() / 2];
    rawdb::write_head_fast_block_hash(&*ancient_db, &mid_block.hash());

    // Reopen broken blockchain again
    let ancient = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();
    assert_eq!(ancient.current_block().number_u64(), 0, "head block mismatch");
    assert_eq!(ancient.current_fast_block().number_u64(), mid_block.number_u64(), "head fast-block mismatch");
    assert_eq!(ancient.current_header().number.as_limbs()[0], mid_block.number_u64(), "head header mismatch");
    ancient.stop();
    let _ = std::fs::remove_dir_all(frdir);
}

#[test]
fn test_incomplete_ancient_receipt_chain_insertion() {
    // Configure and generate a sample block chain
    let gendb = new_memory_database();
    let (_, address) = test_key_address();
    let gspec = gspec_with(address, 1000000000);
    let genesis = Arc::new(gspec.must_commit(&gendb));
    let config = Arc::new(gspec.config.clone().unwrap());
    let height = 1024usize;
    let (blocks, receipts) = generate_chain(Some(config.clone()), &genesis, &faker(), &gendb, height, None);

    // Import the chain as a ancient-first node and ensure all pointers are updated
    let (ancient_db, frdir) = make_freezer_db(&gspec);
    let ancient = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, None, None).unwrap();

    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = ancient.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    // Abort ancient receipt chain insertion deliberately
    let stop_at = blocks[blocks.len() / 2].number_u64();
    ancient.set_terminate_insert(Some(Arc::new(move |_hash: &Hash, number: u64| number == stop_at)));
    let previous_fast_block = ancient.current_fast_block();
    let (n, r) = ancient.insert_receipt_chain(&blocks, &receipts, (3 * blocks.len() / 4) as u64);
    assert!(r.is_err(), "failed to insert receipt {n}");
    assert_eq!(ancient.current_fast_block().number_u64(), previous_fast_block.number_u64(), "failed to rollback ancient data");
    assert_eq!(ancient.db.ancients().ok(), Some(1), "failed to truncate ancient data");
    ancient.set_terminate_insert(None);
    let (n, r) = ancient.insert_receipt_chain(&blocks, &receipts, (3 * blocks.len() / 4) as u64);
    r.unwrap_or_else(|e| panic!("failed to insert receipt {n}: {e}"));
    assert_eq!(ancient.current_fast_block().number_u64(), blocks.last().unwrap().number_u64(), "failed to insert ancient recept chain after rollback");
    ancient.stop();
    let _ = std::fs::remove_dir_all(frdir);
}

/// Tests that importing a very large side fork, which is larger than the canon chain, but where
/// the difficulty per block is kept low: this means that it will not overtake the 'canon' chain
/// until after it's passed canon by about 200 blocks.
///
/// Details at:
///   - https://github.com/ethereum/go-ethereum/issues/18977
///   - https://github.com/ethereum/go-ethereum/pull/18988
#[test]
fn test_low_diff_long_chain() {
    // Generate a canonical chain to act as the main dataset
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));
    let tim = TRIES_IN_MEMORY as usize;
    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));

    // We must use a pretty long chain to ensure that the fork doesn't overtake us until after at
    // least 128 blocks post tip
    let mut g1 = |_i: usize, b: &mut BlockGen| {
        let mut a = [0u8; 20];
        a[0] = 1;
        b.set_coinbase(Address::from(a));
        b.offset_time(-9);
    };
    let (blocks, _) = generate_chain(cfg.clone(), &genesis, &engine, &db, 6 * tim, Some(&mut g1));

    // Import the canonical chain
    let diskdb = new_memory_database();
    Genesis::default().must_commit(&diskdb);

    let chain = BlockChain::new(diskdb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
    // Generate fork chain, starting from an early block
    let parent = blocks[10].clone();
    let mut g2 = coinbase_gen(2);
    let (fork, _) = generate_chain(cfg.clone(), &parent, &engine, &db, 8 * tim, Some(&mut g2));

    // And now import the fork
    let (i, r) = chain.insert_chain(&fork);
    r.unwrap_or_else(|e| panic!("block {i}: failed to insert into chain: {e}"));
    let head = chain.current_block();
    assert_eq!(fork.last().unwrap().hash(), head.hash(), "head wrong");
    // Sanity check that all the canonical numbers are present
    let mut header = chain.current_header();
    let mut number = head.number_u64();
    while number > 0 {
        let hash = chain.get_header_by_number(number).unwrap().hash();
        assert_eq!(hash, header.hash(), "header {number}: canonical hash mismatch");
        header = chain.get_header(&header.parent_hash, number - 1).unwrap();
        number -= 1;
    }
    chain.stop();
}

/// Tests that importing a sidechain (S), where
/// - S is sidechain, containing blocks [Sn...Sm]
/// - C is canon chain, containing blocks [G..Cn..Cm]
/// - A common ancestor is placed at prune-point + blocksBetweenCommonAncestorAndPruneblock
/// - The sidechain S is prepended with numCanonBlocksInSidechain blocks from the canon chain
fn test_side_import(num_canon_blocks_in_sidechain: usize, blocks_between_common_ancestor_and_pruneblock: isize) {
    // Generate a canonical chain to act as the main dataset
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));
    let tim = TRIES_IN_MEMORY as usize;
    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));

    // Generate and import the canonical chain
    let (blocks, _) = generate_chain(cfg.clone(), &genesis, &engine, &db, 2 * tim, None);
    let diskdb = new_memory_database();
    Genesis::default().must_commit(&diskdb);
    let chain = BlockChain::new(diskdb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));

    let last_pruned_index = blocks.len() - tim - 1;
    let last_pruned_block = &blocks[last_pruned_index];
    let first_non_pruned_block = &blocks[blocks.len() - tim];

    // Verify pruning of lastPrunedBlock
    assert!(!chain.has_block_and_state(&last_pruned_block.hash(), last_pruned_block.number_u64()), "Block {} not pruned", last_pruned_block.number_u64());
    // Verify firstNonPrunedBlock is not pruned
    assert!(chain.has_block_and_state(&first_non_pruned_block.hash(), first_non_pruned_block.number_u64()), "Block {} pruned", first_non_pruned_block.number_u64());
    // Generate the sidechain. First block should be a known block, block after should be a
    // pruned block. So canon(pruned), side, side...

    // Generate fork chain, make it longer than canon
    let parent_index = (last_pruned_index as isize + blocks_between_common_ancestor_and_pruneblock) as usize;
    let parent = blocks[parent_index].clone();
    let mut g = coinbase_gen(2);
    let (fork, _) = generate_chain(cfg.clone(), &parent, &engine, &db, 2 * tim, Some(&mut g));
    // Prepend the parent(s)
    let mut sidechain = Vec::new();
    for i in (1..=num_canon_blocks_in_sidechain).rev() {
        sidechain.push(blocks[parent_index + 1 - i].clone());
    }
    sidechain.extend(fork.iter().cloned());
    let (_, r) = chain.insert_chain(&sidechain);
    r.unwrap_or_else(|e| panic!("Got error, {e}"));
    let head = chain.current_block();
    assert_eq!(fork.last().unwrap().hash(), head.hash(), "head wrong");
    chain.stop();
}

/// Tests that importing a sidechain (S), where
/// - S is sidechain, containing blocks [Sn...Sm]
/// - C is canon chain, containing blocks [G..Cn..Cm]
/// - The common ancestor Cc is pruned
/// - The first block in S: Sn, is == Cn
/// That is: the sidechain for import contains some blocks already present in canon chain.
/// So the blocks are [ Cn, Cn+1, Cc, Sn+3 ... Sm]
#[test]
fn test_pruned_import_side() {
    test_side_import(3, 3);
    test_side_import(3, -3);
    test_side_import(10, 0);
    test_side_import(1, 10);
    test_side_import(1, -10);
}

#[test]
fn test_insert_known_headers() {
    test_insert_known_chain_data("headers")
}
#[test]
fn test_insert_known_receipt_chain() {
    test_insert_known_chain_data("receipts")
}
#[test]
fn test_insert_known_blocks() {
    test_insert_known_chain_data("blocks")
}

fn test_insert_known_chain_data(typ: &str) {
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));

    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));

    let mut g = coinbase_gen(1);
    let (blocks, receipts) = generate_chain(cfg.clone(), &genesis, &engine, &db, 32, Some(&mut g));
    // A longer chain but total difficulty is lower.
    let mut g = coinbase_gen(1);
    let (blocks2, receipts2) = generate_chain(cfg.clone(), blocks.last().unwrap(), &engine, &db, 65, Some(&mut g));
    // A shorter chain but total difficulty is higher.
    let mut g = |_i: usize, b: &mut BlockGen| {
        let mut a = [0u8; 20];
        a[0] = 1;
        b.set_coinbase(Address::from(a));
        b.offset_time(-9); // A higher difficulty
    };
    let (blocks3, receipts3) = generate_chain(cfg.clone(), blocks.last().unwrap(), &engine, &db, 64, Some(&mut g));
    // Import the shared chain and the original canonical one
    let gspec = Genesis::default();
    let (chaindb, dir) = make_freezer_db(&gspec);

    let chain = BlockChain::new(chaindb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create tester chain");

    let inserter = |blocks: &[Arc<Block>], receipts: &[Vec<quorum_types::Receipt>]| -> Result<(), Error> {
        let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
        match typ {
            "headers" => chain.insert_header_chain(&headers, 1).1,
            "receipts" => {
                chain.insert_header_chain(&headers, 1).1?;
                chain.insert_receipt_chain(blocks, receipts, 0).1
            }
            _ => chain.insert_chain(blocks).1,
        }
    };
    let asserter = |block: &Arc<Block>| match typ {
        "headers" => assert_eq!(chain.current_header().hash(), block.hash(), "current head header mismatch"),
        "receipts" => assert_eq!(chain.current_fast_block().hash(), block.hash(), "current head fast block mismatch"),
        _ => assert_eq!(chain.current_block().hash(), block.hash(), "current head block mismatch"),
    };
    let cat = |a: &[Arc<Block>], b: &[Arc<Block>]| -> Vec<Arc<Block>> { a.iter().chain(b.iter()).cloned().collect() };
    let catr = |a: &[Vec<quorum_types::Receipt>], b: &[Vec<quorum_types::Receipt>]| -> Vec<Vec<quorum_types::Receipt>> { a.iter().chain(b.iter()).cloned().collect() };

    inserter(&blocks, &receipts).expect("failed to insert chain data");

    // Reimport the chain data again. All the imported chain data are regarded "known" data.
    inserter(&blocks, &receipts).expect("failed to insert chain data");
    asserter(blocks.last().unwrap());

    // Import a long canonical chain with some known data as prefix.
    let rollback = blocks[blocks.len() / 2].number_u64();

    chain.set_head(rollback - 1).unwrap();
    inserter(&cat(&blocks, &blocks2), &catr(&receipts, &receipts2)).expect("failed to insert chain data");
    asserter(blocks2.last().unwrap());

    // Import a heavier shorter but higher total difficulty chain with some known data as prefix.
    inserter(&cat(&blocks, &blocks3), &catr(&receipts, &receipts3)).expect("failed to insert chain data");
    asserter(blocks3.last().unwrap());

    // Import a longer but lower total difficulty chain with some known data as prefix.
    inserter(&cat(&blocks, &blocks2), &catr(&receipts, &receipts2)).expect("failed to insert chain data");
    // The head shouldn't change.
    asserter(blocks3.last().unwrap());

    // Rollback the heavier chain and re-insert the longer chain again
    chain.set_head(rollback - 1).unwrap();
    inserter(&cat(&blocks, &blocks2), &catr(&receipts, &receipts2)).expect("failed to insert chain data");
    asserter(blocks2.last().unwrap());
    chain.stop();
    let _ = std::fs::remove_dir_all(dir);
}

/// getLongAndShortChains returns two chains, A is longer, B is heavier
fn get_long_and_short_chains() -> Result<(Arc<BlockChain>, Vec<Arc<Block>>, Vec<Arc<Block>>), String> {
    // Generate a canonical chain to act as the main dataset
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));
    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));

    // Generate and import the canonical chain, Offset the time, to keep the difficulty low
    let mut g = coinbase_gen(1);
    let (long_chain, _) = generate_chain(cfg.clone(), &genesis, &engine, &db, 80, Some(&mut g));
    let diskdb = new_memory_database();
    Genesis::default().must_commit(&diskdb);

    let chain = BlockChain::new(diskdb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).map_err(|e| format!("failed to create tester chain: {e}"))?;

    // Generate fork chain, make it shorter than canon, with common ancestor pretty early
    let parent_index = 3;
    let parent = long_chain[parent_index].clone();
    let mut g = |_i: usize, b: &mut BlockGen| {
        let mut a = [0u8; 20];
        a[0] = 2;
        b.set_coinbase(Address::from(a));
        b.offset_time(-9);
    };
    let (heavy_chain, _) = generate_chain(cfg.clone(), &parent, &engine, &db, 75, Some(&mut g));
    // Verify that the test is sane
    let (mut longer_td, mut shorter_td) = (U256::ZERO, U256::ZERO);
    for (index, b) in long_chain.iter().enumerate() {
        longer_td += b.difficulty();
        if index <= parent_index {
            shorter_td += b.difficulty();
        }
    }
    for b in &heavy_chain {
        shorter_td += b.difficulty();
    }
    if shorter_td <= longer_td {
        return Err(format!("Test is moot, heavyChain td ({shorter_td}) must be larger than canon td ({longer_td})"));
    }
    let longer_num = long_chain.last().unwrap().number_u64();
    let shorter_num = heavy_chain.last().unwrap().number_u64();
    if shorter_num >= longer_num {
        return Err(format!("Test is moot, heavyChain num ({shorter_num}) must be lower than canon num ({longer_num})"));
    }
    Ok((chain, long_chain, heavy_chain))
}

/// TestReorgToShorterRemovesCanonMapping tests that if we
/// 1. Have a chain [0 ... N .. X]
/// 2. Reorg to shorter but heavier chain [0 ... N ... Y]
/// 3. Then there should be no canon mapping for the block at height X
#[test]
fn test_reorg_to_shorter_removes_canon_mapping() {
    let (chain, canonblocks, sideblocks) = get_long_and_short_chains().unwrap();
    let (n, r) = chain.insert_chain(&canonblocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
    let canon_num = chain.current_block().number_u64();
    chain.insert_chain(&sideblocks).1.unwrap_or_else(|e| panic!("Got error, {e}"));
    let head = chain.current_block();
    assert_eq!(sideblocks.last().unwrap().hash(), head.hash(), "head wrong");
    // We have now inserted a sidechain.
    assert!(chain.get_block_by_number(canon_num).is_none(), "expected block to be gone: {canon_num}");
    assert!(chain.get_header_by_number(canon_num).is_none(), "expected header to be gone: {canon_num}");
    chain.stop();
}

/// TestReorgToShorterRemovesCanonMappingHeaderChain is the same scenario as
/// TestReorgToShorterRemovesCanonMapping, but applied on headerchain imports -- that is, for fast
/// sync
#[test]
fn test_reorg_to_shorter_removes_canon_mapping_header_chain() {
    let (chain, canonblocks, sideblocks) = get_long_and_short_chains().unwrap();
    // Convert into headers
    let canon_headers: Vec<Arc<Header>> = canonblocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = chain.insert_header_chain(&canon_headers, 0);
    r.unwrap_or_else(|e| panic!("header {n}: failed to insert into chain: {e}"));
    let canon_num = chain.current_header().number.as_limbs()[0];
    let side_headers: Vec<Arc<Header>> = sideblocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = chain.insert_header_chain(&side_headers, 0);
    r.unwrap_or_else(|e| panic!("header {n}: failed to insert into chain: {e}"));
    let head = chain.current_header();
    assert_eq!(sideblocks.last().unwrap().hash(), head.hash(), "head wrong");
    // We have now inserted a sidechain.
    assert!(chain.get_block_by_number(canon_num).is_none(), "expected block to be gone: {canon_num}");
    assert!(chain.get_header_by_number(canon_num).is_none(), "expected header to be gone: {canon_num}");
    chain.stop();
}

fn open_freezer_db(dir: &std::path::Path, gspec: &Genesis) -> Arc<dyn Database> {
    let kv: Arc<dyn quorum_ethdb::KeyValueStore> = Arc::new(quorum_ethdb::memorydb::MemoryDb::new());
    let db: Arc<dyn Database> = rawdb::new_database_with_freezer(kv, dir, "", false).expect("failed to create temp freezer db");
    gspec.must_commit(&db);
    db
}

fn tx_index_check(tail: Option<u64>, chain: &Arc<BlockChain>) {
    let stored = rawdb::read_tx_index_tail(&*chain.db);
    match (tail, stored) {
        (None, Some(s)) => panic!("Oldest indexded block mismatch, want nil, have {s}"),
        (Some(t), s) => assert_eq!(s, Some(t), "Oldest indexded block mismatch, want {t}, have {s:?}"),
        _ => {}
    }
    if let Some(tail) = tail {
        for i in tail..=chain.current_block().number_u64() {
            let block = rawdb::read_block(&*chain.db, &rawdb::read_canonical_hash(&*chain.db, i), i).unwrap();
            for tx in block.transactions() {
                assert!(rawdb::read_tx_lookup_entry(&*chain.db, &tx.hash()).is_some(), "Miss transaction indice, number {i} hash {:?}", tx.hash());
            }
        }
        for i in 0..tail {
            let block = rawdb::read_block(&*chain.db, &rawdb::read_canonical_hash(&*chain.db, i), i).unwrap();
            for tx in block.transactions() {
                assert!(rawdb::read_tx_lookup_entry(&*chain.db, &tx.hash()).is_none(), "Transaction indice should be deleted, number {i} hash {:?}", tx.hash());
            }
        }
    }
}

fn one_transfer_per_block(address: Address, key: quorum_crypto::PrivateKey, config: Arc<ChainConfig>) -> impl FnMut(usize, &mut BlockGen) {
    let signer = quorum_types::latest_signer(&config);
    move |_i: usize, block: &mut BlockGen| {
        let tx = sign(quorum_types::Transaction::new_transaction(block.tx_nonce(&address), Address::default(), U256::from(1000u64), quorum_params::TX_GAS, U256::ZERO, Vec::new()), &*signer, &key);
        block.add_tx(tx);
    }
}

fn wait_ms(ms: u64) {
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

#[test]
fn test_transaction_indices() {
    // Configure and generate a sample block chain
    let gendb = new_memory_database();
    let (key, address) = test_key_address();
    let gspec = gspec_with(address, 1000000000);
    let genesis = Arc::new(gspec.must_commit(&gendb));
    let config = Arc::new(gspec.config.clone().unwrap());
    let height = 128usize;
    let mut gen = one_transfer_per_block(address, key, config.clone());
    let (blocks, receipts) = generate_chain(Some(config.clone()), &genesis, &faker(), &gendb, height, Some(&mut gen));
    let (blocks2, _) = generate_chain(Some(config.clone()), blocks.last().unwrap(), &faker(), &gendb, 10, None);

    let (ancient_db, frdir) = make_freezer_db(&gspec);

    // Import all blocks into ancient db
    let chain = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, Some(0), None).expect("failed to create tester chain");
    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = chain.insert_header_chain(&headers, 0);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    let (n, r) = chain.insert_receipt_chain(&blocks, &receipts, 128);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
    chain.stop();
    ancient_db.close().unwrap();

    // Init block chain with external ancients, check all needed indices has been indexed.
    for l in [0u64, 32, 64, 128] {
        let ancient_db = open_freezer_db(std::path::Path::new(&frdir), &gspec);
        let chain = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, Some(l), None).expect("failed to create tester chain");
        wait_ms(50); // Wait for indices initialisation
        let tail = if l != 0 { 128 - l + 1 } else { 0 };
        tx_index_check(Some(tail), &chain);
        chain.stop();
        ancient_db.close().unwrap();
    }

    // Reconstruct a block chain which only reserves HEAD-64 tx indices
    let ancient_db = open_freezer_db(std::path::Path::new(&frdir), &gspec);

    let limit = [0u64, 64 /* drop stale */, 32 /* shorten history */, 64 /* extend history */, 0 /* restore all */];
    let tails = [0u64, 67 /* 130 - 64 + 1 */, 100 /* 131 - 32 + 1 */, 69 /* 132 - 64 + 1 */, 0];
    for (i, l) in limit.iter().enumerate() {
        let chain = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, Some(*l), None).expect("failed to create tester chain");
        let _ = chain.insert_chain(&blocks2[i..i + 1]); // Feed chain a higher block to trigger indices updater.
        wait_ms(50); // Wait for indices initialisation
        tx_index_check(Some(tails[i]), &chain);
        chain.stop();
    }
    let _ = std::fs::remove_dir_all(frdir);
}

#[test]
fn test_skip_stale_tx_indices_in_fast_sync() {
    // Configure and generate a sample block chain
    let gendb = new_memory_database();
    let (key, address) = test_key_address();
    let gspec = gspec_with(address, 1000000000);
    let genesis = Arc::new(gspec.must_commit(&gendb));
    let config = Arc::new(gspec.config.clone().unwrap());
    let mut gen = one_transfer_per_block(address, key, config.clone());
    let (blocks, receipts) = generate_chain(Some(config.clone()), &genesis, &faker(), &gendb, 128, Some(&mut gen));

    let (ancient_db, frdir) = make_freezer_db(&gspec);

    // Import all blocks into ancient db, only HEAD-32 indices are kept.
    let chain = BlockChain::new(ancient_db.clone(), None, config.clone(), faker(), VmConfig::default(), None, Some(32), None).expect("failed to create tester chain");
    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = chain.insert_header_chain(&headers, 0);
    r.unwrap_or_else(|e| panic!("failed to insert header {n}: {e}"));
    // The indices before ancient-N(32) should be ignored. After that all blocks should be indexed.
    let (n, r) = chain.insert_receipt_chain(&blocks, &receipts, 64);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
    tx_index_check(Some(32), &chain);
    chain.stop();
    let _ = std::fs::remove_dir_all(frdir);
}

#[test]
fn test_side_import_pruned_blocks() {
    // Generate a canonical chain to act as the main dataset
    let engine = faker();
    let cfg = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));
    let tim = TRIES_IN_MEMORY as usize;
    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));

    // Generate and import the canonical chain
    let (blocks, _) = generate_chain(cfg.clone(), &genesis, &engine, &db, 2 * tim, None);
    let diskdb = new_memory_database();
    Genesis::default().must_commit(&diskdb);
    let chain = BlockChain::new(diskdb, None, cfg.clone().unwrap(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));

    let last_pruned_index = blocks.len() - tim - 1;
    let last_pruned_block = &blocks[last_pruned_index];

    // Verify pruning of lastPrunedBlock
    assert!(!chain.has_block_and_state(&last_pruned_block.hash(), last_pruned_block.number_u64()), "Block {} not pruned", last_pruned_block.number_u64());
    let first_non_pruned_block = &blocks[blocks.len() - tim];
    // Verify firstNonPrunedBlock is not pruned
    assert!(chain.has_block_and_state(&first_non_pruned_block.hash(), first_non_pruned_block.number_u64()), "Block {} pruned", first_non_pruned_block.number_u64());
    // Now re-import some old blocks
    chain.insert_chain(&blocks[5..8]).1.unwrap_or_else(|e| panic!("Got error, {e}"));
    chain.stop();
}

use quorum_vm::opcodes::OpCode as Op;

fn h(s: &str) -> Hash {
    let b = quorum_common::bytes::hex2bytes(s);
    let mut out = [0u8; 32];
    out[32 - b.len()..].copy_from_slice(&b);
    Hash(out)
}

fn addr_hex(s: &str) -> Address {
    let b = quorum_common::bytes::hex2bytes(s.trim_start_matches("0x"));
    let mut out = [0u8; 20];
    out[20 - b.len()..].copy_from_slice(&b);
    Address::from(out)
}

fn acct(balance: u64, code: Vec<u8>, nonce: u64, storage: std::collections::BTreeMap<Hash, Hash>) -> crate::genesis::GenesisAccount {
    crate::genesis::GenesisAccount { balance: U256::from(balance), code, nonce, storage, ..Default::default() }
}

fn homestead_tx(nonce: u64, to: Address, gas: u64, key: &quorum_crypto::PrivateKey) -> Arc<quorum_types::Transaction> {
    sign(quorum_types::Transaction::new_transaction(nonce, to, U256::ZERO, gas, U256::from(1u64), Vec::new()), &quorum_types::HomesteadSigner, key)
}

/// TestDeleteCreateRevert tests a weird state transition corner case that we hit while changing
/// the internals of statedb. The workflow is that a contract is self destructed, then in a
/// followup transaction (but same block) it's created again and the transaction reverted.
///
/// The original statedb implementation flushed dirty objects to the tries after each
/// transaction, so this works ok. The rework accumulated writes in memory first, but the journal
/// wiped the entire state object on create-revert.
#[test]
fn test_delete_create_revert() {
    let aa = addr_hex("0x000000000000000000000000000000000000aaaa");
    let bb = addr_hex("0x000000000000000000000000000000000000bbbb");
    let engine = faker();
    let db = new_memory_database();
    let (key, address) = test_key_address();
    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, acct(1000000000, vec![], 0, Default::default()));
    // The address 0xAAAAA selfdestructs if called: code needs to just selfdestruct
    alloc.insert(aa, acct(0, vec![Op::PC.0, Op::SELFDESTRUCT.0], 1, Default::default()));
    // The address 0xBBBB send 1 wei to 0xAAAA, then reverts
    alloc.insert(
        bb,
        acct(
            1,
            vec![
                Op::PC.0,   // [0]
                Op::DUP1.0, // [0,0]
                Op::DUP1.0, // [0,0,0]
                Op::DUP1.0, // [0,0,0,0]
                Op::PUSH1.0,
                0x01, // [0,0,0,0,1] (value)
                Op::PUSH2.0,
                0xaa,
                0xaa, // [0,0,0,0,1, 0xaaaa]
                Op::GAS.0,
                Op::CALL.0,
                Op::REVERT.0,
            ],
            0,
            Default::default(),
        ),
    );
    let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() };
    let db: Arc<dyn Database> = db;
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(TEST_CHAIN_CONFIG.clone());

    let mut gen = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(addr_hex("0x01"));
        // One transaction to AAAA
        b.add_tx(homestead_tx(0, aa, 50000, &key));
        // One transaction to BBBB
        b.add_tx(homestead_tx(1, bb, 100000, &key));
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 1, Some(&mut gen));
    // Import the canonical chain
    let diskdb = new_memory_database();
    gspec.must_commit(&diskdb);

    let chain = BlockChain::new(diskdb, None, config, engine, VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
    chain.stop();
}

/// The CREATE2 deployer used by the delete/recreate tests: returns (initcode, bbCode).
fn create2_deployer(init_code: &[u8]) -> Vec<u8> {
    assert!(init_code.len() <= 32, "init code is too long for a pushx, need a more elaborate deployer");
    // Push initcode onto stack
    let mut bb_code = vec![Op::PUSH1.0 + (init_code.len() as u8 - 1)];
    bb_code.extend_from_slice(init_code);
    bb_code.extend_from_slice(&[
        Op::PUSH1.0,
        0x0, // memory start on stack
        Op::MSTORE.0,
        Op::PUSH1.0,
        0x00, // salt
        Op::PUSH1.0,
        init_code.len() as u8, // size
        Op::PUSH1.0,
        (32 - init_code.len()) as u8, // offset
        Op::PUSH1.0,
        0x00, // endowment
        Op::CREATE2.0,
    ]);
    bb_code
}

fn storage2() -> std::collections::BTreeMap<Hash, Hash> {
    let mut s = std::collections::BTreeMap::new();
    s.insert(h("01"), h("01"));
    s.insert(h("02"), h("02"));
    s
}

/// TestDeleteRecreateSlots tests a state-transition that contains both deletion and recreation
/// of contract state.
/// Contract A exists, has slots 1 and 2 set
/// Tx 1: Selfdestruct A
/// Tx 2: Re-create A, set slots 3 and 4
/// Expected outcome is that _all_ slots are cleared from A, due to the selfdestruct, and then
/// the new slots exist
#[test]
fn test_delete_recreate_slots() {
    let engine = faker();
    let db = new_memory_database();
    let (key, address) = test_key_address();
    let bb = addr_hex("0x000000000000000000000000000000000000bbbb");
    let aa_code = vec![Op::PC.0, Op::SELFDESTRUCT.0]; // Code for AA (simple selfdestruct)

    // The bb-code needs to CREATE2 the aa contract. It consists of both initcode and deployment
    // code initcode:
    // 1. Set slots 3=3, 4=4,
    // 2. Return aaCode
    let init_code = vec![
        Op::PUSH1.0, 0x3, // value
        Op::PUSH1.0, 0x3, // location
        Op::SSTORE.0,     // Set slot[3] = 1
        Op::PUSH1.0, 0x4, // value
        Op::PUSH1.0, 0x4, // location
        Op::SSTORE.0, // Set slot[4] = 1
        // Slots are set, now return the code
        Op::PUSH2.0, Op::PC.0, Op::SELFDESTRUCT.0, // Push code on stack
        Op::PUSH1.0, 0x0, // memory start on stack
        Op::MSTORE.0,
        // Code is now in memory.
        Op::PUSH1.0, 0x2, // size
        Op::PUSH1.0, 32 - 2, // offset
        Op::RETURN.0,
    ];
    let bb_code = create2_deployer(&init_code);

    let init_hash = quorum_crypto::keccak256(&init_code);
    let aa = quorum_crypto::create_address2(bb, [0u8; 32], &init_hash.0);

    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, acct(1000000000, vec![], 0, Default::default()));
    // The address 0xAAAAA selfdestructs if called
    alloc.insert(aa, acct(0, aa_code, 1, storage2()));
    // The contract BB recreates AA
    alloc.insert(bb, acct(1, bb_code, 0, Default::default()));
    let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(TEST_CHAIN_CONFIG.clone());

    let mut gen = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(addr_hex("0x01"));
        // One transaction to AA, to kill it
        b.add_tx(homestead_tx(0, aa, 50000, &key));
        // One transaction to BB, to recreate AA
        b.add_tx(homestead_tx(1, bb, 100000, &key));
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 1, Some(&mut gen));
    // Import the canonical chain
    let diskdb = new_memory_database();
    gspec.must_commit(&diskdb);
    let chain = BlockChain::new(diskdb, None, config, engine, VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
    let (statedb, _) = chain.state().unwrap();

    // If all is correct, then slot 1 and 2 are zero
    assert_eq!(statedb.get_state(&aa, &h("01")), Hash::default());
    assert_eq!(statedb.get_state(&aa, &h("02")), Hash::default());
    // Also, 3 and 4 should be set
    assert_eq!(statedb.get_state(&aa, &h("03")), h("03"));
    assert_eq!(statedb.get_state(&aa, &h("04")), h("04"));
    chain.stop();
}

/// TestDeleteRecreateAccount tests a state-transition that contains deletion of a contract with
/// storage, and a recreate of the same contract via a regular value-transfer
/// Expected outcome is that _all_ slots are cleared from A
#[test]
fn test_delete_recreate_account() {
    let engine = faker();
    let db = new_memory_database();
    let (key, address) = test_key_address();
    let aa = addr_hex("0x7217d81b76bdd8707601e959454e3d776aee5f43");
    let aa_code = vec![Op::PC.0, Op::SELFDESTRUCT.0];

    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, acct(1000000000, vec![], 0, Default::default()));
    alloc.insert(aa, acct(0, aa_code, 1, storage2()));
    let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(TEST_CHAIN_CONFIG.clone());

    let mut gen = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(addr_hex("0x01"));
        // One transaction to AA, to kill it
        b.add_tx(homestead_tx(0, aa, 50000, &key));
        // One transaction to AA, to recreate it (but without storage
        b.add_tx(sign(quorum_types::Transaction::new_transaction(1, aa, U256::from(1u64), 100000, U256::from(1u64), Vec::new()), &quorum_types::HomesteadSigner, &key));
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 1, Some(&mut gen));
    // Import the canonical chain
    let diskdb = new_memory_database();
    gspec.must_commit(&diskdb);
    let chain = BlockChain::new(diskdb, None, config, engine, VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
    let (statedb, _) = chain.state().unwrap();

    // If all is correct, then both slots are zero
    assert_eq!(statedb.get_state(&aa, &h("01")), Hash::default());
    assert_eq!(statedb.get_state(&aa, &h("02")), Hash::default());
    chain.stop();
}

/// TestDeleteRecreateSlotsAcrossManyBlocks tests multiple state-transition that contains both
/// deletion and recreation of contract state.
/// Contract A exists, has slots 1 and 2 set
/// Tx 1: Selfdestruct A
/// Tx 2: Re-create A, set slots 3 and 4
/// Expected outcome is that _all_ slots are cleared from A, due to the selfdestruct, and then
/// the new slots exist
#[test]
fn test_delete_recreate_slots_across_many_blocks() {
    let engine = faker();
    let db = new_memory_database();
    let (key, address) = test_key_address();
    let bb = addr_hex("0x000000000000000000000000000000000000bbbb");
    let aa_code = vec![Op::PC.0, Op::SELFDESTRUCT.0];

    // initcode:
    // 1. Set slots 3=blocknum+1, 4=4,
    // 2. Return aaCode
    let init_code = vec![
        Op::PUSH1.0, 0x1, //
        Op::NUMBER.0,     // value = number + 1
        Op::ADD.0,        //
        Op::PUSH1.0, 0x3, // location
        Op::SSTORE.0,     // Set slot[3] = number + 1
        Op::PUSH1.0, 0x4, // value
        Op::PUSH1.0, 0x4, // location
        Op::SSTORE.0, // Set slot[4] = 4
        // Slots are set, now return the code
        Op::PUSH2.0, Op::PC.0, Op::SELFDESTRUCT.0, // Push code on stack
        Op::PUSH1.0, 0x0, // memory start on stack
        Op::MSTORE.0,
        // Code is now in memory.
        Op::PUSH1.0, 0x2, // size
        Op::PUSH1.0, 32 - 2, // offset
        Op::RETURN.0,
    ];
    let bb_code = create2_deployer(&init_code);
    let init_hash = quorum_crypto::keccak256(&init_code);
    let aa = quorum_crypto::create_address2(bb, [0u8; 32], &init_hash.0);

    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, acct(1000000000, vec![], 0, Default::default()));
    alloc.insert(aa, acct(0, aa_code, 1, storage2()));
    alloc.insert(bb, acct(1, bb_code, 0, Default::default()));
    let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(TEST_CHAIN_CONFIG.clone());
    let mut nonce = 0u64;

    #[derive(Clone)]
    struct Expectation {
        exist: bool,
        blocknum: usize,
        values: Option<std::collections::HashMap<usize, usize>>,
    }
    let mut current = Expectation { exist: true, blocknum: 0, values: Some([(1, 1), (2, 2)].into_iter().collect()) };
    let mut expectations: Vec<Expectation> = Vec::new();

    let mut gen = |i: usize, b: &mut BlockGen| {
        let mut exp = Expectation { exist: current.exist, blocknum: i + 1, values: Some(current.values.clone().unwrap_or_default()) };
        b.set_coinbase(addr_hex("0x01"));
        let mut destruct = |exp: &mut Expectation, nonce: &mut u64| {
            let tx = homestead_tx(*nonce, aa, 50000, &key);
            *nonce += 1;
            if exp.exist {
                exp.exist = false;
                exp.values = None;
            }
            tx
        };
        let resurrect = |exp: &mut Expectation, nonce: &mut u64| {
            let tx = homestead_tx(*nonce, bb, 100000, &key);
            *nonce += 1;
            if !exp.exist {
                exp.exist = true;
                exp.values = Some([(3, exp.blocknum + 1), (4, 4)].into_iter().collect());
            }
            tx
        };
        if i % 2 == 0 {
            b.add_tx(destruct(&mut exp, &mut nonce));
        }
        if i % 3 == 0 {
            b.add_tx(resurrect(&mut exp, &mut nonce));
        }
        if i % 5 == 0 {
            b.add_tx(destruct(&mut exp, &mut nonce));
        }
        if i % 7 == 0 {
            b.add_tx(resurrect(&mut exp, &mut nonce));
        }
        expectations.push(exp.clone());
        current = exp;
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 150, Some(&mut gen));
    // Import the canonical chain
    let diskdb = new_memory_database();
    gspec.must_commit(&diskdb);
    let chain = BlockChain::new(diskdb, None, config, engine, VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let as_hash = |num: usize| Hash({
        let mut x = [0u8; 32];
        x[31] = num as u8;
        x
    });
    for (i, block) in blocks.iter().enumerate() {
        let block_num = i + 1;
        let (n, r) = chain.insert_chain(&[block.clone()]);
        r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));
        let (statedb, _) = chain.state().unwrap();
        // If all is correct, then slot 1 and 2 are zero
        assert_eq!(statedb.get_state(&aa, &h("01")), Hash::default(), "block {block_num}");
        assert_eq!(statedb.get_state(&aa, &h("02")), Hash::default(), "block {block_num}");
        let exp = &expectations[i];
        if exp.exist {
            assert!(statedb.exist(&aa), "block {block_num}, expected {aa:?} to exist, it did not");
            for (slot, val) in exp.values.as_ref().unwrap() {
                assert_eq!(statedb.get_state(&aa, &as_hash(*slot)), as_hash(*val), "block {block_num}, slot {slot}");
            }
        } else {
            assert!(!statedb.exist(&aa), "block {block_num}, expected {aa:?} to not exist, it did");
        }
    }
    chain.stop();
}

/// TestInitThenFailCreateContract tests a pretty notorious case that happened on mainnet over
/// blocks 7338108, 7338110 and 7338115.
///   - Block 7338108: address e771789f5cccac282f23bb7add5690e1f6ca467c is initiated with 0.001
///     ether (thus created but no code)
///   - Block 7338110: a CREATE2 is attempted. The CREATE2 would deploy code on the same address
///     e771789f5cccac282f23bb7add5690e1f6ca467c. However, the deployment fails due to OOG during
///     initcode execution
///   - Block 7338115: another tx checks the balance of
///     e771789f5cccac282f23bb7add5690e1f6ca467c, and the snapshotter returned it as zero.
///
/// The problem being that the snapshotter maintains a destructset, and adds items to the
/// destructset in case something is created "onto" an existing item. We need to either roll back
/// the snapDestructs, or not place it into snapDestructs in the first place.
#[test]
fn test_init_then_fail_create_contract() {
    let engine = faker();
    let db = new_memory_database();
    let (key, address) = test_key_address();
    let bb = addr_hex("0x000000000000000000000000000000000000bbbb");

    // initcode:
    // 1. If blocknum < 1, error out (e.g invalid opcode)
    // 2. else, return a snippet of code
    let init_code = vec![
        Op::PUSH1.0, 0x1, // y (2)
        Op::NUMBER.0,     // x (number)
        Op::GT.0,         // x > y?
        Op::PUSH1.0, 0x8,
        Op::JUMPI.0, // jump to label if number > 2
        0xFE,        // illegal opcode
        Op::JUMPDEST.0,
        Op::PUSH1.0, 0x2, // size
        Op::PUSH1.0, 0x0, // offset
        Op::RETURN.0, // return 2 bytes of zero-code
    ];
    let bb_code = create2_deployer(&init_code);
    let init_hash = quorum_crypto::keccak256(&init_code);
    let aa = quorum_crypto::create_address2(bb, [0u8; 32], &init_hash.0);

    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, acct(1000000000, vec![], 0, Default::default()));
    // The address aa has some funds
    alloc.insert(aa, acct(100000, vec![], 0, Default::default()));
    // The contract BB tries to create code onto AA
    alloc.insert(bb, acct(1, bb_code, 0, Default::default()));
    let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(TEST_CHAIN_CONFIG.clone());
    let mut nonce = 0u64;
    let mut gen = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(addr_hex("0x01"));
        // One transaction to BB
        b.add_tx(homestead_tx(nonce, bb, 100000, &key));
        nonce += 1;
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 4, Some(&mut gen));

    // Import the canonical chain
    let diskdb = new_memory_database();
    gspec.must_commit(&diskdb);
    let chain = BlockChain::new(diskdb, None, config, engine, VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (statedb, _) = chain.state().unwrap();
    assert_eq!(statedb.get_balance(&aa), U256::from(100000u64), "Genesis err");
    // First block tries to create, but fails
    {
        let block = &blocks[0];
        chain.insert_chain(&blocks[..1]).1.unwrap_or_else(|e| panic!("block {}: failed to insert into chain: {e}", block.number_u64()));
        let (statedb, _) = chain.state().unwrap();
        assert_eq!(statedb.get_balance(&aa), U256::from(100000u64), "block {}", block.number_u64());
    }
    // Import the rest of the blocks
    for block in &blocks[1..] {
        chain.insert_chain(&[block.clone()]).1.unwrap_or_else(|e| panic!("block {}: failed to insert into chain: {e}", block.number_u64()));
    }
    chain.stop();
}

/// TestEIP2718Transition tests that an EIP-2718 transaction will be accepted after the fork block
/// has passed. This is verified by sending an EIP-2930 access list transaction, which specifies
/// a single slot access, and then checking that the gas usage of a hot SLOAD and a cold SLOAD are
/// calculated correctly.
#[test]
fn test_eip2718_transition() {
    let aa = addr_hex("0x000000000000000000000000000000000000aaaa");
    let engine = faker();
    let db = new_memory_database();
    let (key, address) = test_key_address();
    let mut alloc = crate::genesis::GenesisAlloc::new();
    alloc.insert(address, acct(1000000000, vec![], 0, Default::default()));
    // The address 0xAAAA sloads 0x00 and 0x01
    alloc.insert(aa, acct(0, vec![Op::PC.0, Op::PC.0, Op::SLOAD.0, Op::SLOAD.0], 0, Default::default()));
    let cfg = quorum_params::YOLO_V3_CHAIN_CONFIG.clone();
    let gspec = Genesis { config: Some(cfg.clone()), alloc, ..Default::default() };
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(cfg);

    let signer = quorum_types::latest_signer(&config);
    let mut gen = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(addr_hex("0x01"));

        // One transaction to 0xAAAA
        let tx = quorum_types::sign_new_tx(
            &key,
            &*signer,
            quorum_types::AccessListTx {
                chain_id: config.chain_id.unwrap(),
                nonce: 0,
                to: Some(aa),
                gas: 30000,
                gas_price: U256::from(1u64),
                access_list: quorum_types::AccessList(vec![quorum_types::AccessTuple { address: aa, storage_keys: vec![Hash::default()] }]),
                ..Default::default()
            },
        )
        .unwrap();
        b.add_tx(Arc::new(tx));
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 1, Some(&mut gen));

    // Import the canonical chain
    let diskdb = new_memory_database();
    gspec.must_commit(&diskdb);

    let chain = BlockChain::new(diskdb, None, config, engine, VmConfig::default(), None, None, None).expect("failed to create tester chain");
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));

    let block = chain.get_block_by_number(1).unwrap();

    // Expected gas is intrinsic + 2 * pc + hot load + cold load, since only one load is in the
    // access list
    let expected = quorum_params::TX_GAS + quorum_params::TX_ACCESS_LIST_ADDRESS_GAS + quorum_params::TX_ACCESS_LIST_STORAGE_KEY_GAS + quorum_vm::gas::GAS_QUICK_STEP * 2 + quorum_vm::operations_acl::WARM_STORAGE_READ_COST_EIP2929 + quorum_vm::operations_acl::COLD_SLOAD_COST_EIP2929;
    assert_eq!(block.gas_used(), expected, "incorrect amount of gas spent: expected {expected}, got {}", block.gas_used());
    chain.stop();
}

/// Regression test for KNOWN-ISSUES.md issue 1: a node that only follows the chain by importing
/// blocks from peers (no miner/consensus commit) must have its head persisted, so that after a
/// restart the chain opens on the imported tip instead of rewinding and re-importing the chain.
///
/// The chain is imported through `insert_chain` over a persistent (LevelDB + freezer) database
/// with `CacheConfig::persist_head_state` (what the node sets), the `BlockChain` is dropped (no
/// graceful stop, like a killed pod) and the database is closed, then the database and
/// `BlockChain` are reopened. The persisted head markers read back from disk and the reopened
/// chain's head block/header/fast block must all point at the imported tip.
#[test]
fn test_peer_follow_persists_head_markers() {
    use quorum_ethdb::rawdb::new_level_db_database_with_freezer;
    use quorum_ethdb::Closer;
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);

    let datadir = std::env::temp_dir().join(format!("quorum-core-peer-follow-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&datadir);
    let open = || -> Arc<dyn Database> { new_level_db_database_with_freezer(&datadir, 16, 16, &datadir, "", false).expect("failed to open persistent database") };

    let engine: Arc<dyn Engine> = Ethash::new_full_faker();
    let config = Arc::new(TEST_CHAIN_CONFIG.clone());
    let cache_config = CacheConfig {
        trie_clean_limit: 256,
        trie_dirty_limit: 256,
        trie_time_limit: std::time::Duration::from_secs(5 * 60),
        snapshot_limit: 0, // Disable snapshot
        snapshot_wait: false,
        // Deliberate difference from Go (KNOWN-ISSUES.md issue 1): persist the head state when a
        // canonical block is imported, so a follower restarted without a clean shutdown loads the
        // persisted head instead of rewinding and re-importing the chain.
        persist_head_state: true,
        ..CacheConfig::default()
    };

    // Open a fresh persistent chain and import a canonical block chain via the peer/sync path.
    let db = open();
    let genesis = Arc::new(Genesis::default().must_commit(&db));
    let chain = BlockChain::new(db.clone(), Some(cache_config.clone()), config.clone(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create chain");

    let mut g = |_i: usize, b: &mut BlockGen| b.set_coinbase(Address::from([0x01u8; 20]));
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &new_memory_database(), 16, Some(&mut g));
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert into chain: {e}"));

    let tip = blocks.last().unwrap();
    let tip_hash = tip.hash();
    let tip_number = tip.number_u64();

    // Sanity: the in-memory head is at the tip before the restart.
    assert_eq!(chain.current_block().hash(), tip_hash, "in-memory head block mismatch before restart");
    assert_eq!(chain.current_header().hash(), tip_hash, "in-memory head header mismatch before restart");

    // Simulate a pod restart without a clean shutdown: drop the chain, close the database, reopen.
    drop(chain);
    let _ = db.close();

    // Reopen the database and chain: every persisted head marker and every reopened head must
    // point at the tip; a rewound head makes the node re-import the chain from peers.
    let db2 = open();
    let reopened = BlockChain::new(db2.clone(), Some(cache_config.clone()), config.clone(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to reopen chain");
    assert_eq!(rawdb::read_head_block_hash(&*db2), tip_hash, "persisted head block marker is stale (number {})", rawdb::read_header_number(&*db2, &rawdb::read_head_block_hash(&*db2)).unwrap_or(u64::MAX));
    assert_eq!(rawdb::read_head_header_hash(&*db2), tip_hash, "persisted head header marker is stale");
    assert_eq!(rawdb::read_head_fast_block_hash(&*db2), tip_hash, "persisted head fast block marker is stale");
    assert_eq!(reopened.current_block().hash(), tip_hash, "reopened head block mismatch (number {})", reopened.current_block().number_u64());
    assert_eq!(reopened.current_header().hash(), tip_hash, "reopened head header mismatch (number {})", reopened.current_header().number);
    assert_eq!(reopened.current_fast_block().hash(), tip_hash, "reopened head fast block mismatch (number {})", reopened.current_fast_block().number_u64());
    assert_eq!(reopened.current_block().number_u64(), tip_number, "reopened head block number mismatch");
    assert_eq!(reopened.current_header().number.as_limbs()[0], tip_number, "reopened head header number mismatch");

    reopened.stop();
    let _ = db2.close();
    let _ = std::fs::remove_dir_all(&datadir);
}

/// Regression test for KNOWN-ISSUES.md issue 1 (header phase before block phase): a node that
/// follows the chain in two phases, first importing headers (`insert_header_chain`, which writes
/// the canonical hashes and the head header marker) and then importing the blocks from peers
/// (`insert_chain`), must advance the head fast marker to the imported head as well. Before the
/// fix `write_head_block` only updated the header/fast markers when the canonical hash for the
/// block was not yet known, so the fast head marker stayed at genesis after a header sync.
#[test]
fn test_peer_follow_header_sync_then_blocks_advances_head_markers() {
    let engine: Arc<dyn Engine> = Ethash::new_full_faker();
    let config = Arc::new(TEST_CHAIN_CONFIG.clone());
    let db = new_memory_database();
    let genesis = Arc::new(Genesis::default().must_commit(&db));
    let cache_config = CacheConfig { snapshot_limit: 0, ..CacheConfig::default() };
    let chain = BlockChain::new(db.clone(), Some(cache_config), config.clone(), engine.clone(), VmConfig::default(), None, None, None).expect("failed to create chain");

    let mut g = |_i: usize, b: &mut BlockGen| b.set_coinbase(Address::from([0x01u8; 20]));
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &new_memory_database(), 16, Some(&mut g));
    let tip = blocks.last().unwrap();
    let tip_hash = tip.hash();

    // Header phase: writes canonical hashes (and the head header marker) for the whole chain.
    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
    let (n, r) = chain.insert_header_chain(&headers, 1);
    r.unwrap_or_else(|e| panic!("header {n}: failed to insert header chain: {e}"));
    assert_eq!(chain.current_header().hash(), tip_hash, "head header did not advance during header sync");

    // Block phase: the canonical hashes are already known, the blocks still have to advance the
    // head markers.
    let (n, r) = chain.insert_chain(&blocks);
    r.unwrap_or_else(|e| panic!("block {n}: failed to insert chain: {e}"));

    assert_eq!(rawdb::read_head_block_hash(&*db), tip_hash, "persisted head block marker is stale after header sync then block import");
    assert_eq!(rawdb::read_head_header_hash(&*db), tip_hash, "persisted head header marker is stale after header sync then block import");
    assert_eq!(rawdb::read_head_fast_block_hash(&*db), tip_hash, "persisted head fast block marker is stale after header sync then block import");
    assert_eq!(chain.current_block().hash(), tip_hash, "in-memory head block mismatch after header sync then block import");
    assert_eq!(chain.current_header().hash(), tip_hash, "in-memory head header mismatch after header sync then block import");
    assert_eq!(chain.current_fast_block().hash(), tip_hash, "in-memory head fast block mismatch after header sync then block import");
    assert_eq!(chain.current_fast_block().number_u64(), tip.number_u64(), "in-memory head fast block number mismatch after header sync then block import");

    chain.stop();
}
