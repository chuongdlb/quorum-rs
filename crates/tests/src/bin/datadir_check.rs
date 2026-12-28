//! Rule 10 checks on the Go data directories of `acceptance/compat`: opens a copy of an
//! archive with the Rust `BlockChain` and compares it with the answers the Go node gave
//! (`expected/<id>.json`), re-executes the chain from genesis, rewinds and re-imports, and
//! writes a Rust database that the Go node is then asked to open.
//!
//! usage: datadir_check --id D2-qbft-full-snap [--archives DIR] [--compat DIR] [--genesis FILE]
//!                      [--work DIR] [--phases A,B,C,D]
//!
//! Engines: phases A-C use the datadir's real engine (clique, istanbul backend, ethash full faker for raft: header and seal verification included); phase D, whose blocks are made here without a sealing key, uses the PassThroughEngine; only block execution,
//! block validation and the chain database are checked.

use quorum_common::{Address, Hash, U256};
use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::config::QuorumChainConfig;
use quorum_core::genesis::{setup_genesis_block, Genesis};
use quorum_ethdb::{rawdb, Database};
use quorum_params::ChainConfig;
use quorum_tests::passthrough::PassThroughEngine;
use quorum_types::Block;
use quorum_vm::interpreter::Config as VmConfig;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;

struct Report {
    pass: usize,
    fail: usize,
}

impl Report {
    fn check(&mut self, ok: bool, what: impl std::fmt::Display) {
        if ok {
            self.pass += 1;
        } else {
            self.fail += 1;
            println!("FAIL {what}");
        }
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn hexs(b: &[u8]) -> String {
    format!("0x{}", hex::encode(b))
}

fn hex_u64(s: &str) -> u64 {
    u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0)
}

const PTM_KEYS: [&str; 2] = ["BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=", "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc="];

/// Starts the mock PTM of the harness on the datadir's store and points `private::P` at it.
/// The mock PTM process; killed and reaped when dropped (also when the check panics).
struct PtmProcess(Child);

impl Drop for PtmProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_ptm(compat: &Path, store: &Path, log: &Path, mps: bool) -> PtmProcess {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut cmd = Command::new("python3");
    cmd.arg(compat.join("mock_ptm.py")).args(["--port", &port.to_string(), "--store"]).arg(store).arg("--log").arg(log);
    if mps {
        let groups = serde_json::json!([
            {"type": "RESIDENT", "name": "PS1", "privacyGroupId": "UFMx", "description": "", "from": "", "members": [PTM_KEYS[0]]},
            {"type": "RESIDENT", "name": "PS2", "privacyGroupId": "UFMy", "description": "", "from": "", "members": [PTM_KEYS[1]]}]);
        cmd.args(["--keys", &PTM_KEYS.join(","), "--groups", &groups.to_string()]);
    } else {
        cmd.args(["--keys", PTM_KEYS[0]]);
    }
    let child = PtmProcess(cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("spawn mock ptm"));
    let url = format!("http://127.0.0.1:{port}");
    let mut up = false;
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            up = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(up, "mock ptm did not start");
    let mut cfg = quorum_common::http::default_config();
    cfg.connection_type = quorum_common::http::HTTP_CONNECTION.into();
    cfg.http_url = url;
    quorum_private::initialise_connection(&cfg, false).expect("connect to mock ptm");
    child
}

/// `real`: the engine of the datadir (header and seal verification on); otherwise the pass-through
/// engine, used only to continue a chain with blocks this tool makes without a sealing key (phase D).
fn open_chain(db: &Arc<dyn Database>, config: ChainConfig, snapshot: bool, engine_kind: &str, real: bool) -> Arc<BlockChain> {
    let engine: Arc<dyn quorum_consensus::Engine> = if real {
        quorum_tests::engines::real_engine(engine_kind, &config, db)
    } else if engine_kind == "raft" {
        Arc::new(PassThroughEngine::with_finalizer(quorum_consensus::ethash::Ethash::new_faker() as Arc<dyn quorum_consensus::Engine>))
    } else {
        quorum_tests::engines::pass_through()
    };
    let mut cache = CacheConfig::default();
    if !snapshot {
        cache.snapshot_limit = 0;
    }
    BlockChain::new(db.clone(), Some(cache), Arc::new(config), engine, VmConfig::default(), None, None, Some(QuorumChainConfig::default()))
        .unwrap_or_else(|e| panic!("open blockchain: {e}"))
}

fn open_db(datadir: &Path, readonly: bool) -> Arc<dyn Database> {
    let chaindata = datadir.join("geth/chaindata");
    let db = rawdb::new_level_db_database_with_freezer(&chaindata, 128, 128, chaindata.join("ancient"), "eth/db/chaindata/", readonly)
        .unwrap_or_else(|e| panic!("open {}: {e}", chaindata.display()));
    db
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let id = arg(&args, "--id").expect("--id");
    let compat = PathBuf::from(arg(&args, "--compat").unwrap_or("/Users/henry/source/quorum-rs/acceptance/compat".into()));
    let archives = PathBuf::from(arg(&args, "--archives").unwrap_or("/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs".into()));
    let work = PathBuf::from(arg(&args, "--work").unwrap_or_else(|| format!("{}/quorum-rs-datadir-check-work", std::env::temp_dir().display())));
    let phases = arg(&args, "--phases").unwrap_or("A,B,C,D".into());
    let spec: Value = serde_json::from_slice(&std::fs::read(compat.join("specs").join(format!("{id}.json"))).unwrap()).unwrap();
    let expected: Value = serde_json::from_slice(&std::fs::read(compat.join("expected").join(format!("{id}.json"))).unwrap()).unwrap();
    let genesis_file = arg(&args, "--genesis").unwrap_or_else(|| {
        format!("/Users/henry/source/quorum-rs-toolchain/scratch/auditor/inputs/gen1/{}", spec["genesis"].as_str().unwrap())
    });

    let engine_kind = spec["engine"].as_str().unwrap_or("").to_string();
    let engine_kind = engine_kind.as_str();
    let uses_ptm = spec["ptm"].as_bool().unwrap_or(false);
    let is_mps = spec["mps"].as_bool().unwrap_or(false);
    let private_contracts: Vec<String> = spec["facts"]["private"]["contracts"].as_array().map(|a| a.iter().map(|c| c.as_str().unwrap().to_lowercase()).collect()).unwrap_or_default();

    // Always work on a copy
    let tag = arg(&args, "--tag").unwrap_or_default();
    let dir = work.join(format!("{id}{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let st = Command::new("tar").arg("xzf").arg(archives.join(format!("{id}.tar.gz"))).arg("-C").arg(&dir).status().unwrap();
    assert!(st.success(), "tar");
    let datadir = dir.join(&id).join("data");
    let mut rep = Report { pass: 0, fail: 0 };
    let mut ptm = if uses_ptm { Some(start_ptm(&compat, &dir.join(&id).join("ptm.json"), &dir.join("ptm.log"), is_mps)) } else { None };
    let ctx = Ctx { private_contracts, mps: is_mps };

    let head_expected = expected["head"].as_u64().unwrap();
    let db = open_db(&datadir, false);
    let res = setup_genesis_block(&db, None);
    if let Some(e) = &res.err {
        panic!("stored genesis: {e:?}");
    }
    let config = res.config.clone();
    println!("{id}: genesis {:?}, stored chain config read ok (istanbul={:?}, qbft={:?})", res.hash, config.istanbul.is_some(), config.qbft.is_some());

    // ---- Phase A: open, read ----
    let mut chain = open_chain(&db, config.clone(), true, engine_kind, true);
    if phases.contains('A') {
        let head = chain.current_block();
        rep.check(head.number_u64() == head_expected, format!("A: head number {} != {}", head.number_u64(), head_expected));
        phase_a(&chain, &expected, &ctx, &mut rep);
    }
    let n = chain.current_block().number_u64();
    let src_blocks: Vec<Arc<Block>> = (1..=n).map(|i| chain.get_block_by_number(i).unwrap_or_else(|| panic!("block {i} missing"))).collect();
    let src_head = chain.current_block().hash();

    // ---- Phase B: re-execute from genesis into a fresh memory database ----
    let mut genesis = Genesis::from_json(&std::fs::read(&genesis_file).unwrap()).expect("genesis json");
    if phases.contains('B') {
        let mem = rawdb::new_memory_database();
        let gres = setup_genesis_block(&mem, Some(&mut genesis.clone()));
        rep.check(gres.err.is_none() && gres.hash == chain.genesis().hash(), "B: genesis json hash equals the datadir genesis");
        let fresh = open_chain(&mem, gres.config.clone(), true, engine_kind, true);
        let t = std::time::Instant::now();
        let mut ok = true;
        for chunk in src_blocks.chunks(32) {
            let (idx, r) = fresh.insert_chain(chunk);
            if let Err(e) = r {
                println!("FAIL B: insert_chain failed at block {}: {e}", chunk[idx].number_u64());
                ok = false;
                break;
            }
        }
        rep.check(ok, "B: all blocks re-executed");
        if ok {
            rep.check(fresh.current_block().hash() == src_head, "B: head hash after re-execution");
            let mut same = true;
            for b in &src_blocks {
                let a = chain.get_receipts_by_hash(&b.hash());
                let c = fresh.get_receipts_by_hash(&b.hash());
                let enc = |r: &Option<Arc<Vec<quorum_types::Receipt>>>| r.as_ref().map(|v| v.iter().map(|x| quorum_rlp::encode(&quorum_types::ReceiptForStorage(x.clone()))).collect::<Vec<_>>());
                if enc(&a) != enc(&c) {
                    same = false;
                    println!("FAIL B: stored receipts of block {} differ", b.number_u64());
                    break;
                }
            }
            rep.check(same, "B: stored receipts equal");
        }
        println!("B: re-executed {} blocks in {:?}", src_blocks.len(), t.elapsed());
        fresh.stop();
    }

    // ---- Phase C: SetHead and re-import (on the datadir copy) ----
    if phases.contains('C') && n >= 2 {
        let target = n / 2;
        let r = chain.set_head(target);
        rep.check(r.is_ok(), format!("C: set_head({target}): {r:?}"));
        rep.check(chain.current_block().number_u64() <= target, "C: head at or below target after set_head");
        let from = chain.current_block().number_u64() as usize;
        let mut ok = true;
        for chunk in src_blocks[from..].chunks(16) {
            let (idx, r) = chain.insert_chain(chunk);
            if let Err(e) = r {
                println!("FAIL C: re-import failed at block {}: {e}", chunk[idx].number_u64());
                ok = false;
                break;
            }
        }
        rep.check(ok && chain.current_block().hash() == src_head, "C: head hash after SetHead and re-import");
        std::fs::write(dir.join("rust_c.json"), serde_json::json!({"head": n, "head_hash": hexs(&src_head.0), "set_head": target}).to_string()).unwrap();
    }
    // ---- Phase D: extend the chain with the Rust code, so that the Go node can reopen it ----
    if phases.contains('D') {
        // the blocks of phase D are made here without a sealing key: continue on a chain with the
        // pass-through engine (phases A-C ran with the real engine and its seal verification)
        chain.stop();
        chain = open_chain(&db, config.clone(), true, engine_kind, false);
        phase_d(&chain, &db, &config, engine_kind, &dir, &mut rep);
    }
    // ---- Phase E: the transaction pool reloads the Go journal (transactions.rlp) ----
    if phases.contains('E') {
        phase_e(&chain, &config, &spec, &datadir, &mut rep);
    }
    chain.stop();
    drop(db);

    // `process::exit` skips destructors: stop the mock PTM first
    drop(ptm.take());
    println!("{id}: {} checks passed, {} failed", rep.pass, rep.fail);
    std::process::exit(if rep.fail == 0 { 0 } else { 1 });
}

struct Ctx {
    private_contracts: Vec<String>,
    mps: bool,
}

fn phase_a(chain: &Arc<BlockChain>, expected: &Value, ctx: &Ctx, rep: &mut Report) {
    for ans in expected["answers"].as_array().unwrap() {
        let call = &ans[0];
        let method = call[0].as_str().unwrap();
        let params = call[1].as_array().unwrap();
        let result = &ans[1]["result"];
        // the PSI the Go answer was given for (MPS nodes name it in the RPC path)
        let psi_name = call[2].as_str().and_then(|p| p.split("PSI=").nth(1)).map(|p| p.to_string()).unwrap_or_else(|| "private".to_string());
        if ans[1].get("result").is_none() {
            // Go answered with an error: a state read at a pruned height must fail here too
            if matches!(method, "eth_getBalance" | "eth_getTransactionCount" | "eth_getCode" | "eth_getStorageAt") {
                let tag = params.last().and_then(|t| t.as_str()).unwrap_or("latest");
                if let Some(b) = if tag == "latest" { Some(chain.current_block()) } else { chain.get_block_by_number(hex_u64(tag)) } {
                    rep.check(chain.state_at(&b.root()).is_err(), format!("A: {method} {params:?}: Go failed, state is available here"));
                }
            }
            continue;
        }
        match method {
            "eth_getBlockByNumber" | "eth_getBlockByHash" => {
                let b = if method == "eth_getBlockByNumber" {
                    chain.get_block_by_number(hex_u64(params[0].as_str().unwrap()))
                } else {
                    let h = Hash::from_slice(&hex::decode(params[0].as_str().unwrap().trim_start_matches("0x")).unwrap());
                    chain.get_block_by_hash(&h)
                };
                let b = match b {
                    Some(b) => b,
                    None => {
                        rep.check(false, format!("A: {method} {params:?}: block missing"));
                        continue;
                    }
                };
                let fields = [
                    ("hash", hexs(&b.hash().0)),
                    ("parentHash", hexs(&b.parent_hash().0)),
                    ("stateRoot", hexs(&b.root().0)),
                    ("receiptsRoot", hexs(&b.receipt_hash().0)),
                    ("transactionsRoot", hexs(&b.tx_hash().0)),
                    ("sha3Uncles", hexs(&b.uncle_hash().0)),
                    ("miner", hexs(&b.coinbase().0)),
                    ("logsBloom", hexs(&b.bloom().0)),
                    ("extraData", hexs(&b.extra())),
                    ("mixHash", hexs(&b.mix_digest().0)),
                    ("number", format!("0x{:x}", b.number_u64())),
                    ("gasUsed", format!("0x{:x}", b.gas_used())),
                    ("gasLimit", format!("0x{:x}", b.gas_limit())),
                    ("timestamp", format!("0x{:x}", b.time())),
                    ("difficulty", format!("0x{:x}", b.difficulty())),
                    ("nonce", format!("0x{:016x}", b.nonce())),
                    ("size", format!("0x{:x}", b.size() as u64)),
                ];
                for (name, have) in fields {
                    let want = result[name].as_str().unwrap_or("");
                    rep.check(want == have, format!("A: {method} {} field {name}: want {want}, have {have}", params[0]));
                }
                let want_txs: Vec<String> = result["transactions"].as_array().map(|a| a.iter().map(|t| if t.is_string() { t.as_str().unwrap().to_string() } else { t["hash"].as_str().unwrap().to_string() }).collect()).unwrap_or_default();
                let have_txs: Vec<String> = b.transactions().iter().map(|t| hexs(&t.hash().0)).collect();
                rep.check(want_txs == have_txs, format!("A: {method} {} transaction hashes", params[0]));
                // total difficulty
                if let Some(td) = result["totalDifficulty"].as_str() {
                    let have = chain.get_td(&b.hash(), b.number_u64()).map(|t| format!("0x{:x}", t)).unwrap_or_default();
                    rep.check(td == have, format!("A: {method} {} totalDifficulty want {td} have {have}", params[0]));
                }
            }
            "eth_getTransactionReceipt" => {
                if result.is_null() {
                    continue;
                }
                let bn = hex_u64(result["blockNumber"].as_str().unwrap());
                let b = chain.get_block_by_number(bn).unwrap();
                let idx = hex_u64(result["transactionIndex"].as_str().unwrap()) as usize;
                let receipts = chain.get_receipts_by_hash(&b.hash()).unwrap_or_default();
                // Go (EthAPIBackend.GetReceipts): an MPS node answers a private transaction with the
                // receipt of the PSI of the request, except for the privacy marker transaction itself
                let by_psi = receipts.get(idx).and_then(|r| r.ps_receipts.as_ref()).and_then(|m| m.get(&quorum_types::PrivateStateIdentifier(psi_name.clone()))).filter(|pr| Some(pr.tx_hash) == receipts.get(idx).map(|r| r.tx_hash));
                let r = match by_psi.or_else(|| receipts.get(idx)) {
                    Some(r) => r,
                    None => {
                        rep.check(false, format!("A: receipt {params:?}: missing"));
                        continue;
                    }
                };
                let ok = result["cumulativeGasUsed"].as_str().unwrap() == format!("0x{:x}", r.cumulative_gas_used)
                    && result["gasUsed"].as_str().unwrap() == format!("0x{:x}", r.gas_used)
                    && result["status"].as_str().map_or(true, |s| s == format!("0x{:x}", r.status))
                    && result["logsBloom"].as_str().unwrap() == hexs(&r.bloom.0)
                    && result["logs"].as_array().unwrap().len() == r.logs.len()
                    && result["transactionHash"].as_str().unwrap() == hexs(&b.transactions()[idx].hash().0);
                rep.check(ok, format!("A: receipt of {}", params[0]));
                if let Some(a) = result["contractAddress"].as_str() {
                    rep.check(a == hexs(&r.contract_address.0), format!("A: contractAddress of {}", params[0]));
                }
            }
            "eth_getBalance" | "eth_getTransactionCount" | "eth_getCode" | "eth_getStorageAt" => {
                let tag_idx = if method == "eth_getStorageAt" { 2 } else { 1 };
                let tag = params.get(tag_idx).and_then(|t| t.as_str()).unwrap_or("latest");
                let b = if tag == "latest" { Some(chain.current_block()) } else { chain.get_block_by_number(hex_u64(tag)) };
                let b = match b {
                    Some(b) => b,
                    None => continue,
                };
                let (state, _) = match chain.state_at(&b.root()) {
                    Ok(s) => s,
                    Err(e) => {
                        rep.check(false, format!("A: {method} {params:?}: state_at: {e}"));
                        continue;
                    }
                };
                let addr = Address::from_slice(&hex::decode(params[0].as_str().unwrap().trim_start_matches("0x")).unwrap());
                let have = match method {
                    "eth_getBalance" => format!("0x{:x}", state.get_balance(&addr)),
                    "eth_getTransactionCount" => format!("0x{:x}", state.get_nonce(&addr)),
                    "eth_getCode" => hexs(&state.get_code(&addr)),
                    _ => {
                        let key = U256::from_str_radix(params[1].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
                        let k = Hash(key.to_be_bytes());
                        hexs(&state.get_state(&addr, &k).0)
                    }
                };
                let want = result.as_str().unwrap_or("");
                let mut ok = want == have;
                let mut via = "public";
                // Go answers reads of private contracts from the private state of the node's PSI
                if !ok && ctx.private_contracts.contains(&params[0].as_str().unwrap().to_lowercase()) {
                    let psi = quorum_types::PrivateStateIdentifier(psi_name.clone());
                    if let Ok((_, private)) = chain.state_at_psi(&b.root(), &psi) {
                        let phave = match method {
                            "eth_getBalance" => format!("0x{:x}", private.get_balance(&addr)),
                            "eth_getTransactionCount" => format!("0x{:x}", private.get_nonce(&addr)),
                            "eth_getCode" => hexs(&private.get_code(&addr)),
                            _ => {
                                let key = U256::from_str_radix(params[1].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
                                hexs(&private.get_state(&addr, &Hash(key.to_be_bytes())).0)
                            }
                        };
                        ok = want == phave;
                        via = "private";
                    }
                }
                let _ = via;
                rep.check(ok, format!("A: {method} {params:?}: want {want}, have {have}"));
            }
            _ => {}
        }
    }
}

/// Extends the chain by 12 blocks (transfers and calls of the counter contract from the first
/// sender of the harness keys), inserts them with the full block validation and writes what the
/// Go node must find in `rust_ext.json`.
fn phase_d(chain: &Arc<BlockChain>, db: &Arc<dyn Database>, config: &ChainConfig, engine_kind: &str, dir: &Path, rep: &mut Report) {
    use quorum_core::chain_makers::generate_chain;
    use quorum_types::{make_signer, sign_tx, Transaction};
    let keys: Value = serde_json::from_slice(&std::fs::read("/Users/henry/source/quorum-rs-toolchain/scratch/auditor/inputs/gen1/keys.json").unwrap()).unwrap();
    let sender = &keys["senders"][0];
    let key = quorum_crypto::hex_to_ecdsa(sender["key"].as_str().unwrap().trim_start_matches("0x")).expect("key");
    let from = Address::from_slice(&hex::decode(sender["address"].as_str().unwrap().trim_start_matches("0x")).unwrap());
    let counter = Address::from_slice(&hex::decode(keys["counter"].as_str().unwrap().trim_start_matches("0x")).unwrap());
    let to2 = Address::from_slice(&hex::decode(keys["senders"][1]["address"].as_str().unwrap().trim_start_matches("0x")).unwrap());
    let engine: Arc<dyn quorum_consensus::Engine> = if engine_kind == "raft" { Arc::new(PassThroughEngine::with_finalizer(quorum_consensus::ethash::Ethash::new_faker() as Arc<dyn quorum_consensus::Engine>)) } else { Arc::new(PassThroughEngine::default()) };
    let head = chain.current_block();
    let (state, _) = chain.state_at(&head.root()).expect("head state");
    let start_nonce = state.get_nonce(&from);
    let start_balance = state.get_balance(&from);
    let cfg = Arc::new(config.clone());
    let gas_price = if config.is_gas_price_enabled(&U256::from(head.number_u64() + 1)) { U256::from(1_000_000_000u64) } else { U256::ZERO };
    let n_blocks = 12usize;
    let mut nonce = start_nonce;
    let mut gen = |i: usize, g: &mut quorum_core::chain_makers::BlockGen| {
        let signer = make_signer(&cfg, &U256::from(head.number_u64() + 1 + i as u64));
        let mut mk = |to: Address, value: u64, data: Vec<u8>, gas: u64| {
            let tx = Transaction::new_transaction(nonce, to, U256::from(value), gas, gas_price, data);
            nonce += 1;
            Arc::new(sign_tx(&tx, &*signer, &key).expect("sign"))
        };
        g.add_tx(mk(to2, 1000 + i as u64, vec![], 21000));
        g.add_tx(mk(counter, 0, vec![], 100_000));
    };
    let (blocks, receipts) = generate_chain(Some(cfg.clone()), &head, &engine, db, n_blocks, Some(&mut gen));
    rep.check(blocks.len() == n_blocks, "D: generated blocks");
    let (idx, r) = chain.insert_chain(&blocks);
    rep.check(r.is_ok(), format!("D: insert_chain of the extension failed at {idx}: {r:?}"));
    rep.check(chain.current_block().hash() == blocks.last().unwrap().hash(), "D: head after the extension");
    let (state, _) = chain.state_at(&chain.current_block().root()).expect("new head state");
    let ext = serde_json::json!({
        "from": hexs(&from.0),
        "start_head": head.number_u64(),
        "head": chain.current_block().number_u64(),
        "head_hash": hexs(&chain.current_block().hash().0),
        "blocks": blocks.iter().map(|b| serde_json::json!({
            "number": b.number_u64(), "hash": hexs(&b.hash().0), "stateRoot": hexs(&b.root().0),
            "txs": b.transactions().iter().map(|t| hexs(&t.hash().0)).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "receipts_gas": receipts.iter().map(|rs| rs.iter().map(|r| r.gas_used).collect::<Vec<_>>()).collect::<Vec<_>>(),
        "receipts_logs": receipts.iter().map(|rs| rs.iter().map(|r| r.logs.len()).collect::<Vec<_>>()).collect::<Vec<_>>(),
        "sender_nonce": state.get_nonce(&from),
        "sender_balance": format!("0x{:x}", state.get_balance(&from)),
        "start_balance": format!("0x{:x}", start_balance),
        "to2_balance": format!("0x{:x}", state.get_balance(&to2)),
        "counter_slot": hexs(&state.get_state(&counter, &Hash({ let mut k = [0u8; 32]; k[12..].copy_from_slice(&from.0); k })).0),
    });
    std::fs::write(dir.join("rust_ext.json"), serde_json::to_vec_pretty(&ext).unwrap()).unwrap();
    println!("D: extended {} -> {} (rust_ext.json written)", head.number_u64(), chain.current_block().number_u64());
}

/// The tx pool of the Rust node loads `geth/transactions.rlp` written by Go: the local transactions
/// must come back pending/queued exactly as Go reported (`txpool_status` of the spec facts), and the
/// rewritten journal must contain them again.
fn phase_e(chain: &Arc<BlockChain>, config: &ChainConfig, spec: &Value, datadir: &Path, rep: &mut Report) {
    use quorum_core::tx_pool::{TxPool, TxPoolConfig};
    let journal = datadir.join("geth/transactions.rlp");
    let before = std::fs::read(&journal).map(|b| b.len()).unwrap_or(0);
    rep.check(before > 0, "E: Go journal present");
    let mut cfg = TxPoolConfig::default();
    cfg.journal = journal.to_string_lossy().to_string();
    let pool = TxPool::new(cfg, Arc::new(config.clone()), chain.clone());
    let (pending, queued) = pool.stats();
    let want_p = u64::from_str_radix(spec["facts"]["txpool_status"]["pending"].as_str().unwrap_or("0x0").trim_start_matches("0x"), 16).unwrap();
    let want_q = u64::from_str_radix(spec["facts"]["txpool_status"]["queued"].as_str().unwrap_or("0x0").trim_start_matches("0x"), 16).unwrap();
    rep.check(pending as u64 == want_p && queued as u64 == want_q, format!("E: pool stats ({pending},{queued}) != Go ({want_p},{want_q})"));
    for h in spec["facts"]["local_txs"].as_array().unwrap() {
        let hash = Hash::from_slice(&hex::decode(h.as_str().unwrap().trim_start_matches("0x")).unwrap());
        rep.check(pool.get(&hash).is_some(), format!("E: journal tx {h} in the pool"));
    }
    pool.stop();
    let after = std::fs::read(&journal).map(|b| b.len()).unwrap_or(0);
    rep.check(after > 0, "E: journal rewritten");
    println!("E: journal {before} bytes -> {after} bytes, pool ({pending} pending, {queued} queued)");
}
