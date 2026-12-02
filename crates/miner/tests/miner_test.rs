//! Port of `miner/miner_test.go`.

use quorum_common::Address;
use quorum_consensus::Engine;
use quorum_core::blockchain::BlockChain;
use quorum_core::genesis::{developer_genesis_block, setup_genesis_block_with_override};
use quorum_core::tx_pool::{TxPool, TxPoolConfig};
use quorum_ethdb::rawdb::new_memory_database;
use quorum_ethdb::Database;
use quorum_miner::{Backend, Config, DownloaderEvent, EngineSet, Miner};
use std::sync::Arc;
use std::time::Duration;

struct MockBackend {
    bc: Arc<BlockChain>,
    tx_pool: Arc<TxPool>,
    db: Arc<dyn Database>,
}

impl Backend for MockBackend {
    fn blockchain(&self) -> Arc<BlockChain> {
        self.bc.clone()
    }
    fn tx_pool(&self) -> Arc<TxPool> {
        self.tx_pool.clone()
    }
    fn chain_db(&self) -> Arc<dyn Database> {
        self.db.clone()
    }
}

fn addr(s: &str) -> Address {
    // common.HexToAddress
    let s = s.trim_start_matches("0x");
    let s = if s.len() % 2 == 1 { format!("0{s}") } else { s.to_string() };
    let b = hex::decode(s).unwrap();
    let mut a = [0u8; 20];
    a[20 - b.len()..].copy_from_slice(&b);
    Address::from_slice(&a)
}

fn create_miner() -> Miner {
    // Create Ethash config
    let config = Config { etherbase: addr("123456789"), ..Config::default() };
    // Create chainConfig
    let chain_db = new_memory_database();
    let mut genesis = developer_genesis_block(15, addr("12345"));
    let res = setup_genesis_block_with_override(&chain_db, Some(&mut genesis), None);
    assert!(res.err.is_none(), "can't create new chain config: {:?}", res.err);
    let chain_config = Arc::new(res.config);
    // Create consensus engine
    let engine: Arc<dyn Engine> = Arc::new(quorum_clique::Clique::new(chain_config.clique.as_ref().unwrap(), chain_db.clone()));
    // Create Ethereum backend
    let bc = BlockChain::new(chain_db.clone(), None, chain_config.clone(), engine.clone(), quorum_vm::Config::default(), None, None, None).expect("can't create new chain");
    // (Go gives the pool a mock chain with a fixed gas limit; the real chain is as good here)
    let pool = TxPool::new(TxPoolConfig { journal: String::new(), ..TxPoolConfig::default() }, chain_config.clone(), bc.clone());
    let backend = MockBackend { bc, tx_pool: pool, db: chain_db };
    // Create Miner
    Miner::new(&backend, config, chain_config, EngineSet::new(engine), None)
}

/// waitForMiningState waits until either the desired mining state was reached or a timeout was
/// reached which fails the test
fn wait_for_mining_state(m: &Miner, mining: bool) {
    let mut state = false;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(10));
        state = m.mining();
        if state == mining {
            return;
        }
    }
    panic!("Mining() == {state}, want {mining}");
}

use DownloaderEvent::{Done, Failed, Start};

#[test]
fn miner() {
    let miner = create_miner();
    miner.start(addr("0x12345"));
    wait_for_mining_state(&miner, true);
    // Start the downloader
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, false);
    // Stop the downloader and wait for the update loop to run
    miner.post_downloader_event(Done);
    wait_for_mining_state(&miner, true);

    // Subsequent downloader events after a successful DoneEvent should not cause the miner to
    // start or stop. This prevents a security vulnerability that would allow entities to
    // present fake high blocks that would stop mining operations by causing a downloader sync
    // until it was discovered they were invalid, whereon mining would resume.
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, true);

    miner.post_downloader_event(Failed);
    wait_for_mining_state(&miner, true);
    miner.close();
}

/// TestMinerDownloaderFirstFails tests that mining is only permitted to run indefinitely once
/// the downloader sees a DoneEvent (success). An initial FailedEvent should allow mining to stop
/// on a subsequent downloader StartEvent.
#[test]
fn miner_downloader_first_fails() {
    let miner = create_miner();
    miner.start(addr("0x12345"));
    wait_for_mining_state(&miner, true);
    // Start the downloader
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, false);

    // Stop the downloader and wait for the update loop to run
    miner.post_downloader_event(Failed);
    wait_for_mining_state(&miner, true);

    // Since the downloader hasn't yet emitted a successful DoneEvent, we expect the miner to
    // stop on next StartEvent.
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, false);

    // Downloader finally succeeds.
    miner.post_downloader_event(Done);
    wait_for_mining_state(&miner, true);

    // Downloader starts again. Since it has achieved a DoneEvent once, we expect miner state to
    // be unchanged.
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, true);

    miner.post_downloader_event(Failed);
    wait_for_mining_state(&miner, true);
    miner.close();
}

#[test]
fn miner_start_stop_after_downloader_events() {
    let miner = create_miner();

    miner.start(addr("0x12345"));
    wait_for_mining_state(&miner, true);
    // Start the downloader
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, false);

    // Downloader finally succeeds.
    miner.post_downloader_event(Done);
    wait_for_mining_state(&miner, true);

    miner.stop();
    wait_for_mining_state(&miner, false);

    miner.start(addr("0x678910"));
    wait_for_mining_state(&miner, true);

    miner.stop();
    wait_for_mining_state(&miner, false);
    miner.close();
}

#[test]
fn start_while_download() {
    let miner = create_miner();
    wait_for_mining_state(&miner, false);
    miner.start(addr("0x12345"));
    wait_for_mining_state(&miner, true);
    // Stop the downloader and wait for the update loop to run
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, false);
    // Starting the miner after the downloader should not work
    miner.start(addr("0x12345"));
    wait_for_mining_state(&miner, false);
    miner.close();
}

#[test]
fn start_stop_miner() {
    let miner = create_miner();
    wait_for_mining_state(&miner, false);
    miner.start(addr("0x12345"));
    wait_for_mining_state(&miner, true);
    miner.stop();
    wait_for_mining_state(&miner, false);
    miner.close();
}

#[test]
fn close_miner() {
    let miner = create_miner();
    wait_for_mining_state(&miner, false);
    miner.start(addr("0x12345"));
    wait_for_mining_state(&miner, true);
    // Terminate the miner and wait for the update loop to run
    miner.close();
    wait_for_mining_state(&miner, false);
}

/// TestMinerSetEtherbase checks that etherbase becomes set even if mining isn't possible at the
/// moment
#[test]
fn miner_set_etherbase() {
    let miner = create_miner();
    // Start with a 'bad' mining address
    miner.start(addr("0xdead"));
    wait_for_mining_state(&miner, true);
    // Start the downloader
    miner.post_downloader_event(Start);
    wait_for_mining_state(&miner, false);
    // Now user tries to configure proper mining address
    miner.start(addr("0x1337"));
    // Stop the downloader and wait for the update loop to run
    miner.post_downloader_event(Done);

    wait_for_mining_state(&miner, true);
    // The miner should now be using the good address
    assert_eq!(miner.coinbase(), addr("0x1337"), "Wrong coinbase");
    miner.close();
}

/// The pending state copies cross threads wrapped in `AssertSend`; record whether the type is
/// `Send` by itself (a compile-time check).
#[test]
fn state_db_copies_are_send() {
    fn assert_send<T: Send>() {}
    assert_send::<quorum_state::StateDb>();
}
