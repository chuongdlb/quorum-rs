//! Go-differential test of the header rules, committed seals, votes and validator snapshots:
//! the oracle (`tests/oracle/gen.go`) builds random IBFT, QBFT, IBFT-to-QBFT and
//! validator-transition chains with the real Go engines (random quorums, rounds, candidate
//! votes, epochs, checkpoints) and corrupts a share of the headers; every attempted header,
//! Go's verdict and the voting snapshot after each accepted header are replayed here.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use quorum_common::{Address, Hash};
use quorum_consensus::{ChainHeaderReader, Engine};
use quorum_ethdb::{Iteratee, KeyValueReader};
use quorum_params::ChainConfig;
use quorum_types::Header;
use serde_json::Value;

use super::oracle::{oracle, oracle_disabled};
use crate::backend_snapshot::DB_KEY_SNAPSHOT_PREFIX;
use crate::config::from_chain_config;
use crate::istanbul_backend::IstanbulBackend;

pub struct MemChain {
    config: ChainConfig,
    inner: RwLock<Inner>,
}

#[derive(Default)]
struct Inner {
    by_hash: HashMap<Hash, Arc<Header>>,
    canonical: HashMap<u64, Arc<Header>>,
    head: Option<Arc<Header>>,
}

impl MemChain {
    pub fn new(config: ChainConfig, genesis: Header) -> Arc<MemChain> {
        let c = Arc::new(MemChain { config, inner: RwLock::new(Inner::default()) });
        c.insert(Arc::new(genesis));
        c
    }
    pub fn insert(&self, h: Arc<Header>) {
        let mut g = self.inner.write().unwrap();
        g.by_hash.insert(h.hash(), h.clone());
        g.canonical.insert(h.number.as_limbs()[0], h.clone());
        g.head = Some(h);
    }
}

impl ChainHeaderReader for MemChain {
    fn config(&self) -> &ChainConfig {
        &self.config
    }
    fn current_header(&self) -> Arc<Header> {
        self.inner.read().unwrap().head.clone().unwrap()
    }
    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        self.inner.read().unwrap().by_hash.get(hash).filter(|h| h.number.as_limbs()[0] == number).cloned()
    }
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        self.inner.read().unwrap().canonical.get(&number).cloned()
    }
    fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        self.inner.read().unwrap().by_hash.get(hash).cloned()
    }
}

/// Replays one Go generated chain; returns (accepted, rejected, kinds of rejected headers).
fn replay(scenario: &str, seed: u64, validators: usize, pool: usize, steps: usize) -> (usize, usize, BTreeMap<String, usize>) {
    let out = oracle(&["gen", scenario, &seed.to_string(), &validators.to_string(), &pool.to_string(), &steps.to_string()]);
    let doc: Value = serde_json::from_slice(&out).unwrap();
    let cfg_value = &doc["config"];
    let chain_config = ChainConfig::from_value(cfg_value).unwrap();
    let ist = from_chain_config(&chain_config, 0).expect("istanbul config");
    let genesis: Header = quorum_rlp::decode(&hex::decode(doc["genesis"].as_str().unwrap()).unwrap()).unwrap();
    let chain = MemChain::new(chain_config, genesis);
    let db = quorum_ethdb::rawdb::new_memory_database();
    let key = quorum_crypto::generate_key();
    let backend = IstanbulBackend::new(Arc::new(ist), key, db.clone());
    let c2 = chain.clone();
    backend.attach_chain(
        chain.clone(),
        Box::new(move || Arc::new(quorum_types::Block::new_with_header(&c2.current_header()))),
        Box::new(|_, _| false),
    );
    let api = crate::api::Api::new(chain.clone(), backend.clone());

    let (mut accepted, mut rejected) = (0, 0);
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for (i, step) in doc["steps"].as_array().unwrap().iter().enumerate() {
        let raw = hex::decode(step["header"].as_str().unwrap()).unwrap();
        let header: Header = match quorum_rlp::decode(&raw) {
            Ok(h) => h,
            Err(e) => panic!("{scenario}/{seed} step {i}: Go-valid header does not decode: {e}"),
        };
        // the re-encoding is what Go encoded
        assert_eq!(quorum_rlp::encode(&header), raw, "{scenario}/{seed} step {i}: header re-encoding");
        let go_err = step["err"].as_str().unwrap();
        let kind = step["kind"].as_str().unwrap();
        let res = backend.verify_header(&*chain, &header, true);
        let rust_err = res.as_ref().err().map(|e| e.to_string()).unwrap_or_default();
        assert_eq!(rust_err, go_err, "{scenario}/{seed} step {i} ({kind}), block {}", header.number);
        if res.is_ok() {
            accepted += 1;
            if kind == "valid" {
                chain.insert(Arc::new(header.clone()));
                let snap = api.get_snapshot(Some(quorum_rpc::BlockNumber(header.number.as_limbs()[0] as i64))).unwrap();
                assert_eq!(snap.to_json(), step["snap"].as_str().unwrap(), "{scenario}/{seed} step {i}: snapshot after block {}", header.number);
            }
        } else {
            rejected += 1;
            *kinds.entry(format!("{kind}: {go_err}")).or_default() += 1;
        }
    }
    // the stored checkpoint snapshots equal Go's byte for byte
    let mut it = db.new_iterator(DB_KEY_SNAPSHOT_PREFIX.as_bytes(), &[]);
    let mut mine: BTreeMap<String, String> = BTreeMap::new();
    while it.next() {
        mine.insert(hex::encode(it.key()), hex::encode(it.value()));
    }
    let theirs: BTreeMap<String, String> =
        doc["db"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
    assert_eq!(mine, theirs, "{scenario}/{seed}: stored snapshots");
    if steps >= 1500 {
        assert!(theirs.len() >= 2, "{scenario}/{seed}: the chain did not cross a checkpoint ({} entries)", theirs.len());
    }
    let _ = (Address::default(), db.get(b"x").is_err());
    assert_eq!(accepted, doc["accepted"].as_u64().unwrap() as usize);
    assert_eq!(rejected, doc["rejected"].as_u64().unwrap() as usize);
    (accepted, rejected, kinds)
}

fn run(scenario: &str, seeds: &[u64], steps: usize) {
    if oracle_disabled(scenario) {
        return;
    }
    let (mut a, mut r) = (0, 0);
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for &seed in seeds {
        let (x, y, k) = replay(scenario, seed, 4, 7, steps);
        a += x;
        r += y;
        for (key, n) in k {
            *kinds.entry(key).or_default() += n;
        }
    }
    eprintln!("go differential {scenario}: {a} accepted, {r} rejected headers; rejections by kind: {kinds:?}");
    assert!(a > 100 && r > 20, "{scenario}: degenerate corpus ({a} accepted, {r} rejected)");
}

#[test]
fn go_gen_ibft() {
    run("ibft", &[1, 2, 3], 300);
}
#[test]
fn go_gen_qbft() {
    run("qbft", &[1, 2, 3], 300);
}
#[test]
fn go_gen_ibft_to_qbft() {
    run("ibft2qbft", &[1, 2, 3], 300);
}
#[test]
fn go_gen_qbft_validator_transition() {
    run("qbft-valtrans", &[1, 2, 3, 4], 300);
}
/// Long chains cross the 1024 block checkpoint (snapshots stored to and loaded from the db).
#[test]
fn go_gen_checkpoints() {
    run("qbft", &[11], 1800);
    run("ibft", &[12], 1800);
}
