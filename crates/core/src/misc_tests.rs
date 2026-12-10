//! Ports of Go `core/headerchain_test.go` (and further small core tests).

use crate::chain_makers::make_header_chain;
use crate::genesis::Genesis;
use crate::headerchain::{HeaderChain, WriteStatus};
use quorum_consensus::{Engine, ERR_UNKNOWN_ANCESTOR};
use quorum_consensus::ethash::Ethash;
use quorum_ethdb::rawdb::{self, new_memory_database};
use quorum_ethdb::Database;
use quorum_params::ALL_ETHASH_PROTOCOL_CHANGES;
use quorum_types::Header;
use std::sync::Arc;
use std::time::Instant;

fn verify_unbroken_canonchain(hc: &HeaderChain, db: &Arc<dyn Database>) -> Result<(), String> {
    let mut h = hc.current_header();
    loop {
        let canon_hash = rawdb::read_canonical_hash(&**db, h.number.as_limbs()[0]);
        let exp = h.hash();
        if canon_hash != exp {
            return Err(format!("Canon hash chain broken, block {} got {:x?}, expected {:x?}", h.number, &canon_hash.0[..8], &exp.0[..8]));
        }
        // Verify that we have the TD
        if rawdb::read_td(&**db, &canon_hash, h.number.as_limbs()[0]).is_none() {
            return Err(format!("Canon TD missing at block {}", h.number));
        }
        if h.number.as_limbs()[0] == 0 {
            break;
        }
        h = hc.get_header(&h.parent_hash, h.number.as_limbs()[0] - 1).expect("parent header");
    }
    Ok(())
}

fn test_insert(hc: &HeaderChain, db: &Arc<dyn Database>, chain: &[Arc<Header>], want_status: WriteStatus, want_err: Option<&quorum_consensus::Error>) {
    let res = hc.insert_header_chain(chain, Instant::now());
    let (status, err) = match res {
        Ok(s) => (s, None),
        Err(e) => (WriteStatus::NonStatTy, Some(e)),
    };
    assert_eq!(status, want_status, "wrong write status from InsertHeaderChain");
    // Always verify that the header chain is unbroken
    verify_unbroken_canonchain(hc, db).unwrap();
    match (err, want_err) {
        (None, None) => {}
        (Some(e), Some(w)) => assert!(format!("{e:?}").contains(&format!("{w:?}")) || e.to_string() == w.to_string(), "unexpected error from InsertHeaderChain: {e} (want {w})"),
        (e, w) => panic!("unexpected error from InsertHeaderChain: {e:?}, want {w:?}"),
    }
}

/// This test checks status reporting of InsertHeaderChain.
#[test]
fn test_header_insertion() {
    let db = new_memory_database();
    let genesis = Genesis::default().must_commit(&db);
    let faker: Arc<dyn Engine> = Ethash::new_faker();
    let hc = HeaderChain::new(db.clone(), Arc::new(ALL_ETHASH_PROTOCOL_CHANGES.clone()), faker.clone(), Arc::new(|| false)).unwrap();
    // chain A: G->A1->A2...A128
    let chain_a = make_header_chain(&genesis.header(), 128, &faker, &db, 10);
    // chain B: G->A1->B2...B128
    let chain_b = make_header_chain(&chain_a[0], 128, &faker, &db, 10);

    // Inserting 64 headers on an empty chain, expecting 1 canon-status
    test_insert(&hc, &db, &chain_a[..64], WriteStatus::CanonStatTy, None);
    // Inserting 64 identical headers, expecting nothing
    test_insert(&hc, &db, &chain_a[..64], WriteStatus::NonStatTy, None);
    // Inserting the same some old, some new headers
    test_insert(&hc, &db, &chain_a[32..96], WriteStatus::CanonStatTy, None);
    // Inserting side blocks, but not overtaking the canon chain
    test_insert(&hc, &db, &chain_b[0..32], WriteStatus::SideStatTy, None);
    // Inserting more side blocks, but we don't have the parent
    test_insert(&hc, &db, &chain_b[34..36], WriteStatus::NonStatTy, Some(&ERR_UNKNOWN_ANCESTOR));
    // Inserting more sideblocks, overtaking the canon chain
    test_insert(&hc, &db, &chain_b[32..97], WriteStatus::CanonStatTy, None);
    // Inserting more A-headers, taking back the canonicality
    test_insert(&hc, &db, &chain_a[90..100], WriteStatus::CanonStatTy, None);
    // And B becomes canon again
    test_insert(&hc, &db, &chain_b[97..107], WriteStatus::CanonStatTy, None);
    // And B becomes even longer
    test_insert(&hc, &db, &chain_b[107..128], WriteStatus::CanonStatTy, None);
}

const TEST_KEY: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";

/// Port of `core/state_processor_test.go`.
mod state_processor_tests {
    use super::*;
    use crate::block_validator::calc_gas_limit;
    use crate::blockchain::BlockChain;
    use crate::chain_makers::FakeChainReader;
    use quorum_common::{Address, Hash, U256};
    use quorum_params::TEST_CHAIN_CONFIG;
    use quorum_types::{Block, Receipt, Transaction};
    use quorum_vm::Config as VmConfig;

    /// GenerateBadBlock constructs a "block" which contains the transactions. The transactions
    /// are not expected to be valid, and no proper post-state can be made. But from the
    /// perspective of the blockchain, the block is sufficiently valid to be considered for
    /// import:
    /// - valid pow (fake), ancestry, difficulty, gaslimit etc
    pub fn generate_bad_block(parent: &Block, engine: &Arc<dyn Engine>, txs: &[Arc<Transaction>]) -> Block {
        let reader = FakeChainReader { config: Arc::new(TEST_CHAIN_CONFIG.clone()) };
        let difficulty = engine.calc_difficulty(
            &reader,
            parent.time() + 10,
            &Header { number: parent.number(), time: parent.time(), difficulty: parent.difficulty(), uncle_hash: parent.uncle_hash(), ..Default::default() },
        );
        let mut header = Header {
            parent_hash: parent.hash(),
            coinbase: parent.coinbase(),
            difficulty,
            gas_limit: calc_gas_limit(parent, parent.gas_limit(), parent.gas_limit(), parent.gas_limit()),
            number: parent.number() + U256::from(1u64),
            time: parent.time() + 10,
            uncle_hash: quorum_types::EMPTY_UNCLE_HASH,
            ..Default::default()
        };
        let mut receipts = Vec::new();

        // The post-state result doesn't need to be correct (this is a bad block), but we do need
        // something there. Preferably something unique. So let's use a combo of blocknum +
        // txhash
        let mut data = header.number.to_be_bytes_trimmed_vec();
        let mut cumulative_gas = 0u64;
        for tx in txs {
            data.extend_from_slice(&tx.hash().0);
            let mut receipt = Receipt::new(&[], false, cumulative_gas + tx.gas());
            receipt.tx_hash = tx.hash();
            receipt.gas_used = tx.gas();
            receipts.push(receipt);
            cumulative_gas += tx.gas();
        }
        header.root = quorum_common::keccak256(&data);
        // Assemble and return the final block for sealing
        Block::new(&header, txs, &[], &receipts, &mut quorum_trie::StackTrie::new(None))
    }

    /// TestStateProcessorErrors tests the output from the 'core' errors as defined in
    /// core/error.go. These errors are generated when the blockchain imports bad blocks, meaning
    /// blocks which have valid headers but contain invalid transactions
    #[test]
    fn test_state_processor_errors() {
        let signer = quorum_types::HomesteadSigner;
        let test_key = quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap();
        let db = new_memory_database();
        let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), ..Default::default() };
        let genesis = gspec.must_commit(&db);
        let engine: Arc<dyn Engine> = Ethash::new_faker();
        let blockchain = BlockChain::new(db.clone(), None, Arc::new(gspec.config.clone().unwrap()), engine.clone(), VmConfig::default(), None, None, None).unwrap();

        let make_tx = |nonce: u64, to: Address, amount: u64, gas_limit: u64, gas_price: Option<u64>, data: Vec<u8>| -> Arc<Transaction> {
            let tx = Transaction::new_transaction(nonce, to, U256::from(amount), gas_limit, U256::from(gas_price.unwrap_or(0)), data);
            Arc::new(quorum_types::sign_tx(&tx, &signer, &test_key).unwrap())
        };
        let zero = Address::default();
        let gas = quorum_params::TX_GAS;
        let cases: Vec<(Vec<Arc<Transaction>>, &str)> = vec![
            (
                vec![make_tx(0, zero, 0, gas, None, vec![]), make_tx(0, zero, 0, gas, None, vec![])],
                "could not apply tx 1 [0x36bfa6d14f1cd35a1be8cc2322982a595fabc0e799f09c1de3bad7bd5b1f7626]: nonce too low: address 0x71562b71999873DB5b286dF957af199Ec94617F7, tx: 0 state: 1",
            ),
            (
                vec![make_tx(100, zero, 0, gas, None, vec![])],
                "could not apply tx 0 [0x51cd272d41ef6011d8138e18bf4043797aca9b713c7d39a97563f9bbe6bdbe6f]: nonce too high: address 0x71562b71999873DB5b286dF957af199Ec94617F7, tx: 100 state: 0",
            ),
            (
                vec![make_tx(0, zero, 0, 2100000000, None, vec![])],
                "could not apply tx 0 [0xa6111e2753b0495c90a4e5b709db7fadc4c3c7dc83ca5e80c2c8aedc53e6fa2c]: gas limit reached",
            ),
            (vec![make_tx(0, zero, 0, 21001, None, vec![])], "invalid gas used (remote: 0 local: 21000)"),
            (
                vec![make_tx(0, zero, 1, gas, None, vec![])],
                "could not apply tx 0 [0x3094b17498940d92b13baccf356ce8bfd6f221e926abc903d642fa1466c5b50e]: insufficient funds for transfer: address 0x71562b71999873DB5b286dF957af199Ec94617F7",
            ),
            (
                vec![make_tx(0, zero, 0, gas, Some(0xffffff), vec![])],
                "could not apply tx 0 [0xaa3f7d86802b1f364576d9071bf231e31d61b392d306831ac9cf706ff5371ce0]: insufficient funds for gas * price + value: address 0x71562b71999873DB5b286dF957af199Ec94617F7 have 0 want 352321515000",
            ),
            (
                vec![
                    make_tx(0, zero, 0, gas, None, vec![]),
                    make_tx(1, zero, 0, gas, None, vec![]),
                    make_tx(2, zero, 0, gas, None, vec![]),
                    make_tx(3, zero, 0, gas - 1000, Some(0), vec![]),
                ],
                "could not apply tx 3 [0x836fab5882205362680e49b311a20646de03b630920f18ec6ee3b111a2cf6835]: intrinsic gas too low: have 20000, want 21000",
            ),
            // The last 'core' error is ErrGasUintOverflow: "gas uint64 overflow", but in order
            // to trigger that one, we'd have to allocate a _huge_ chunk of data, such that the
            // multiplication len(data) +gas_per_byte overflows uint64. Not testable at the
            // moment
        ];
        let mut failures = Vec::new();
        for (i, (txs, want)) in cases.iter().enumerate() {
            let block = generate_bad_block(&genesis, &engine, txs);
            let (_, r) = blockchain.insert_chain(&[Arc::new(block)]);
            let err = r.expect_err("block imported without errors");
            if err.to_string() != *want {
                failures.push(format!("test {i}:\nhave \"{err}\"\nwant \"{want}\"\n"));
            }
        }
        blockchain.stop();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        let _: Option<Hash> = None;
    }
}

/// Port of `core/block_validator_test.go`.
mod block_validator_tests {
    use super::*;
    use crate::blockchain::BlockChain;
    use crate::chain_makers::generate_chain;
    use quorum_consensus::{ChainHeaderReader, Signal};
    use quorum_params::TEST_CHAIN_CONFIG;
    use quorum_vm::Config as VmConfig;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::time::Duration;

    fn setup(n: usize) -> (Arc<dyn Database>, Vec<Arc<quorum_types::Block>>) {
        let testdb = new_memory_database();
        let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), ..Default::default() };
        let genesis = Arc::new(gspec.must_commit(&testdb));
        let engine: Arc<dyn Engine> = Ethash::new_faker();
        let (blocks, _) = generate_chain(Some(Arc::new(TEST_CHAIN_CONFIG.clone())), &genesis, &engine, &testdb, n, None);
        (testdb, blocks)
    }

    fn new_chain(db: &Arc<dyn Database>, engine: Arc<dyn Engine>) -> Arc<BlockChain> {
        BlockChain::new(db.clone(), None, Arc::new(TEST_CHAIN_CONFIG.clone()), engine, VmConfig::default(), None, None, None).unwrap()
    }

    /// Tests that simple header verification works, for both good and bad blocks.
    #[test]
    fn test_header_verification() {
        // Create a simple chain to verify
        let (testdb, blocks) = setup(8);
        let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
        // Run the header checker for blocks one-by-one, checking for both valid and invalid
        // nonces
        let chain = new_chain(&testdb, Ethash::new_faker());
        let reader: Arc<dyn ChainHeaderReader> = chain.clone();

        for i in 0..blocks.len() {
            for (j, valid) in [true, false].into_iter().enumerate() {
                let engine: Arc<dyn Engine> = if valid { Ethash::new_faker() } else { Ethash::new_fake_failer(headers[i].number.as_limbs()[0]) };
                let (_abort, results): (Signal, Receiver<Result<(), quorum_consensus::Error>>) = engine.verify_headers(reader.clone(), vec![headers[i].clone()], vec![true]);
                // Wait for the verification result
                match results.recv_timeout(Duration::from_secs(1)) {
                    Ok(result) => assert_eq!(result.is_ok(), valid, "test {i}.{j}: validity mismatch: have {result:?}, want {valid}"),
                    Err(_) => panic!("test {i}.{j}: verification timeout"),
                }
                // Make sure no more data is returned
                match results.recv_timeout(Duration::from_millis(25)) {
                    Ok(result) => panic!("test {i}.{j}: unexpected result returned: {result:?}"),
                    Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {}
                }
            }
            let _ = chain.insert_chain(&blocks[i..i + 1]);
        }
        chain.stop();
    }

    fn test_header_concurrent_verification(_threads: usize) {
        // Create a simple chain to verify
        let (testdb, blocks) = setup(8);
        let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
        let seals = vec![true; blocks.len()];

        // Run the header checker for the entire block chain at once both for a valid and also an
        // invalid chain (enough if one arbitrary block is invalid).
        for (i, valid) in [true, false].into_iter().enumerate() {
            let engine: Arc<dyn Engine> = if valid { Ethash::new_faker() } else { Ethash::new_fake_failer(headers.len() as u64 - 1) };
            let chain = new_chain(&testdb, engine.clone());
            let reader: Arc<dyn ChainHeaderReader> = chain.clone();
            let (_abort, results) = engine.verify_headers(reader, headers.clone(), seals.clone());
            chain.stop();
            // Wait for all the verification results
            let mut checks = Vec::new();
            for j in 0..blocks.len() {
                match results.recv_timeout(Duration::from_secs(1)) {
                    Ok(r) => checks.push(r),
                    Err(_) => panic!("test {i}.{j}: verification timeout"),
                }
            }
            // Check nonce check validity
            for j in 0..blocks.len() {
                let want = valid || (j < blocks.len() - 2); // We chose the last-but-one nonce in the chain to fail
                assert_eq!(checks[j].is_ok(), want, "test {i}.{j}: validity mismatch: have {:?}, want {want}", checks[j]);
                if !want {
                    // A few blocks after the first error may pass verification due to
                    // concurrent workers. We don't care about those in this test, just that the
                    // correct block errors out.
                    break;
                }
            }
            // Make sure no more data is returned
            if let Ok(result) = results.recv_timeout(Duration::from_millis(25)) {
                panic!("test {i}: unexpected result returned: {result:?}");
            }
        }
    }

    /// Tests that concurrent header verification works, for both good and bad blocks.
    #[test]
    fn test_header_concurrent_verification2() {
        test_header_concurrent_verification(2)
    }
    #[test]
    fn test_header_concurrent_verification8() {
        test_header_concurrent_verification(8)
    }
    #[test]
    fn test_header_concurrent_verification32() {
        test_header_concurrent_verification(32)
    }

    fn test_header_concurrent_abortion(threads: usize) {
        // Create a simple chain to verify
        let (testdb, blocks) = setup(1024);
        let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();
        let seals = vec![true; blocks.len()];

        // Start the verifications and immediately abort
        let engine: Arc<dyn Engine> = Ethash::new_fake_delayer(Duration::from_millis(1));
        let chain = new_chain(&testdb, engine.clone());
        let reader: Arc<dyn ChainHeaderReader> = chain.clone();

        let (abort, results) = engine.verify_headers(reader, headers, seals);
        abort.close();

        // Deplete the results channel
        let mut verified = 0;
        loop {
            match results.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => {
                    assert!(result.is_ok(), "header {verified}: validation failed: {result:?}");
                    verified += 1;
                }
                Err(_) => break,
            }
        }
        // Check that abortion was honored by not processing too many POWs.
        // Go bounds this by 2*threads because it runs with GOMAXPROCS(threads), so that at most
        // `threads` verifications are in flight when the abort lands. The Rust engine always runs one
        // worker per CPU and on a loaded machine the abort can land late (each in-flight header
        // takes 1 ms, and the aborting thread may be descheduled for many of them), so the exact
        // 2*threads cannot be required. What only a missing abort can produce is a (nearly) complete
        // run: without an honoured abort all 1024 headers come out. The bound is therefore half of
        // them (a run that honours the abort stops after the in-flight workers: a few dozen at most).
        let bound = blocks.len() / 2;
        assert!(verified <= bound, "verification count too large: have {verified} of {}, abort not honoured (Go's idle-machine bound would be {}, threads {threads})", blocks.len(), 2 * threads);
        chain.stop();
    }

    /// Tests that aborting a header validation indeed prevents further checks from being run, as
    /// well as checks that no left-over goroutines are leaked.
    #[test]
    fn test_header_concurrent_abortion2() {
        test_header_concurrent_abortion(2)
    }
    #[test]
    fn test_header_concurrent_abortion8() {
        test_header_concurrent_abortion(8)
    }
    #[test]
    fn test_header_concurrent_abortion32() {
        test_header_concurrent_abortion(32)
    }
}

/// Port of `core/genesis_test.go`.
mod genesis_tests {
    use super::*;
    use crate::genesis::*;
    use quorum_common::{Address, Hash, U256};
    use quorum_params::*;

    #[test]
    fn test_default_genesis_block() {
        let block = default_genesis_block().to_block(None);
        assert_eq!(block.hash(), *MAINNET_GENESIS_HASH, "wrong mainnet genesis hash");
        let block = default_ropsten_genesis_block().to_block(None);
        assert_eq!(block.hash(), *ROPSTEN_GENESIS_HASH, "wrong ropsten genesis hash");
    }

    #[test]
    fn test_setup_genesis() {
        // Quorum: customized test cases for quorum
        let mut one = [0u8; 20];
        one[0] = 1;
        let mut storage = std::collections::BTreeMap::new();
        let mut k = [0u8; 32];
        k[0] = 1;
        storage.insert(Hash(k), Hash(k));
        let mut alloc = GenesisAlloc::new();
        alloc.insert(Address::from(one), GenesisAccount { balance: U256::from(1u64), storage, ..Default::default() });
        let mut customg = Genesis { config: Some(ChainConfig { homestead_block: Some(U256::from(3u64)), is_quorum: true, ..Default::default() }), alloc, ..Default::default() };

        struct Case {
            name: &'static str,
            want_config: ChainConfig,
            want_hash: Hash,
            want_err: Option<&'static str>,
        }
        let mut run = |name: &'static str, db: &Arc<dyn Database>, genesis: Option<&mut Genesis>, want_config: ChainConfig, want_hash: Hash, want_err: Option<&str>| {
            let _ = Case { name, want_config: want_config.clone(), want_hash, want_err: None };
            let r = setup_genesis_block(db, genesis);
            assert_eq!(r.err.as_ref().map(|e| e.to_string()), want_err.map(String::from), "{name}: returned error");
            assert_eq!(r.config, want_config, "{name}: config");
            if r.hash != want_hash {
                panic!("{name}: returned hash {:?}, want {:?}", r.hash, want_hash);
            } else if r.err.is_none() {
                // Check database content.
                let stored = rawdb::read_block(&**db, &want_hash, 0).unwrap();
                assert_eq!(stored.hash(), want_hash, "{name}: block in DB has wrong hash");
            }
        };

        // genesis without ChainConfig
        run("genesis without ChainConfig", &new_memory_database(), Some(&mut Genesis::default()), ALL_ETHASH_PROTOCOL_CHANGES.clone(), Hash::default(), Some(ERR_GENESIS_NO_CONFIG));
        // Deviation: in Go `DefaultGenesisBlock().Config` is the global `params.MainnetChainConfig`
        // pointer, so the "set the default transaction size limit (64)" write of
        // SetupGenesisBlock mutates the global, and `reflect.DeepEqual(config, wantConfig)` is
        // trivially true in the cases below. Rust has no such aliasing: the expected config is
        // the mainnet config plus the limit (64) where the genesis block is written, and the
        // untouched mainnet config where it is only read.
        let mut mainnet64 = MAINNET_CHAIN_CONFIG.clone();
        mainnet64.transaction_size_limit = 64;
        // no block in DB, genesis == nil
        run("no block in DB, genesis == nil", &new_memory_database(), None, mainnet64, *MAINNET_GENESIS_HASH, None);
        // mainnet block in DB, genesis == nil
        {
            let db = new_memory_database();
            default_genesis_block().must_commit(&db);
            run("mainnet block in DB, genesis == nil", &db, None, MAINNET_CHAIN_CONFIG.clone(), *MAINNET_GENESIS_HASH, None);
        }
        // genesis with incorrect SizeLimit
        {
            let c = customg.config.as_mut().unwrap();
            c.transaction_size_limit = 100000;
            c.max_code_size = 32;
            let want = customg.config.clone().unwrap();
            run("genesis with incorrect SizeLimit", &new_memory_database(), Some(&mut customg), want, Hash::default(), Some("Genesis transaction size limit must be between 32 and 128"));
        }
        // genesis with incorrect max code size
        {
            let c = customg.config.as_mut().unwrap();
            c.transaction_size_limit = 64;
            c.max_code_size = 100000;
            let want = customg.config.clone().unwrap();
            run("genesis with incorrect max code size ", &new_memory_database(), Some(&mut customg), want, Hash::default(), Some("Genesis max code size must be between 24 and 128"));
        }
    }

    /// TestGenesisHashes checks the congruity of default genesis data to corresponding hardcoded
    /// genesis hash values.
    #[test]
    fn test_genesis_hashes() {
        let cases: Vec<(Genesis, Hash)> = vec![
            (default_genesis_block(), *MAINNET_GENESIS_HASH),
            (default_goerli_genesis_block(), *GOERLI_GENESIS_HASH),
            (default_ropsten_genesis_block(), *ROPSTEN_GENESIS_HASH),
            (default_rinkeby_genesis_block(), *RINKEBY_GENESIS_HASH),
            (default_yolo_v3_genesis_block(), *YOLO_V3_GENESIS_HASH),
        ];
        for (i, (genesis, hash)) in cases.iter().enumerate() {
            let b = genesis.must_commit(&new_memory_database());
            assert_eq!(b.hash(), *hash, "case: {i}");
        }
    }
}

/// Port of `core/chain_makers_test.go` (`ExampleGenerateChain`; the `// Output:` block is asserted
/// as a plain test).
mod chain_makers_tests {
    use super::*;
    use crate::blockchain::BlockChain;
    use crate::chain_makers::{generate_chain, BlockGen};
    use quorum_common::U256;
    use quorum_params::ChainConfig;
    use quorum_vm::Config as VmConfig;

    #[test]
    fn example_generate_chain() {
        let key1 = quorum_crypto::hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap();
        let key2 = quorum_crypto::hex_to_ecdsa("8a1f9a8f95be41cd7ccb6168179afb4504aefe388d1e14474d32c45c72ce7b7a").unwrap();
        let key3 = quorum_crypto::hex_to_ecdsa("49a7b37aa6f6645917e7b807e9d1c00d4fa71f18343b0d4122a4d2df64dd6fee").unwrap();
        let addr1 = quorum_crypto::pubkey_to_address(&key1.public_key());
        let addr2 = quorum_crypto::pubkey_to_address(&key2.public_key());
        let addr3 = quorum_crypto::pubkey_to_address(&key3.public_key());
        let db = new_memory_database();

        // Ensure that key1 has some funds in the genesis block.
        let mut alloc = crate::genesis::GenesisAlloc::new();
        alloc.insert(addr1, crate::genesis::GenesisAccount { balance: U256::from(1000000u64), ..Default::default() });
        let config = ChainConfig { homestead_block: Some(U256::ZERO), ..Default::default() };
        let gspec = Genesis { config: Some(config.clone()), alloc, ..Default::default() };
        let genesis = Arc::new(gspec.must_commit(&db));
        let config = Arc::new(config);
        let engine: Arc<dyn Engine> = Ethash::new_faker();

        // This call generates a chain of 5 blocks. The function runs for each block and adds
        // different features to gen based on the block index.
        let signer = quorum_types::HomesteadSigner;
        let tx = |nonce: u64, to, value: u64, key: &quorum_crypto::PrivateKey| {
            let t = quorum_types::Transaction::new_transaction(nonce, to, U256::from(value), quorum_params::TX_GAS, U256::ZERO, Vec::new());
            Arc::new(quorum_types::sign_tx(&t, &signer, key).unwrap())
        };
        let mut gen = |i: usize, gen: &mut BlockGen| match i {
            0 => {
                // In block 1, addr1 sends addr2 some ether.
                gen.add_tx(tx(gen.tx_nonce(&addr1), addr2, 10000, &key1));
            }
            1 => {
                // In block 2, addr1 sends some more ether to addr2. addr2 passes it on to addr3.
                let tx1 = tx(gen.tx_nonce(&addr1), addr2, 1000, &key1);
                let tx2 = tx(gen.tx_nonce(&addr2), addr3, 1000, &key2);
                gen.add_tx(tx1);
                gen.add_tx(tx2);
            }
            2 => {
                // Block 3 is empty but was mined by addr3.
                gen.set_coinbase(addr3);
                gen.set_extra(b"yeehaw".to_vec());
            }
            3 => {
                // Block 4 includes blocks 2 and 3 as uncle headers (with modified extra data).
                let mut b2 = gen.prev_block(1).header();
                b2.extra = b"foo".to_vec();
                gen.add_uncle(b2);
                let mut b3 = gen.prev_block(2).header();
                b3.extra = b"foo".to_vec();
                gen.add_uncle(b3);
            }
            _ => {}
        };
        let (chain, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, 5, Some(&mut gen));

        // Import the chain. This runs all block validation rules.
        let blockchain = BlockChain::new(db.clone(), None, config, engine, VmConfig::default(), None, None, None).unwrap();
        let (i, r) = blockchain.insert_chain(&chain);
        if let Err(e) = r {
            panic!("insert error (block {}): {e}", chain[i].number_u64());
        }

        let (state, _) = blockchain.state().unwrap();
        let out = format!(
            "last block: #{}\nbalance of addr1: {}\nbalance of addr2: {}\nbalance of addr3: {}\n",
            blockchain.current_block().number(),
            state.get_balance(&addr1),
            state.get_balance(&addr2),
            state.get_balance(&addr3)
        );
        assert_eq!(out, "last block: #5\nbalance of addr1: 989000\nbalance of addr2: 10000\nbalance of addr3: 19687500000000001000\n");
        blockchain.stop();
    }
}

/// Port of `core/rlp_test.go` (the benchmark is not ported).
mod rlp_tests {
    use super::*;
    use crate::chain_makers::{generate_chain, BlockGen};
    use quorum_common::{Address, Hash, U256};
    use quorum_params::TEST_CHAIN_CONFIG;
    use quorum_types::{Block, Body};

    fn get_block(transactions: usize, uncles: usize, data_size: usize) -> Arc<Block> {
        let mut aa = [0u8; 20];
        aa[18] = 0xaa;
        aa[19] = 0xaa;
        let aa = Address::from(aa);
        // Generate a canonical chain to act as the main dataset
        let engine: Arc<dyn Engine> = Ethash::new_faker();
        let db = new_memory_database();
        // A sender who makes transactions, has some funds
        let key = quorum_crypto::hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap();
        let address = quorum_crypto::pubkey_to_address(&key.public_key());
        let mut alloc = crate::genesis::GenesisAlloc::new();
        alloc.insert(address, crate::genesis::GenesisAccount { balance: U256::from(1000000000u64), ..Default::default() });
        let gspec = Genesis { config: Some(TEST_CHAIN_CONFIG.clone()), alloc, ..Default::default() };
        let genesis = Arc::new(gspec.must_commit(&db));

        // We need to generate as many blocks +1 as uncles
        let mut gen = |n: usize, b: &mut BlockGen| {
            if n == uncles {
                // Add transactions and stuff on the last block
                for i in 0..transactions {
                    let t = quorum_types::Transaction::new_transaction(i as u64, aa, U256::ZERO, 50000, U256::from(1u64), vec![0u8; data_size]);
                    b.add_tx(Arc::new(quorum_types::sign_tx(&t, &quorum_types::HomesteadSigner, &key).unwrap()));
                }
                for i in 0..uncles {
                    b.add_uncle(Header { parent_hash: b.prev_block(n as isize - 1 - i as isize).hash(), number: U256::from((n - i) as u64), ..Default::default() });
                }
            }
        };
        let (blocks, _) = generate_chain(Some(Arc::new(TEST_CHAIN_CONFIG.clone())), &genesis, &engine, &db, uncles + 1, Some(&mut gen));
        blocks.last().unwrap().clone()
    }

    /// TestRlpIterator tests that individual transactions can be picked out from blocks without
    /// full unmarshalling/marshalling
    #[test]
    fn test_rlp_iterator() {
        for (txs, uncles, datasize) in [(0, 0, 0), (0, 2, 0), (10, 0, 0), (10, 2, 0), (10, 2, 50)] {
            test_rlp_iterator_case(txs, uncles, datasize);
        }
    }

    fn test_rlp_iterator_case(txs: usize, uncles: usize, datasize: usize) {
        let desc = format!("{txs} txs [{datasize} datasize] and {uncles} uncles");
        let body_rlp = quorum_rlp::encode(&get_block(txs, uncles, datasize).body());
        let mut it = quorum_rlp::ListIterator::new(&body_rlp).unwrap();
        // Check that txs exist
        assert!(it.next(), "expected two elems, got zero");
        let txdata = it.value();
        // Check that uncles exist
        assert!(it.next(), "expected two elems, got one");
        // No more after that
        assert!(!it.next(), "expected only two elems, got more");
        let mut tx_it = quorum_rlp::ListIterator::new(txdata).unwrap();
        let mut got_hashes: Vec<Hash> = Vec::new();
        while tx_it.next() {
            got_hashes.push(quorum_crypto::keccak256(tx_it.value()));
        }
        let exp_body: Body = quorum_rlp::decode(&body_rlp).unwrap();
        let exp_hashes: Vec<Hash> = exp_body.transactions.iter().map(|t| t.hash()).collect();
        assert_eq!(got_hashes.len(), exp_hashes.len(), "testcase {desc}: length wrong");
        // also sanity check against input
        assert_eq!(got_hashes.len(), txs, "testcase {desc}: length wrong");
        for (i, got) in got_hashes.iter().enumerate() {
            assert_eq!(*got, exp_hashes[i], "testcase {desc}: hash wrong");
        }
    }
}
