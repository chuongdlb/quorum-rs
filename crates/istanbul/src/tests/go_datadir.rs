//! Rule 10 on the real Go data directories of the acceptance corpus (D2/D7/D8/D9/D9b QBFT,
//! D3 IBFT, D5/D6 the BFT nodes of the private and MPS networks).
//!
//! Each archive is looked up at its default location (the auditor's `datadirs` folder, checked
//! against `acceptance/compat/ARCHIVES.sha256`) and unpacked into a fresh temporary directory;
//! `QUORUM_GO_DATADIR_ROOT` may point at a folder holding already extracted
//! `<archive>/data` directories instead. A missing archive fails the test; the only opt-out is
//! `QUORUM_NO_GO_ORACLE=1`. Per archive the test works on copies of `geth/chaindata`:
//!
//! * the Go-written `istanbul-snapshot<hash>` entries are read, parsed and re-encoded by Rust
//!   (byte-identical) and the engine configuration Rust derives from the chain config equals
//!   the one Go derives (`CreateConsensusEngine`);
//! * Rust deletes the entries from its copy and verifies **every header of the chain**
//!   (`VerifyHeaders`: seal, committed seals, quorum, timestamps, snapshots through the
//!   freezer and the key-value store); the entries the engine writes then equal Go's byte for
//!   byte;
//! * validator set, author and committers at every height equal what the Go backend reports
//!   (run by the oracle on its own copy);
//! * the Go oracle opens the Rust-written copy: it reads Rust's snapshot entries and gives the
//!   same answers;
//! * the `istanbul_*` answers the auditor recorded from the Go node
//!   (`acceptance/compat/expected/<archive>.json`) equal the API's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use quorum_common::{Hash, U256};
use quorum_consensus::ChainHeaderReader;
use quorum_ethdb::rawdb;
use quorum_ethdb::{Closer, Iteratee, KeyValueWriter};
use quorum_params::ChainConfig;
use quorum_rpc::BlockNumber;
use quorum_types::{Block, Header};
use serde_json::{json, Value};

use super::oracle::{oracle, oracle_disabled, oracle_stdin};
use crate::api::Api;
use crate::backend_snapshot::{Snapshot, DB_KEY_SNAPSHOT_PREFIX};
use crate::config::from_chain_config;
use crate::istanbul_backend::IstanbulBackend;

const ARCHIVE_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs";

fn compat_dir() -> PathBuf {
    let rel = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/compat");
    if rel.exists() {
        rel
    } else {
        Path::new("/Users/henry/source/quorum-rs/acceptance/compat").to_path_buf()
    }
}

pub struct DiskChain {
    pub config: ChainConfig,
    pub db: Arc<rawdb::FreezerDb>,
}

impl ChainHeaderReader for DiskChain {
    fn config(&self) -> &ChainConfig {
        &self.config
    }
    fn current_header(&self) -> Arc<Header> {
        let h = rawdb::read_head_header_hash(&*self.db);
        self.get_header_by_hash(&h).expect("head header")
    }
    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        rawdb::read_header(&*self.db, hash, number).map(Arc::new)
    }
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        let hash = rawdb::read_canonical_hash(&*self.db, number);
        if hash == Hash::ZERO {
            return None;
        }
        self.get_header(&hash, number)
    }
    fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        let number = rawdb::read_header_number(&*self.db, hash)?;
        self.get_header(hash, number)
    }
}

pub(super) fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    // APFS clones where possible, plain copy otherwise
    let ok = Command::new("cp").arg("-cR").arg(from).arg(to).status().map(|s| s.success()).unwrap_or(false)
        || Command::new("cp").arg("-R").arg(from).arg(to).status().unwrap().success();
    assert!(ok, "copying {from:?}");
    let _ = std::fs::remove_file(to.join("LOCK"));
}

/// Unpacks the archive (sha256 checked) below `work` and returns its `data` directory.
fn unpack_archive(archive: &str, work: &Path) -> PathBuf {
    if let Ok(root) = std::env::var("QUORUM_GO_DATADIR_ROOT") {
        return Path::new(&root).join(archive).join("data");
    }
    let tarball = Path::new(ARCHIVE_DIR).join(format!("{archive}.tar.gz"));
    assert!(tarball.exists(), "Go datadir archive {tarball:?} is missing");
    let sums = std::fs::read_to_string(compat_dir().join("ARCHIVES.sha256")).unwrap();
    let want = sums
        .lines()
        .find(|l| l.ends_with(&format!("{archive}.tar.gz")))
        .and_then(|l| l.split_whitespace().next())
        .expect("archive listed in ARCHIVES.sha256");
    let out = Command::new("shasum").args(["-a", "256"]).arg(&tarball).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with(want), "sha256 of {tarball:?} differs from ARCHIVES.sha256");
    let st = Command::new("tar").arg("xzf").arg(&tarball).arg("-C").arg(work).status().unwrap();
    assert!(st.success(), "unpacking {tarball:?}");
    work.join(archive).join("data")
}

fn open_db(dir: &Path) -> Arc<rawdb::FreezerDb> {
    rawdb::new_level_db_database_with_freezer(dir, 128, 128, dir.join("ancient"), "", false).unwrap()
}

fn snapshot_entries(db: &dyn Iteratee) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut it = db.new_iterator(DB_KEY_SNAPSHOT_PREFIX.as_bytes(), &[]);
    let mut out = BTreeMap::new();
    while it.next() {
        out.insert(it.key().to_vec(), it.value().to_vec());
    }
    out
}

pub struct Harness {
    pub backend: Arc<IstanbulBackend>,
    pub chain: Arc<DiskChain>,
    pub api: Arc<Api>,
    pub head: u64,
}

/// What `CreateConsensusEngine` does with the node key and the database.
pub fn open_harness(datadir: &Path, chaindata: &Path) -> Harness {
    let db = open_db(chaindata);
    let genesis = rawdb::read_canonical_hash(&*db, 0);
    let config = rawdb::read_chain_config(&*db, &genesis).expect("chain config");
    let ist = from_chain_config(&config, 0).expect("an istanbul chain config");
    let key = quorum_crypto::load_ecdsa(datadir.join("geth").join("nodekey")).expect("node key");
    let backend = IstanbulBackend::new(Arc::new(ist), key, db.clone());
    let chain = Arc::new(DiskChain { config, db });
    let c2 = chain.clone();
    backend.attach_chain(
        chain.clone(),
        Box::new(move || Arc::new(Block::new_with_header(&c2.current_header()))),
        Box::new(|_db, _hash| false),
    );
    let head = chain.current_header().number.as_limbs()[0];
    let api = Api::new(chain.clone(), backend.clone());
    Harness { backend, chain, api, head }
}

fn addr_list(v: &[quorum_common::Address]) -> Vec<String> {
    v.iter().map(|a| a.to_hex()).collect()
}

/// One line per block like the oracle's `chain-verify`.
pub(super) fn block_line(h: &Harness, n: u64, err: &str) -> Value {
    let hdr = h.chain.get_header_by_number(n).unwrap();
    let bn = Some(BlockNumber(n as i64));
    let vals = h.api.get_validators(bn);
    let mut v = json!({
        "n": n,
        "hash": hdr.hash().to_hex(),
        "err": err,
    });
    match vals {
        Ok(vs) => v["validators"] = json!(addr_list(&vs)),
        Err(e) => {
            v["err"] = json!(format!("{err} | validators: {e}"));
            v["validators"] = Value::Null;
        }
    }
    if n > 0 {
        match h.api.get_signers_from_block(bn) {
            Ok(s) => {
                v["author"] = json!(s.author.to_hex());
                v["committers"] = if s.committers.is_empty() { Value::Null } else { json!(addr_list(&s.committers)) };
            }
            Err(e) => {
                v["signersErr"] = json!(e.to_string());
                v["author"] = json!(quorum_common::Address::default().to_hex());
                v["committers"] = Value::Null;
            }
        }
    } else {
        v["author"] = json!(quorum_common::Address::default().to_hex());
        v["committers"] = Value::Null;
    }
    v
}

pub(super) fn verify_all(h: &Harness, batch: u64) -> (Vec<Value>, usize) {
    let mut lines = vec![block_line(h, 0, "")];
    let mut nerr = 0;
    let mut next = 1u64;
    use quorum_consensus::Engine;
    while next <= h.head {
        let end = (next + batch - 1).min(h.head);
        let headers: Vec<Arc<Header>> = (next..=end).map(|n| h.chain.get_header_by_number(n).expect("canonical header")).collect();
        let (abort, results) = h.backend.verify_headers(h.chain.clone(), headers, vec![true; (end - next + 1) as usize]);
        for n in next..=end {
            let r = results.recv().unwrap();
            let text = match r {
                Ok(()) => String::new(),
                Err(e) => {
                    nerr += 1;
                    e.to_string()
                }
            };
            lines.push(block_line(h, n, &text));
        }
        abort.close();
        next = end + 1;
    }
    (lines, nerr)
}

/// The recorded `istanbul_*` answers of the Go node.
fn check_expected(h: &Harness, archive: &str) -> usize {
    let path = compat_dir().join("expected").join(format!("{archive}.json"));
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut checked = 0;
    for entry in doc["answers"].as_array().unwrap() {
        let q = &entry[0];
        let method = q[0].as_str().unwrap();
        if !method.starts_with("istanbul_") {
            continue;
        }
        let params = q[1].as_array().unwrap();
        let want = &entry[1];
        let bn = |i: usize| -> Option<BlockNumber> {
            params.get(i).map(|p| BlockNumber::unmarshal_json(p.to_string().as_bytes()).expect("block number"))
        };
        let got: Result<Value, String> = match method {
            "istanbul_getValidators" => h.api.get_validators(bn(0)).map(|v| json!(addr_list(&v))).map_err(|e| e.to_string()),
            "istanbul_getSnapshot" => h
                .api
                .get_snapshot(bn(0))
                .map(|s| serde_json::to_value(&*s).unwrap())
                .map_err(|e| e.to_string()),
            "istanbul_isValidator" => h.api.is_validator(bn(0)).map(|b| json!(b)).map_err(|e| e.to_string()),
            "istanbul_nodeAddress" => Ok(json!(h.api.node_address().to_hex())),
            "istanbul_status" => h.api.status(bn(0), bn(1)).map(|s| serde_json::to_value(&s).unwrap()).map_err(|e| e.to_string()),
            other => panic!("{archive}: unhandled recorded method {other}"),
        };
        match got {
            Ok(v) => assert_eq!(&v, &want["result"], "{archive}: {method}{params:?}"),
            Err(e) => {
                let msg = want["error"]["message"].as_str().unwrap_or("<no error recorded>");
                assert_eq!(e, msg, "{archive}: {method}{params:?}");
            }
        }
        checked += 1;
    }
    checked
}

pub(super) fn oracle_lines(datadir: &Path, chaindata: &Path, extra: &[&str]) -> Vec<Value> {
    let ancient = chaindata.join("ancient");
    let mut args = vec!["chain-verify", datadir.to_str().unwrap(), chaindata.to_str().unwrap(), ancient.to_str().unwrap()];
    args.extend_from_slice(extra);
    String::from_utf8(oracle(&args)).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

pub struct Archive {
    pub name: &'static str,
    pub datadir: PathBuf,
    pub work: PathBuf,
}

pub fn prepare(name: &'static str) -> Archive {
    let work = std::env::temp_dir().join(format!("istanbul-datadir-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let datadir = unpack_archive(name, &work);
    Archive { name, datadir, work }
}

fn check_archive(name: &'static str) {
    if oracle_disabled(name) {
        return;
    }
    let ar = prepare(name);
    let src = ar.datadir.join("geth").join("chaindata");
    let (pristine, rust_copy, go_copy, go_reads_rust) =
        (ar.work.join("pristine"), ar.work.join("rust"), ar.work.join("go"), ar.work.join("go-reads-rust"));
    for d in [&pristine, &rust_copy, &go_copy] {
        copy_tree(&src, d);
    }

    // 1. the Go-written entries parse and re-encode byte for byte
    let go_entries = {
        let db = open_db(&pristine);
        snapshot_entries(&*db)
    };
    for (k, v) in &go_entries {
        let snap = Snapshot::from_json(v).unwrap();
        assert_eq!(snap.to_json().as_bytes(), &v[..], "{name}: re-encoding of {}", hex::encode(k));
        assert_eq!(&k[DB_KEY_SNAPSHOT_PREFIX.len()..], &snap.hash.0, "key is istanbul-snapshot<hash>");
    }

    // 2. Rust rebuilds them while verifying the whole chain
    let h = open_harness(&ar.datadir, &rust_copy);
    for k in go_entries.keys() {
        h.chain.db.delete(k).unwrap();
    }
    assert!(snapshot_entries(&*h.chain.db).is_empty());
    let started = std::time::Instant::now();
    let (rust_lines, rust_errors) = verify_all(&h, 2048);
    assert_eq!(rust_errors, 0, "{name}: Rust rejected a header of the Go chain: {:?}", rust_lines.iter().find(|l| l["err"] != ""));
    let rust_entries = snapshot_entries(&*h.chain.db);
    assert_eq!(rust_entries, go_entries, "{name}: snapshots written by Rust differ from Go's");
    eprintln!("{name}: verified {} headers in {:?}; {} snapshot entries identical to Go", h.head, started.elapsed(), go_entries.len());

    // 3. Go's view of the same chain (engine config, validators, author, committers per height)
    let go_cfg = String::from_utf8(oracle(&[
        "chain-config",
        ar.datadir.to_str().unwrap(),
        go_copy.to_str().unwrap(),
        go_copy.join("ancient").to_str().unwrap(),
    ]))
    .unwrap();
    let go_cfg: Value = serde_json::from_str(go_cfg.lines().last().unwrap()).unwrap();
    let c = h.backend.config();
    assert_eq!(go_cfg["requestTimeout"], c.request_timeout);
    assert_eq!(go_cfg["blockPeriod"], c.block_period);
    assert_eq!(go_cfg["emptyBlockPeriod"], c.empty_block_period);
    assert_eq!(go_cfg["proposerPolicy"], c.proposer_policy.id);
    assert_eq!(go_cfg["epoch"], c.epoch);
    assert_eq!(go_cfg["allowedFutureBlockTime"], c.allowed_future_block_time);
    assert_eq!(go_cfg["ceil2Nby3Block"], json!(c.ceil2_nby3_block.map(|b| b.to::<u64>())));
    assert_eq!(go_cfg["testQBFTBlock"], json!(c.test_qbft_block.map(|b| b.to::<u64>())));
    assert_eq!(go_cfg["validatorContract"], c.validator_contract.to_hex());
    assert_eq!(go_cfg["transitions"], c.transitions.len());
    assert_eq!(go_cfg["address"], crate::backend::Backend::address(&*h.backend).to_hex());

    let go_lines = oracle_lines(&ar.datadir, &go_copy, &["64"]);
    let go_summary = go_lines.last().unwrap().clone();
    assert_eq!(go_summary["errors"], 0, "{name}: Go itself rejected a header: {go_summary}");
    assert_eq!(go_summary["head"], h.head);
    assert_eq!(go_lines.len() - 1, rust_lines.len());
    for (g, r) in go_lines.iter().zip(rust_lines.iter()) {
        assert_eq!(g, r, "{name}: block {} differs between Go and Rust", r["n"]);
    }

    // 4. the answers recorded from the Go node
    let n_expected = check_expected(&h, name);
    assert!(n_expected >= 5, "{name}: istanbul answers checked: {n_expected}");

    // 5. Go reads what Rust wrote: the same chain copy with the Rust-written entries
    h.chain.db.close().unwrap();
    drop(h);
    copy_tree(&rust_copy, &go_reads_rust);
    let go_on_rust = oracle_lines(&ar.datadir, &go_reads_rust, &["64"]);
    assert_eq!(go_on_rust, go_lines, "{name}: Go gives different answers on the Rust-written database");
    let heights: Vec<String> = [0, 1, 5, 64, 100, 150].iter().map(|n| n.to_string()).collect();
    let mut args = vec![
        "chain-snaps".to_string(),
        ar.datadir.to_str().unwrap().to_string(),
        go_reads_rust.to_str().unwrap().to_string(),
        go_reads_rust.join("ancient").to_str().unwrap().to_string(),
    ];
    args.extend(heights);
    let argv: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let snaps = String::from_utf8(oracle(&argv)).unwrap();
    let h2 = open_harness(&ar.datadir, &rust_copy);
    let mut compared = 0;
    for line in snaps.lines().filter(|l| !l.starts_with("INFO") && !l.starts_with("WARN")) {
        let (n, rest) = line.split_once(' ').unwrap();
        let n: u64 = n.parse().unwrap();
        if n > h2.head {
            continue;
        }
        let snap = h2.api.get_snapshot(Some(BlockNumber(n as i64))).unwrap();
        assert_eq!(rest, snap.to_json(), "{name}: snapshot at {n}: Go (reading Rust's database) vs Rust");
        compared += 1;
    }
    assert!(compared >= 3);
    let _ = U256::ZERO;
    let _ = oracle_stdin;
    let _ = std::fs::remove_dir_all(&ar.work);
}

#[test]
fn go_datadir_d2_qbft() {
    check_archive("D2-qbft-full-snap");
}
#[test]
fn go_datadir_d3_ibft() {
    check_archive("D3-ibft");
}
#[test]
fn go_datadir_d7_qbft_archive() {
    check_archive("D7-qbft-archive");
}
#[test]
fn go_datadir_d8_qbft_nosnap() {
    check_archive("D8-qbft-nosnap");
}
#[test]
fn go_datadir_d9_qbft_unclean() {
    check_archive("D9-qbft-unclean");
}
#[test]
fn go_datadir_d9b_qbft_unclean_snap() {
    check_archive("D9b-qbft-unclean-snap");
}
#[test]
fn go_datadir_d5_private_pe() {
    check_archive("D5-private-pe");
}
#[test]
fn go_datadir_d6_mps() {
    check_archive("D6-mps");
}
