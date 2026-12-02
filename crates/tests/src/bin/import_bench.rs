//! Block-import micro-benchmark, the Rust side of `geth --datadir D import chain.rlp`
//! (cmd/utils.ImportChain): a fresh LevelDB database with the genesis block, the blocks of an RLP
//! file inserted in batches of 2500 with full validation (state execution, receipts, root checks,
//! rawdb writes), then the chain is stopped (state flush). The datadir's real engine verifies the
//! headers and seals of every block, as Go does (`--engine pass` selects the pass-through engine
//! for comparison).
//!
//! usage: import_bench --datadir DIR --genesis FILE --chain FILE [--engine clique|raft]

use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::config::QuorumChainConfig;
use quorum_core::genesis::{setup_genesis_block, Genesis};
use quorum_ethdb::rawdb;
use quorum_rlp::Decodable;
use quorum_tests::passthrough::PassThroughEngine;
use quorum_types::Block;
use quorum_vm::interpreter::Config as VmConfig;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

fn arg(args: &[String], name: &str) -> String {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| panic!("missing {name}"))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let datadir = PathBuf::from(arg(&args, "--datadir"));
    let t0 = Instant::now();
    let chaindata = datadir.join("geth/chaindata");
    std::fs::create_dir_all(&chaindata).unwrap();
    let db: Arc<dyn quorum_ethdb::Database> = rawdb::new_level_db_database_with_freezer(&chaindata, 128, 128, chaindata.join("ancient"), "eth/db/chaindata/", false).expect("open db");
    let mut genesis = Genesis::from_json(&std::fs::read(arg(&args, "--genesis")).unwrap()).expect("genesis");
    let res = setup_genesis_block(&db, Some(&mut genesis));
    assert!(res.err.is_none(), "genesis: {:?}", res.err);
    let engine_kind = args.iter().position(|a| a == "--engine").and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "clique".to_string());
    let engine: Arc<dyn quorum_consensus::Engine> = if engine_kind == "pass" { Arc::new(PassThroughEngine::default()) } else { quorum_tests::engines::real_engine(&engine_kind, &res.config, &db) };
    let chain = BlockChain::new(db.clone(), Some(CacheConfig { trie_clean_no_prefetch: args.iter().any(|a| a == "--no-prefetch"), ..CacheConfig::default() }), Arc::new(res.config.clone()), engine, VmConfig::default(), None, None, Some(QuorumChainConfig::default())).expect("blockchain");

    let data = std::fs::read(arg(&args, "--chain")).unwrap();
    let mut buf: &[u8] = &data;
    let mut blocks: Vec<Arc<Block>> = Vec::new();
    while !buf.is_empty() {
        blocks.push(Arc::new(Block::rlp_decode(&mut buf).expect("block rlp")));
    }
    let t_import = Instant::now();
    let mut imported = 0usize;
    let mut txs = 0usize;
    for chunk in blocks.chunks(2500) {
        let missing: Vec<Arc<Block>> = chunk.iter().filter(|b| !chain.has_block(&b.hash(), b.number_u64())).cloned().collect();
        if missing.is_empty() {
            continue;
        }
        let (idx, r) = chain.insert_chain(&missing);
        if let Err(e) = r {
            panic!("import failed at block {}: {e}", missing[idx].number_u64());
        }
        imported += missing.len();
        txs += missing.iter().map(|b| b.transactions().len()).sum::<usize>();
    }
    chain.stop();
    println!("imported {imported} blocks, {txs} txs; import {:?}, total {:?}, head {} {:?}", t_import.elapsed(), t0.elapsed(), chain.current_block().number_u64(), chain.current_block().hash());
}
