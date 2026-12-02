//! The bloom indexer of the node (Go `eth.New`: `NewBloomIndexer` at eth/backend.go:191, `Start` at :280,
//! closed first in `Stop` at :842): a node started on a chain longer than one section plus the 256
//! confirmations (4096 + 256 blocks) stores section 0 (the `iB` + "count" key and the bloom bits), and
//! `eth_getLogs` reads the stored bits (a query over a section whose bits are deleted fails, one above the
//! index still works). `geth import` does not go through `eth.New` in Go (`utils.MakeChain`), so it does not
//! start the indexer.
//!
//! The chain is made with the library (`chain_makers`, the fake ethash of Quorum chains), exported with
//! `BlockChain::export` and imported with the binary.

use quorum_common::{Address, U256};
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::blockchain::BlockChain;
use quorum_core::chain_makers::{generate_chain, BlockGen};
use quorum_core::genesis::Genesis;
use quorum_types::Transaction;
use quorum_vm::Config as VmConfig;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const KEY: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";
/// LOG2 with topic 0 = 0xbeef, topic 1 = the first calldata word, data = that word
const EMITTER: &str = "60003560005260003561beef60206000a200";
const EMIT_BLOCKS: [u64; 8] = [1, 2, 4094, 4095, 4096, 4097, 4500, 4700];
const BLOCKS: usize = 4800;

fn geth() -> &'static str {
    env!("CARGO_BIN_EXE_geth")
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    let o = Command::new(geth()).arg("--datadir").arg(dir).args(args).env("PRIVATE_CONFIG", "ignore").stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success(), "geth {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    o
}

fn rpc(port: u16, method: &str, params: &str) -> serde_json::Value {
    let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
    write!(s, "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let json = out.split("\r\n\r\n").nth(1).unwrap_or("");
    serde_json::from_str(json).unwrap_or_else(|e| panic!("{method}: {e}: {out}"))
}

struct Node {
    child: Child,
    port: u16,
}

impl Node {
    fn start(dir: &Path) -> Node {
        let port = free_port();
        let child = Command::new(geth())
            .arg("--datadir")
            .arg(dir)
            .args(["--http", "--http.addr", "127.0.0.1", "--http.api", "eth,net", "--nodiscover", "--maxpeers", "0", "--port", "0", "--ipcdisable", "--nousb", "--http.port"])
            .arg(port.to_string())
            .env("PRIVATE_CONFIG", "ignore")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.join("node.log")).unwrap())
            .spawn()
            .unwrap();
        let mut n = Node { child, port };
        let t = Instant::now();
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(t.elapsed() < Duration::from_secs(60), "the node did not start");
            assert!(n.child.try_wait().unwrap().is_none(), "the node exited: {}", std::fs::read_to_string(dir.join("node.log")).unwrap_or_default());
            std::thread::sleep(Duration::from_millis(100));
        }
        n
    }

    /// SIGINT, as an operator stops it, and wait for the exit
    fn stop(mut self) {
        let _ = Command::new("kill").args(["-INT", &self.child.id().to_string()]).status();
        let t = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(t.elapsed() < Duration::from_secs(60), "the node did not stop");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn logs(&self, from: u64, to: u64) -> Result<Vec<u64>, String> {
        let p = format!(r#"[{{"fromBlock":"0x{from:x}","toBlock":"0x{to:x}","address":"0x{}"}}]"#, hex::encode([0xe0u8; 20]));
        let r = rpc(self.port, "eth_getLogs", &p);
        match r.get("result").and_then(|v| v.as_array()) {
            Some(a) => Ok(a.iter().map(|l| u64::from_str_radix(l["blockNumber"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap()).collect()),
            None => Err(r["error"]["message"].as_str().unwrap_or("?").to_string()),
        }
    }
}

/// The value of `iB` + "count" of the chain database (the number of stored sections), `None` when absent.
fn stored_sections(dir: &Path) -> Option<u64> {
    let db = quorum_ethdb::rawdb::new_level_db_database(dir.join("geth").join("chaindata"), 16, 16, "", true).unwrap();
    let v = db.get(b"iBcount").ok().filter(|v| !v.is_empty())?;
    let mut b = [0u8; 8];
    b[8 - v.len()..].copy_from_slice(&v);
    Some(u64::from_be_bytes(b))
}

fn genesis_json(addr: &Address, clique: bool) -> String {
    let (cl, extra) = if clique {
        (r#","clique":{"period":5,"epoch":30000}"#, format!(r#","extraData":"0x{}{}{}""#, "00".repeat(32), hex::encode(addr.as_bytes()), "00".repeat(65)))
    } else {
        ("", String::new())
    };
    format!(
        r#"{{"config":{{"chainId":10,"homesteadBlock":0,"eip150Block":0,"eip155Block":0,"eip158Block":0,"byzantiumBlock":0,"constantinopleBlock":0,"petersburgBlock":0,"istanbulBlock":0{cl}}},
"difficulty":"0x1","gasLimit":"0x47b760"{extra},"alloc":{{"{}":{{"balance":"0xe8d4a51000"}},"{}":{{"balance":"0x0","code":"0x{EMITTER}"}}}}}}"#,
        hex::encode(addr.as_bytes()),
        hex::encode([0xe0u8; 20])
    )
}

/// The chain of `BLOCKS` blocks (the emitter is called in `EMIT_BLOCKS`) made with the fake ethash on `db`,
/// which has the genesis of `genesis_json` or gets it.
fn make_chain(genesis_json: &str, db: Arc<dyn quorum_ethdb::Database>) -> Arc<BlockChain> {
    let key = quorum_crypto::hex_to_ecdsa(KEY).unwrap();
    let addr = quorum_crypto::pubkey_to_address(&key.public_key());
    let gspec = Genesis::from_json(genesis_json.as_bytes()).unwrap();
    let genesis = Arc::new(gspec.must_commit(&db));
    let config = Arc::new(gspec.config.clone().unwrap());
    let signer = quorum_types::latest_signer(&config);
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    let emitter = Address::from_slice(&[0xe0; 20]);
    let mut gen = |i: usize, block: &mut BlockGen| {
        let number = i as u64 + 1;
        if EMIT_BLOCKS.contains(&number) {
            let mut data = vec![0u8; 32];
            data[24..].copy_from_slice(&(number % 3).to_be_bytes());
            let tx = Transaction::new_transaction(block.tx_nonce(&addr), emitter, U256::ZERO, 100_000, U256::ZERO, data);
            block.add_tx(Arc::new(quorum_types::sign_tx(&tx, &*signer, &key).unwrap()));
        }
    };
    let (blocks, _) = generate_chain(Some(config.clone()), &genesis, &engine, &db, BLOCKS, Some(&mut gen));
    let chain = BlockChain::new(db, None, config, engine, VmConfig::default(), None, None, None).unwrap();
    chain.insert_chain(&blocks).1.unwrap();
    chain
}

#[test]
fn node_indexes_sections_and_getlogs_reads_them() {
    let dir: PathBuf = std::env::temp_dir().join(format!("bloom-node-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let key = quorum_crypto::hex_to_ecdsa(KEY).unwrap();
    let addr = quorum_crypto::pubkey_to_address(&key.public_key());

    // `geth import` (the chain of a fake-ethash genesis, which the import accepts) does not start the
    // indexer: Go's import goes through `utils.MakeChain`, not `eth.New`
    {
        let gj = genesis_json(&addr, false);
        let chain = make_chain(&gj, quorum_ethdb::rawdb::new_memory_database());
        let rlp = dir.join("chain.rlp");
        chain.export(&mut std::fs::File::create(&rlp).unwrap()).unwrap();
        chain.stop();
        let gfile = dir.join("genesis-plain.json");
        std::fs::write(&gfile, &gj).unwrap();
        let d = dir.join("imported");
        run(&d, &["init", gfile.to_str().unwrap()]);
        run(&d, &["import", rlp.to_str().unwrap()]);
        assert_eq!(stored_sections(&d), None, "`geth import` started the bloom indexer (Go: utils.MakeChain does not)");
    }

    // the node needs a consensus (Go: "Consensus not specified" otherwise): a clique genesis whose chain
    // is written straight into the chain database (a clique node does not check its stored blocks again)
    let gj = genesis_json(&addr, true);
    let gfile = dir.join("genesis.json");
    std::fs::write(&gfile, &gj).unwrap();
    let d = dir.join("node");
    run(&d, &["init", gfile.to_str().unwrap()]);
    {
        let db = quorum_ethdb::rawdb::new_level_db_database(d.join("geth").join("chaindata"), 64, 64, "", false).unwrap();
        let chain = make_chain(&gj, db.clone());
        assert_eq!(chain.current_block().number_u64(), BLOCKS as u64);
        chain.stop();
        db.close().unwrap();
    }
    assert_eq!(stored_sections(&d), None);

    // the node: section 0 gets indexed in the background (4800 blocks, 256 confirmations); the node is
    // stopped and looked at in turn
    let mut sections = None;
    for _ in 0..6 {
        let n = Node::start(&d);
        assert_eq!(n.logs(0, BLOCKS as u64).map(|l| l.len()), Ok(8), "getLogs while the index is being built");
        std::thread::sleep(Duration::from_secs(10));
        n.stop();
        sections = stored_sections(&d);
        if sections == Some(1) {
            break;
        }
    }
    assert_eq!(sections, Some(1), "section 0 was not stored by the running node");

    // with the index: the queries return the logs of the chain
    let n = Node::start(&d);
    for (from, to, want) in [(0, BLOCKS as u64, EMIT_BLOCKS.to_vec()), (4090, 4100, vec![4094, 4095, 4096, 4097]), (4000, 4600, vec![4094, 4095, 4096, 4097, 4500]), (1, 2, vec![1, 2]), (4400, 4800, vec![4500, 4700])] {
        assert_eq!(n.logs(from, to), Ok(want), "getLogs {from}..{to}");
    }
    n.stop();

    // the bits of section 0 deleted: a query inside the index fails, one above it works
    {
        let db = quorum_ethdb::rawdb::new_level_db_database(d.join("geth").join("chaindata"), 16, 16, "", false).unwrap();
        let mut n = 0;
        let mut it = db.new_iterator(b"B", &[]);
        let mut keys = vec![];
        while it.next() {
            // 'B' + bit(2) + section(8) + head(32)
            if it.key().len() == 1 + 2 + 8 + 32 {
                keys.push(it.key().to_vec());
            }
        }
        it.release();
        for k in keys {
            db.delete(&k).unwrap();
            n += 1;
        }
        assert!(n >= 2048, "only {n} bloom bit vectors were stored");
        db.close().unwrap();
    }
    let n = Node::start(&d);
    assert!(n.logs(0, 4000).is_err(), "section 0 was not read from the index");
    assert_eq!(n.logs(4100, 4800), Ok(vec![4500, 4700]));
    n.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
