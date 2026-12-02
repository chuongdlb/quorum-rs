//! Audit 2 probe: re-execute a Go-produced chain through the Rust `BlockChain` into a fresh
//! database with the chain's real engine, archive mode (every trie node written, as Go
//! `--gcmode archive`).
//!
//! Usage: audit-replay GENESIS_JSON BLOCKS_RLP OUT_CHAINDATA ENGINE [SNAPSHOT(0|1)] [PTM_URL]
//!   BLOCKS_RLP: Go `geth export` of the chain (blocks 1..head, genesis excluded by Go export
//!   when it starts at 1). ENGINE: clique | istanbul | raft (raft = ethash full faker, as Go).
//! Prints one line per inserted batch and a final `RESULT` line; on the first rejected block
//! prints `FIRST-DIVERGENCE <number> <hash> <error>`.
use quorum_common::Hash;
use quorum_consensus::Engine;
use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::genesis::{setup_genesis_block, Genesis};
use quorum_ethdb::rawdb;
use quorum_ethdb::Database;
use quorum_types::Block;
use std::sync::Arc;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (genesis_path, rlp_path, out, engine_name) = (&a[1], &a[2], &a[3], a[4].as_str());
    let snapshot = a.get(5).map(|s| s == "1").unwrap_or(true);
    if let Some(url) = a.get(6) {
        let mut cfg = quorum_common::http::default_config();
        cfg.connection_type = quorum_common::http::HTTP_CONNECTION.into();
        cfg.http_url = url.clone();
        quorum_private::initialise_connection(&cfg, false).expect("ptm");
        // the privacy marker precompile reaches the PTM through this hook (Go reads private.P);
        // without it every PMT is silently skipped (bin/geth does the same in make_config_node)
        quorum_private::install_vm_fetcher();
    }
    let mut g = Genesis::from_json(&std::fs::read(genesis_path).unwrap()).expect("genesis");
    std::fs::create_dir_all(out).unwrap();
    let anc = format!("{out}/ancient");
    let db: Arc<dyn Database> = rawdb::new_level_db_database_with_freezer(out, 256, 256, &anc, "", false).expect("open");
    let setup = setup_genesis_block(&db, Some(&mut g));
    if let Some(e) = &setup.err {
        println!("RESULT genesis-error {e:?}");
        std::process::exit(2);
    }
    println!("GENESIS {}", hex::encode(setup.hash.as_bytes()));
    let config = Arc::new(setup.config.clone());
    let engine: Arc<dyn Engine> = match engine_name {
        "clique" => Arc::new(quorum_clique::Clique::new(config.clique.as_ref().expect("clique config"), db.clone())),
        "istanbul" => {
            let ic = quorum_istanbul::config::from_chain_config(&config, 0).expect("istanbul config");
            let key = quorum_crypto::generate_key();
            quorum_istanbul::istanbul_backend::IstanbulBackend::new(Arc::new(ic), key, db.clone())
        }
        "raft" => quorum_consensus::ethash::Ethash::new_full_faker(),
        e => panic!("engine {e}"),
    };
    // as Go `geth import --gcmode archive` (cmd/utils MakeChain): no trie GC, preimages recorded
    // in archive mode, tx lookup limit 2350000 (ethconfig default, starts the tx indexer)
    let cache = CacheConfig { trie_dirty_disabled: true, preimages: true, snapshot_limit: if snapshot { 256 } else { 0 }, ..Default::default() };
    let qcc = quorum_core::config::QuorumChainConfig::new(false, false, false, false);
    let bc = BlockChain::new(db.clone(), Some(cache), config.clone(), engine, Default::default(), None, Some(2_350_000), Some(qcc)).expect("blockchain");
    // BLOCKS_RLP may be several files separated by commas, imported in order (as `geth import a b c`)
    let mut total = 0usize;
    let mut done = 0usize;
    let t = Instant::now();
    'files: for path in rlp_path.split(',') {
        let data = std::fs::read(path).unwrap();
        let mut buf: &[u8] = &data;
        let mut blocks: Vec<Arc<Block>> = Vec::new();
        while !buf.is_empty() {
            let b: Block = quorum_rlp::Decodable::rlp_decode(&mut buf).expect("block rlp");
            if b.number_u64() == 0 {
                continue;
            }
            blocks.push(Arc::new(b));
        }
        total += blocks.len();
        for chunk in blocks.chunks(256) {
            let (n, res) = bc.insert_chain(chunk);
            if let Err(e) = res {
                let b = &chunk[n.min(chunk.len() - 1)];
                println!("FIRST-DIVERGENCE {} {} {e}", b.number_u64(), hex::encode(b.hash().as_bytes()));
                done += n;
                break 'files;
            }
            done += n;
        }
        let h = bc.current_block();
        println!("FILE {path} blocks {} head {} {}", blocks.len(), h.number_u64(), hex::encode(h.hash().as_bytes()));
    }
    let blocks_len = total;
    // optional: AUDIT_SETHEAD=n rewinds with BlockChain::set_head after the import (Go: debug_setHead)
    if let Ok(n) = std::env::var("AUDIT_SETHEAD") {
        let n: u64 = n.parse().expect("AUDIT_SETHEAD");
        let r = bc.set_head(n);
        println!("SETHEAD {n} {:?}", r.err());
    }
    let head = bc.current_block();
    println!(
        "RESULT inserted {done} of {} head {} {} root {} in {:.1}s",
        blocks_len,
        head.number_u64(),
        hex::encode(head.hash().as_bytes()),
        hex::encode(head.root().as_bytes()),
        t.elapsed().as_secs_f64()
    );
    bc.stop();
    let _: Hash = rawdb::read_head_block_hash(&*db);
    drop(bc);
}
