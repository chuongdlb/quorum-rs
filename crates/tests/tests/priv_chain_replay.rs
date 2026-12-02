//! R-6 of audit 2: a chain with privacy marker transactions (PMT), imported through the Rust
//! `BlockChain` as the three nodes of the Go network that made it, must give the same private
//! state roots, private blooms, receipts and privacy-metadata roots as Go.
//!
//! The fixture (`tests/data/priv-chain`, see PROVENANCE.txt) is the export of a 60-block QBFT
//! chain of three Go nodes (private deploys and calls with privacy flags 0, 1 and 3 in both
//! directions, then PMT deploys and calls), the multi-node mock PTM store of the run, and the
//! databases of the three live Go nodes. For node i the store is cut to the transactions node i is
//! a party to (as Tessera answers 404 to a non-party) and served by `acceptance/compat/mock_ptm.py`
//! with node i's key, which the Rust Tessera client talks to over HTTP. The Rust database must
//! equal Go's: every key of the Go database must exist in Rust with the same value, including the
//! private root (`P`+root), privacy-metadata root (`PSR2PMDR`+root), private bloom, receipts and
//! trie nodes, and the block hash of every block must be Go's.
//!
//! Rule 11: the fixture is in the repository, so there is no default-skip; the test needs `python3`
//! for the mock PTM and fails without it. The mock PTM is killed when the test ends (also on a
//! panic).
//!
//! Only `set_p` (through `initialise_connection`) is used to configure the PTM: it installs the
//! precompile's fetcher itself (audit 2, H-1); this test never installs the hook separately.
//! `PassThroughEngine` accepts every seal (the QBFT seals are not what is tested here).

use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::config::QuorumChainConfig;
use quorum_core::genesis::{setup_genesis_block, Genesis};
use quorum_ethdb::{rawdb, Database};
use quorum_tests::passthrough::PassThroughEngine;
use quorum_types::Block;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

const PTM_KEYS: [&str; 3] = ["BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=", "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=", "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg="];
const HEAD: u64 = 60;

fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("priv-chain")
}

/// The mock PTM process: killed and reaped when dropped, also on a panic.
struct Ptm(Child);

impl Drop for Ptm {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_ptm(store: &Path, log: &Path, key: &str) -> (Ptm, String) {
    let mock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/compat/mock_ptm.py");
    assert!(mock.is_file(), "mock PTM {} is missing", mock.display());
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let child = Command::new("python3")
        .arg(&mock)
        .args(["--port", &port.to_string(), "--store"])
        .arg(store)
        .arg("--log")
        .arg(log)
        .args(["--keys", key])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn python3 mock_ptm.py (python3 is required)");
    let ptm = Ptm(child);
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return (ptm, format!("http://127.0.0.1:{port}"));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("the mock PTM did not start");
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

fn open_db(chaindata: &Path, readonly: bool) -> Arc<dyn Database> {
    rawdb::new_level_db_database_with_freezer(chaindata, 128, 128, chaindata.join("ancient"), "eth/db/chaindata/", readonly).unwrap_or_else(|e| panic!("open {}: {e}", chaindata.display()))
}

fn dump(db: &Arc<dyn Database>) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut it = db.new_iterator(&[], &[]);
    let mut m = BTreeMap::new();
    while it.next() {
        m.insert(it.key().to_vec(), it.value().to_vec());
    }
    it.error().unwrap();
    it.release();
    m
}

/// Keys a live Go node has that importing blocks does not write: the node-startup markers (`geth`
/// writes the database version, the unclean-shutdown list and the Quorum EIP155 flag when it
/// opens the chain) and the snapshots of the istanbul engine (written by the real engine, which
/// the pass-through engine of this crate is not; the QBFT engine itself is tested in
/// `quorum-istanbul`).
fn written_by_the_go_node_only(key: &[u8]) -> bool {
    key == b"DatabaseVersion" || key == b"unclean-shutdown" || key == b"quorum155active" || key.starts_with(b"istanbul-snapshot")
}

/// A readable class of a chaindata key.
fn class(key: &[u8]) -> String {
    for p in ["PSR2PMDR", "PSR2PSMR", "PBL", "secure-key-"] {
        if key.starts_with(p.as_bytes()) {
            return p.to_string();
        }
    }
    if key.len() == 32 {
        return "trie node (32 byte hash key)".into();
    }
    let c = key[0];
    if c.is_ascii_alphabetic() {
        format!("'{}' (len {})", c as char, key.len())
    } else {
        format!("0x{:02x} (len {})", c, key.len())
    }
}

#[test]
fn pmt_chain_matches_go_as_party_and_non_party() {
    let top = std::env::current_exe().unwrap().parent().unwrap().join(format!("priv-chain-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    std::fs::create_dir_all(&top).unwrap();
    let data = data_dir();

    let mut genesis = Genesis::from_json(&std::fs::read(data.join("genesis.json")).unwrap()).expect("genesis");
    let chain_rlp = std::fs::read(data.join("chain.rlp")).unwrap();
    let mut blocks: Vec<Arc<Block>> = Vec::new();
    let mut buf: &[u8] = &chain_rlp;
    while !buf.is_empty() {
        let b: Block = quorum_rlp::Decodable::rlp_decode(&mut buf).expect("block rlp");
        if b.number_u64() != 0 {
            blocks.push(Arc::new(b));
        }
    }
    assert_eq!(blocks.len() as u64, HEAD, "fixture chain length");
    let store: serde_json::Value = serde_json::from_slice(&std::fs::read(data.join("ptm-store.json")).unwrap()).unwrap();

    for (i, node) in ["go-n0", "go-n1", "go-n2"].iter().enumerate() {
        let dir = top.join(node);
        // the store cut to the transactions this node is a party to
        let key = PTM_KEYS[i];
        let mut cut = serde_json::json!({"counter": store["counter"], "tx": {}});
        let mut parties = 0;
        for (k, t) in store["tx"].as_object().unwrap() {
            if t["participants"].as_array().unwrap().iter().any(|p| p == key) {
                let mut t = t.clone();
                t["managedParties"] = serde_json::json!([key]);
                cut["tx"][k] = t;
                parties += 1;
            }
        }
        // n2 is a party to none: the PMTs and private transactions are skipped on it
        assert_eq!(parties == 0, i == 2, "party count of node {i}: {parties}");
        let store_path = dir.join("ptm-store.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&store_path, cut.to_string()).unwrap();
        let (_ptm, url) = start_ptm(&store_path, &dir.join("ptm.log"), key);
        let mut cfg = quorum_common::http::default_config();
        cfg.connection_type = quorum_common::http::HTTP_CONNECTION.into();
        cfg.http_url = url;
        quorum_private::initialise_connection(&cfg, false).expect("connect to the mock PTM");

        // import as this node (archive mode, as Go `geth import --gcmode archive`)
        let chaindata = dir.join("rust").join("chaindata");
        std::fs::create_dir_all(&chaindata).unwrap();
        let db = open_db(&chaindata, false);
        let setup = setup_genesis_block(&db, Some(&mut genesis));
        assert!(setup.err.is_none(), "{:?}", setup.err);
        let config = Arc::new(setup.config.clone());
        let cache = CacheConfig { trie_dirty_disabled: true, preimages: true, snapshot_limit: 256, ..Default::default() };
        let bc = BlockChain::new(db.clone(), Some(cache), config, Arc::new(PassThroughEngine::default()), Default::default(), None, Some(2_350_000), Some(QuorumChainConfig::new(false, false, false, false))).expect("blockchain");
        for chunk in blocks.chunks(16) {
            let (n, res) = bc.insert_chain(chunk);
            assert!(res.is_ok(), "node {i}: block {} rejected: {res:?}", chunk[n.min(chunk.len() - 1)].number_u64());
        }
        assert_eq!(bc.current_block().number_u64(), HEAD);
        assert_eq!(bc.current_block().hash(), blocks[HEAD as usize - 1].hash());
        bc.stop();
        drop(bc);

        // Go's database of the node
        let go_chaindata = dir.join("go");
        copy_tree(&data.join(node), &go_chaindata);
        let go_db = open_db(&go_chaindata, true);

        // block by block: the roots Go computed
        let mut private_roots = std::collections::BTreeSet::new();
        for b in &blocks {
            let (h, n, root) = (b.hash(), b.number_u64(), b.root());
            assert_eq!(rawdb::read_canonical_hash(&*go_db, n), h, "Go's canonical hash {n}");
            assert_eq!(rawdb::read_canonical_hash(&*db, n), h, "node {i}: canonical hash {n}");
            let (go_p, rs_p) = (rawdb::get_private_state_root(&*go_db, &root), rawdb::get_private_state_root(&*db, &root));
            assert_eq!(rs_p, go_p, "node {i}: private state root of block {n}");
            private_roots.insert(go_p);
            assert_eq!(rawdb::get_account_extra_data_root(&*db, &root), rawdb::get_account_extra_data_root(&*go_db, &root), "node {i}: privacy metadata root of block {n}");
            assert_eq!(rawdb::get_private_block_bloom(&*db, n), rawdb::get_private_block_bloom(&*go_db, n), "node {i}: private bloom of block {n}");
            assert_eq!(rawdb::read_receipts_rlp(&*db, &h, n), rawdb::read_receipts_rlp(&*go_db, &h, n), "node {i}: receipts of block {n}");
        }
        // the private state moved (a chain that never changes it would pass trivially): the parties
        // see many private roots, the non-party only the empty-state ones
        if i < 2 {
            assert!(private_roots.len() > 15, "node {i}: only {} different private roots", private_roots.len());
        }

        // and every key Go has, with the same value (except the keys of a running Go node), and no
        // key that Go does not have
        let (go, rs) = (dump(&go_db), dump(&db));
        let mut seals_only: BTreeMap<usize, usize> = BTreeMap::new();
        let mut missing: BTreeMap<String, usize> = BTreeMap::new();
        let mut differ: BTreeMap<String, usize> = BTreeMap::new();
        for (k, v) in &go {
            match rs.get(k) {
                None if written_by_the_go_node_only(k) => {}
                None => *missing.entry(class(k)).or_default() += 1,
                Some(rv) if rv != v => {
                    // QBFT: every node keeps the committed seals it saw for a block in the header's
                    // extra data, so a node's own header differs from the exporting node's in the
                    // seals only (the hash is of the header without them, and equal: same key)
                    if k.len() == 41 && k[0] == b'h' {
                        let (n, h) = (u64::from_be_bytes(k[1..9].try_into().unwrap()), quorum_common::Hash::from_slice(&k[9..]));
                        let (mut a, mut b) = (rawdb::read_header(&*go_db, &h, n).unwrap(), rawdb::read_header(&*db, &h, n).unwrap());
                        assert_eq!(a.hash(), h);
                        assert_eq!(b.hash(), h);
                        a.extra = Default::default();
                        b.extra = Default::default();
                        assert_eq!(a, b, "node {i}: header {n} differs in more than the extra data");
                        *seals_only.entry(i).or_default() += 1;
                        continue;
                    }
                    *differ.entry(class(k)).or_default() += 1
                }
                _ => {}
            }
        }
        let mut extra: BTreeMap<String, usize> = BTreeMap::new();
        eprintln!("node {i}: headers that differ in the committed seals only: {}", seals_only.get(&i).copied().unwrap_or(0));
        for k in rs.keys().filter(|k| !go.contains_key(*k)) {
            *extra.entry(class(k)).or_default() += 1;
        }
        eprintln!("node {i}: go keys {} rust keys {}; missing in rust {missing:?}; values differ {differ:?}; only in rust {extra:?}", go.len(), rs.len());
        assert!(missing.is_empty() && differ.is_empty() && extra.is_empty(), "node {i}: the Rust database differs from Go's: missing {missing:?}, differing {differ:?}, only in Rust {extra:?}");
    }
}
