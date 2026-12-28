//! Lockstep differential of the IBFT and QBFT core state machines against the unmodified Go
//! cores (`tests/oracle/core_server.go`, hooks in `tests/oracle/overlay`).
//!
//! A network of validators is simulated; every validator runs a Go core (in the oracle process)
//! and a Rust core. Each scheduled event (a delivered, duplicated, damaged or replayed message,
//! a round timeout, a block request, a catch-up block) is applied to both cores of one
//! validator, and everything the two cores emit (broadcast and gossip payloads, signatures
//! included, commits with their committed seals) and their consensus state (state, view,
//! prepared round and block, the message sets, the round-change set, the backlog) must be
//! identical after every single event. The messages the network carries come alternately from
//! the Go and the Rust cores, so both directions are exercised: Go-generated sequences replayed
//! into Rust and Rust-generated sequences replayed into Go. Go panics (nil dereferences) and Rust
//! panics must occur together.

use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quorum_common::{keccak256, Address, Hash, U256};
use quorum_consensus::Error;
use quorum_crypto::PrivateKey;
use quorum_types::{Block, Header, QBFTExtra, ISTANBUL_DIGEST};
use serde_json::{json, Map, Value};

use super::oracle::{oracle_bin, oracle_disabled};
use crate::backend::{Backend, VerifyResult};
use crate::config::Config;
use crate::events::{AnyEvent, EventMux, RequestEvent, Subscription};
use crate::types::Proposal;
use crate::qbft_types::QbftMessage;
use crate::validator::{new_set, ProposerPolicy, ValidatorSet};

// --------------------------------------------------------------------------------------------
// the Go side

struct GoServer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl GoServer {
    fn spawn() -> GoServer {
        let mut child = Command::new(oracle_bin())
            .arg("core-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("starting the Go oracle");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        GoServer { child, stdin, stdout }
    }

    fn call(&mut self, req: &Value) -> Value {
        let mut line = serde_json::to_vec(req).unwrap();
        line.push(b'\n');
        self.stdin.write_all(&line).unwrap();
        self.stdin.flush().unwrap();
        let mut resp = String::new();
        let n = self.stdout.read_line(&mut resp).unwrap();
        assert!(n > 0, "the Go oracle died (request {})", req.to_string().chars().take(200).collect::<String>());
        serde_json::from_str(&resp).unwrap()
    }
}

impl Drop for GoServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// --------------------------------------------------------------------------------------------
// Go builds the justification lists of QBFT messages and the committed seal list of a commit
// by iterating Go maps, so their order is random in Go itself; the lists are sets. Both sides
// are compared (and the network is fed) with these lists in a canonical order.

fn normalize_payload(qbft: bool, code: u64, payload: &[u8]) -> Vec<u8> {
    if !qbft {
        return payload.to_vec();
    }
    match crate::qbft_types::decode(code, payload) {
        Ok(mut m) => {
            match &mut m {
                crate::qbft_types::Msg::Preprepare(p) => {
                    p.justification_round_changes.sort_by(|a, b| a.signature().cmp(b.signature()));
                    p.justification_prepares.sort_by(|a, b| a.signature().cmp(b.signature()));
                }
                crate::qbft_types::Msg::RoundChange(r) => r.justification.sort_by(|a, b| a.signature().cmp(b.signature())),
                _ => {}
            }
            let enc = quorum_rlp::encode(&m);
            // the canonical form must carry the same signed content
            assert_eq!(enc.len(), payload.len(), "normalizing changed the payload length");
            enc
        }
        Err(_) => payload.to_vec(),
    }
}

fn normalize_out(qbft: bool, outs: &[Value]) -> Vec<Value> {
    outs.iter()
        .map(|o| {
            let mut o = o.clone();
            match o["t"].as_str().unwrap() {
                "b" | "g" => {
                    let payload = hex::decode(o["payload"].as_str().unwrap()).unwrap();
                    o["payload"] = json!(hexs(&normalize_payload(qbft, o["code"].as_u64().unwrap(), &payload)));
                }
                "c" => {
                    let mut seals: Vec<String> = o["seals"].as_array().map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect()).unwrap_or_default();
                    seals.sort();
                    o["seals"] = json!(seals);
                }
                _ => {}
            }
            o
        })
        .collect()
}

// --------------------------------------------------------------------------------------------
// the Rust side

fn hexs(b: &[u8]) -> String {
    hex::encode(b)
}

fn hash_hex(h: &Hash) -> String {
    quorum_common::hexutil::encode(h.as_bytes())
}

fn addr_hex(a: &Address) -> String {
    quorum_common::hexutil::encode(a.as_bytes())
}

/// The Rust twin of the Go `lockBackend`.
struct LockBackend {
    key: PrivateKey,
    addr: Address,
    mux: Arc<EventMux>,
    vals: Vec<Address>,
    policy: Arc<ProposerPolicy>,
    chain: Mutex<Vec<(Proposal, Address)>>,
    out: Mutex<Vec<Value>>,
    qbft: bool,
    /// Called by `commit` (the real-time network test advances the chain from it).
    on_commit: std::sync::OnceLock<Box<dyn Fn(&Proposal) + Send + Sync>>,
    /// Called by `broadcast` and `gossip` (the real-time network test relays from it).
    on_send: std::sync::OnceLock<Box<dyn Fn(bool, u64, &[u8]) + Send + Sync>>,
}

impl Backend for LockBackend {
    fn address(&self) -> Address {
        self.addr
    }
    fn validators(&self, _p: &Proposal) -> ValidatorSet {
        new_set(&self.vals, &self.policy)
    }
    fn event_mux(&self) -> Arc<EventMux> {
        self.mux.clone()
    }
    fn broadcast(&self, _v: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error> {
        self.out.lock().unwrap().push(json!({"t": "b", "code": code, "payload": hexs(payload)}));
        if let Some(f) = self.on_send.get() {
            f(true, code, payload);
        }
        Ok(())
    }
    fn gossip(&self, _v: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error> {
        self.out.lock().unwrap().push(json!({"t": "g", "code": code, "payload": hexs(payload)}));
        if let Some(f) = self.on_send.get() {
            f(false, code, payload);
        }
        Ok(())
    }
    fn commit(&self, p: &Proposal, seals: &[Vec<u8>], round: &U256) -> Result<(), Error> {
        // Go's IBFT core passes big.NewInt(-1) as the round
        let round = if *round == U256::MAX { "-1".to_string() } else { round.to_string() };
        let seals: Vec<String> = seals.iter().map(|s| hexs(s)).collect();
        self.out.lock().unwrap().push(json!({"t": "c", "code": 0, "hash": hash_hex(&p.hash()), "round": round, "seals": seals}));
        if let Some(f) = self.on_commit.get() {
            f(p);
        }
        Ok(())
    }
    fn verify(&self, p: &Proposal) -> VerifyResult {
        if p.root().as_bytes()[0] == 0xBD {
            return (Duration::ZERO, Err(Error::msg("bad proposal")));
        }
        if p.root().as_bytes()[0] == 0xFB {
            return (Duration::from_secs(3600), Err(quorum_consensus::ERR_FUTURE_BLOCK));
        }
        (Duration::ZERO, Ok(()))
    }
    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        Ok(quorum_crypto::sign(&keccak256(data).0, &self.key).map_err(Error::other)?.to_vec())
    }
    fn sign_without_hashing(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        Ok(quorum_crypto::sign(data, &self.key).map_err(Error::other)?.to_vec())
    }
    fn check_signature(&self, data: &[u8], addr: &Address, sig: &[u8]) -> Result<(), Error> {
        let signer = crate::utils::get_signature_address(data, sig)?;
        if signer != *addr {
            return Err(Error::msg("invalid signature"));
        }
        Ok(())
    }
    fn last_proposal(&self) -> (Option<Proposal>, Address) {
        let c = self.chain.lock().unwrap();
        let (p, a) = c.last().unwrap();
        (Some(p.clone()), *a)
    }
    fn has_propsal(&self, hash: &Hash, number: &U256) -> bool {
        self.chain.lock().unwrap().iter().any(|(p, _)| p.hash() == *hash && U256::from(p.number_u64()) == *number)
    }
    fn get_proposer(&self, number: u64) -> Address {
        self.chain.lock().unwrap().get(number as usize).map(|(_, a)| *a).unwrap_or_default()
    }
    fn parent_validators(&self, _p: &Proposal) -> ValidatorSet {
        new_set(&self.vals, &self.policy)
    }
    fn has_bad_proposal(&self, h: &Hash) -> bool {
        h.as_bytes()[31] < 6
    }
    fn close(&self) -> Result<(), Error> {
        Ok(())
    }
    fn is_qbft_consensus_at(&self, _n: &U256) -> bool {
        self.qbft
    }
    fn start_qbft_consensus(&self) -> Result<(), Error> {
        Ok(())
    }
}

/// What the lockstep driver needs of a core.
trait RustCore {
    fn start(&self);
    fn message(&self, code: u64, payload: &[u8]);
    fn request(&self, p: Proposal);
    fn timeout(&self);
    fn final_committed(&self);
    /// Handles the internally posted events (backlog, pending requests) in the order of their
    /// encodings, until there are none.
    fn pump(&self);
    fn state(&self) -> Value;
}

fn sort_batch(mut batch: Vec<(Vec<u8>, AnyEvent)>) -> Vec<AnyEvent> {
    batch.sort_by(|a, b| a.0.cmp(&b.0));
    batch.into_iter().map(|(_, e)| e).collect()
}

fn opt_hex(v: &mut Map<String, Value>, k: &str, h: Option<Hash>) {
    if let Some(h) = h {
        v.insert(k.into(), json!(hash_hex(&h)));
    }
}

struct QbftSide {
    core: Arc<crate::qbft_core::Core>,
    backend: Arc<LockBackend>,
    sub: Subscription,
}

impl RustCore for QbftSide {
    fn start(&self) {
        {
            let mut st = self.core.lock_state();
            self.core.start_new_round(&mut st, &crate::qbft_core::BigRound::new(U256::ZERO));
        }
        self.pump();
    }
    fn message(&self, code: u64, payload: &[u8]) {
        let ev: AnyEvent = Arc::new(crate::events::MessageEvent { code, payload: payload.to_vec() });
        self.core.dispatch(&ev);
        self.pump();
    }
    fn request(&self, p: Proposal) {
        let ev: AnyEvent = Arc::new(RequestEvent { proposal: p });
        self.core.dispatch(&ev);
        self.pump();
    }
    fn timeout(&self) {
        let ev: AnyEvent = Arc::new(crate::qbft_core::events::TimeoutEvent);
        self.core.dispatch(&ev);
        self.pump();
    }
    fn final_committed(&self) {
        let ev: AnyEvent = Arc::new(crate::events::FinalCommittedEvent {});
        self.core.dispatch(&ev);
        self.pump();
    }
    fn pump(&self) {
        loop {
            let mut batch = Vec::new();
            while let Ok(e) = self.sub.chan().try_recv() {
                if let Some(ev) = crate::events::downcast::<crate::qbft_core::events::BacklogEvent>(&e) {
                    let mut k = vec![1u8];
                    k.extend(quorum_rlp::encode(&ev.msg));
                    batch.push((k, e.clone()));
                } else if let Some(ev) = crate::events::downcast::<RequestEvent>(&e) {
                    let mut k = vec![0u8];
                    k.extend_from_slice(ev.proposal.hash().as_bytes());
                    batch.push((k, e.clone()));
                }
            }
            if batch.is_empty() {
                return;
            }
            for e in sort_batch(batch) {
                self.core.dispatch(&e);
            }
        }
    }
    fn state(&self) -> Value {
        let st = self.core.lock_state();
        let mut m = Map::new();
        m.insert("state".into(), json!(st.state.0));
        let Some(cur) = st.current.as_ref() else {
            m.insert("current".into(), json!(false));
            return Value::Object(m);
        };
        m.insert("current".into(), json!(true));
        m.insert("seq".into(), json!(cur.sequence.to_string()));
        m.insert("round".into(), json!(cur.round.to_string()));
        m.insert("prepared_round".into(), cur.prepared_round.map(|r| json!(r.to_string())).unwrap_or(Value::Null));
        opt_hex(&mut m, "prepared_block", cur.prepared_block.as_ref().map(|b| b.hash()));
        opt_hex(&mut m, "proposal", cur.preprepare.as_ref().map(|p| p.proposal.hash()));
        opt_hex(&mut m, "pending_request", cur.pending_request.as_ref().map(|r| r.proposal.hash()));
        m.insert("prepares".into(), json!(cur.qbft_prepares.size()));
        m.insert("commits".into(), json!(cur.qbft_commits.size()));
        m.insert("preprepare_sent".into(), json!(cur.preprepare_sent.to_string()));
        m.insert("prepared_prepares".into(), json!(st.qbft_prepared_prepares.as_ref().map(|v| v.len()).unwrap_or(0)));
        let mut rc = Map::new();
        if let Some(set) = st.round_change_set.as_ref() {
            for (r, s) in &set.round_changes {
                let mut e = Map::new();
                e.insert("n".into(), json!(s.size()));
                if let Some(hr) = set.highest_prepared_round.get(r) {
                    e.insert("hpr".into(), json!(hr.to_string()));
                }
                if let Some(hb) = set.highest_prepared_block.get(r) {
                    e.insert("hpb".into(), json!(hash_hex(&hb.hash())));
                }
                e.insert("pm".into(), json!(set.prepare_messages.get(r).map(|v| v.len()).unwrap_or(0)));
                rc.insert(r.to_string(), Value::Object(e));
            }
        }
        m.insert("rc".into(), Value::Object(rc));
        m.insert("backlog".into(), json!(self.core.backlogs_mu.lock().unwrap().values().map(|q| q.size()).sum::<usize>()));
        m.insert("pending_requests".into(), json!(self.core.pending_requests_mu.lock().unwrap().size()));
        if let Some(vs) = self.core.val_set.read().unwrap().as_ref() {
            m.insert("proposer".into(), json!(vs.get_proposer().map(|v| addr_hex(&v.address())).unwrap_or_default()));
            m.insert("valset".into(), json!(vs.size()));
        }
        let _ = &self.backend;
        Value::Object(m)
    }
}

struct IbftSide {
    core: Arc<crate::ibft_core::Core>,
    sub: Subscription,
}

impl RustCore for IbftSide {
    fn start(&self) {
        self.core.with_state(|s| self.core.start_new_round(s, &U256::ZERO));
        self.pump();
    }
    fn message(&self, code: u64, payload: &[u8]) {
        let ev: AnyEvent = Arc::new(crate::events::MessageEvent { code, payload: payload.to_vec() });
        self.core.with_state(|s| self.core.dispatch(s, &ev));
        self.pump();
    }
    fn request(&self, p: Proposal) {
        let ev: AnyEvent = Arc::new(RequestEvent { proposal: p });
        self.core.with_state(|s| self.core.dispatch(s, &ev));
        self.pump();
    }
    fn timeout(&self) {
        let ev: AnyEvent = Arc::new(crate::ibft_core::events::TimeoutEvent);
        self.core.with_state(|s| self.core.dispatch(s, &ev));
        self.pump();
    }
    fn final_committed(&self) {
        let ev: AnyEvent = Arc::new(crate::events::FinalCommittedEvent {});
        self.core.with_state(|s| self.core.dispatch(s, &ev));
        self.pump();
    }
    fn pump(&self) {
        loop {
            let mut batch = Vec::new();
            while let Ok(e) = self.sub.chan().try_recv() {
                if let Some(ev) = crate::events::downcast::<crate::ibft_core::events::BacklogEvent>(&e) {
                    let mut k = vec![1u8];
                    k.extend(ev.msg.payload());
                    batch.push((k, e.clone()));
                } else if let Some(ev) = crate::events::downcast::<RequestEvent>(&e) {
                    let mut k = vec![0u8];
                    k.extend_from_slice(ev.proposal.hash().as_bytes());
                    batch.push((k, e.clone()));
                }
            }
            if batch.is_empty() {
                return;
            }
            for e in sort_batch(batch) {
                self.core.with_state(|s| self.core.dispatch(s, &e));
            }
        }
    }
    fn state(&self) -> Value {
        let st = self.core.lock();
        let mut m = Map::new();
        m.insert("state".into(), json!(st.state.0));
        m.insert("waiting".into(), json!(st.waiting_for_round_change));
        let Some(cur) = st.current.as_ref() else {
            m.insert("current".into(), json!(false));
            return Value::Object(m);
        };
        m.insert("current".into(), json!(true));
        m.insert("seq".into(), json!(cur.sequence.to_string()));
        m.insert("round".into(), json!(cur.round.to_string()));
        opt_hex(&mut m, "proposal", cur.preprepare.as_ref().map(|p| p.proposal.hash()));
        opt_hex(&mut m, "pending_request", cur.pending_request.as_ref().map(|r| r.proposal.hash()));
        m.insert("locked".into(), json!(hash_hex(&cur.locked_hash)));
        m.insert("prepares".into(), json!(cur.prepares.size()));
        m.insert("commits".into(), json!(cur.commits.size()));
        let mut rc = Map::new();
        if let Some(set) = st.round_change_set.as_ref() {
            for (r, s) in &set.round_changes {
                rc.insert(r.to_string(), json!(s.size()));
            }
        }
        m.insert("rc".into(), Value::Object(rc));
        m.insert("backlog".into(), json!(self.core.backlogs.lock().unwrap().values().map(|q| q.size()).sum::<usize>()));
        m.insert("pending_requests".into(), json!(self.core.pending_requests.lock().unwrap().size()));
        if let Some(vs) = st.val_set.as_ref() {
            m.insert("proposer".into(), json!(vs.get_proposer().map(|v| addr_hex(&v.address())).unwrap_or_default()));
            m.insert("valset".into(), json!(vs.size()));
        }
        Value::Object(m)
    }
}

// --------------------------------------------------------------------------------------------
// the scenario

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pct(&mut self, p: u64) -> bool {
        self.next() % 100 < p
    }
}

struct Node {
    backend: Arc<LockBackend>,
    core: Box<dyn RustCore>,
    dead: bool,
    /// the height of the node's chain
    height: u64,
}

#[derive(Default, Debug)]
struct Stats {
    ops: usize,
    msgs: usize,
    broadcasts: usize,
    gossips: usize,
    commits: usize,
    advances: usize,
    timeouts: usize,
    max_round: u64,
    backlog_seen: usize,
    mutated: usize,
    panics: usize,
    ops_with_output: usize,
    pending_seen: usize,
    rc_with_prepared: usize,
    preprepare_with_justification: usize,
    commits_nonzero_round: usize,
    locked_at_round_change: usize,
}

struct Scenario {
    kind: &'static str,
    seed: u64,
    n: usize,
    policy: u64,
    ceil2: Option<u64>,
    steps: usize,
}

fn make_header(number: u64, coinbase: Address, parent: Hash, root: Hash, validators: &[Address]) -> Header {
    let extra = QBFTExtra { vanity_data: vec![0u8; 32], validators: validators.to_vec(), vote: None, round: 0, committed_seal: Vec::new() };
    Header {
        parent_hash: parent,
        coinbase,
        root,
        difficulty: U256::from(1u64),
        number: U256::from(number),
        gas_limit: 0,
        gas_used: 0,
        time: number,
        extra: quorum_rlp::encode(&extra),
        mix_digest: ISTANBUL_DIGEST,
        ..Default::default()
    }
}

fn run_scenario(sc: &Scenario) -> Stats {
    let qbft = sc.kind == "qbft";
    let mut rng = Rng(sc.seed.wrapping_mul(0x2545F4914F6CDD1D) ^ 0xA5A5);
    let keys: Vec<PrivateKey> = (0..sc.n)
        .map(|i| {
            let mut b = sc.seed.to_be_bytes().to_vec();
            b.extend((i as u64 + 1).to_be_bytes());
            quorum_crypto::to_ecdsa(&keccak256(&b).0).expect("key")
        })
        .collect();
    let addrs: Vec<Address> = keys.iter().map(|k| quorum_crypto::pubkey_to_address(&k.public_key())).collect();

    let genesis: Proposal = Arc::new(Block::new_with_header(&make_header(0, Address::default(), Hash::default(), Hash::default(), &addrs)));
    let genesis_rlp = hexs(&quorum_rlp::encode(&*genesis));

    let mut go = GoServer::spawn();
    let request_timeout = 10_000_000u64;
    let init = go.call(&json!({
        "cmd": "init", "kind": sc.kind, "keys": keys.iter().map(|k| hexs(&k.to_bytes())).collect::<Vec<_>>(),
        "request_timeout": request_timeout, "policy": sc.policy, "ceil2nby3": sc.ceil2, "genesis": genesis_rlp,
    }));

    let mut stats = Stats::default();
    let mut nodes: Vec<Node> = Vec::new();
    for i in 0..sc.n {
        let policy = ProposerPolicy::new(sc.policy);
        let backend = Arc::new(LockBackend {
            key: keys[i].clone(),
            addr: addrs[i],
            mux: EventMux::new(),
            vals: addrs.clone(),
            policy: policy.clone(),
            chain: Mutex::new(vec![(genesis.clone(), Address::default())]),
            out: Mutex::new(Vec::new()),
            qbft,
            on_commit: Default::default(),
            on_send: Default::default(),
        });
        let mut cfg = Config::default();
        cfg.request_timeout = request_timeout;
        cfg.block_period = 1;
        cfg.epoch = 30000;
        cfg.proposer_policy = policy;
        cfg.ceil2_nby3_block = sc.ceil2.map(U256::from);
        cfg.test_qbft_block = None;
        cfg.max_request_timeout_seconds = 0;
        let cfg = Arc::new(cfg);
        let sub = backend.mux.subscribe(&[TypeId::of::<RequestEvent>(), if qbft { TypeId::of::<crate::qbft_core::events::BacklogEvent>() } else { TypeId::of::<crate::ibft_core::events::BacklogEvent>() }]);
        let core: Box<dyn RustCore> = if qbft {
            Box::new(QbftSide { core: crate::qbft_core::new(backend.clone(), cfg), backend: backend.clone(), sub })
        } else {
            Box::new(IbftSide { core: crate::ibft_core::new(backend.clone(), cfg), sub })
        };
        nodes.push(Node { backend, core, dead: false, height: 0 });
    }

    let blocks: std::cell::RefCell<HashMap<Hash, Proposal>> = std::cell::RefCell::new(HashMap::new());
    let mut decided: HashMap<u64, Proposal> = HashMap::new();
    let mut queue: Vec<(usize, u64, Vec<u8>)> = Vec::new();
    let mut seen: HashSet<(usize, Hash)> = HashSet::new();
    let mut history: Vec<(u64, Vec<u8>)> = Vec::new();


    // ---- one event on one validator, on both cores, compared
    let mut apply = |nodes: &mut Vec<Node>,
                     go: &mut GoServer,
                     stats: &mut Stats,
                     queue: &mut Vec<(usize, u64, Vec<u8>)>,
                     seen: &mut HashSet<(usize, Hash)>,
                     history: &mut Vec<(u64, Vec<u8>)>,
                     decided: &mut HashMap<u64, Proposal>,
                     i: usize,
                     go_req: Value,
                     go_resp_override: Option<Value>,
                     rust_op: &dyn Fn(&Node),
                     tag: &str,
                     step: usize,
                     rng: &mut Rng| {
        if nodes[i].dead {
            return;
        }
        stats.ops += 1;
        nodes[i].backend.out.lock().unwrap().clear();
        let rust_res = catch_unwind(AssertUnwindSafe(|| rust_op(&nodes[i])));
        let rust_out: Vec<Value> = nodes[i].backend.out.lock().unwrap().clone();
        let rust_state = catch_unwind(AssertUnwindSafe(|| nodes[i].core.state())).unwrap_or(Value::Null);
        let go_resp = match go_resp_override {
            Some(v) => v,
            None => go.call(&go_req),
        };
        let go_panic = go_resp.get("panic").and_then(|p| p.as_str()).map(|s| s.to_string());
        let go_out = normalize_out(qbft, &go_resp["out"].as_array().cloned().unwrap_or_default());
        let rust_out = normalize_out(qbft, &rust_out);
        let ctx = || format!("{} seed {} step {} node {} op {} request {}", sc.kind, sc.seed, step, i, tag, go_req.to_string().chars().take(300).collect::<String>());
        match (&rust_res, &go_panic) {
            (Err(_), Some(_)) => {
                stats.panics += 1;
                nodes[i].dead = true;
                return;
            }
            (Err(e), None) => panic!("Rust panicked, Go did not: {:?} ({})", e.downcast_ref::<String>().cloned().or(e.downcast_ref::<&str>().map(|s| s.to_string())), ctx()),
            (Ok(()), Some(p)) => panic!("Go panicked ({p}), Rust did not ({})", ctx()),
            _ => {}
        }
        assert_eq!(Value::Array(rust_out.clone()), Value::Array(go_out.clone()), "outputs differ ({})", ctx());
        assert_eq!(rust_state, go_resp["state"], "state differs ({})", ctx());
        if !rust_out.is_empty() {
            stats.ops_with_output += 1;
        }
        // feed the network: alternately from the Go and from the Rust cores (identical here)
        let from_go = i % 2 == 0;
        let outs = if from_go { &go_out } else { &rust_out };
        for o in outs {
            match o["t"].as_str().unwrap() {
                "b" | "g" => {
                    let code = o["code"].as_u64().unwrap();
                    let payload = hex::decode(o["payload"].as_str().unwrap()).unwrap();
                    let is_b = o["t"] == "b";
                    if is_b {
                        stats.broadcasts += 1;
                    } else {
                        stats.gossips += 1;
                    }
                    if qbft {
                        match crate::qbft_types::decode(code, &payload) {
                            Ok(crate::qbft_types::Msg::RoundChange(r)) if r.prepared_round.is_some() => stats.rc_with_prepared += 1,
                            Ok(crate::qbft_types::Msg::Preprepare(p)) if !p.justification_round_changes.is_empty() => stats.preprepare_with_justification += 1,
                            _ => {}
                        }
                    }
                    history.push((code, payload.clone()));
                    let h = keccak256(&payload);
                    for d in 0..nodes.len() {
                        if d == i && !is_b {
                            continue;
                        }
                        if seen.insert((d, h)) {
                            queue.push((d, code, payload.clone()));
                        }
                    }
                }
                "c" => {
                    stats.commits += 1;
                    if o["round"] != "0" {
                        stats.commits_nonzero_round += 1;
                    }
                    let hash = Hash::from_slice(&hex::decode(&o["hash"].as_str().unwrap()[2..]).unwrap());
                    if let Some(b) = blocks.borrow().get(&hash) {
                        decided.insert(b.number_u64(), b.clone());
                    }
                }
                _ => unreachable!(),
            }
        }
        if let Some(r) = go_resp["state"]["round"].as_str() {
            if let Ok(r) = r.parse::<u64>() {
                stats.max_round = stats.max_round.max(r);
            }
        }
        if let (Some(l), Some(r)) = (go_resp["state"]["locked"].as_str(), go_resp["state"]["round"].as_str()) {
            if l != hash_hex(&Hash::default()) && r != "0" {
                stats.locked_at_round_change += 1;
            }
        }
        stats.backlog_seen = stats.backlog_seen.max(go_resp["state"]["backlog"].as_u64().unwrap_or(0) as usize);
        stats.pending_seen = stats.pending_seen.max(go_resp["state"]["pending_requests"].as_u64().unwrap_or(0) as usize);
        let _ = rng;
    };
    // `apply` borrows nothing but its arguments, so the closure is reusable below.

    // ---- start
    for i in 0..sc.n {
        let resp = init[i].clone();
        let nd: *const Node = &nodes[i];
        let _ = nd;
        let go_req = json!({"cmd": "init-start", "node": i});
        apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, i, go_req, Some(resp), &|n| n.core.start(), "start", 0, &mut rng);
    }

    // ---- the schedule
    let mut gen_counter = 0u64;
    for i in 0..sc.n {
        gen_counter += 1;
        let root = keccak256(&[sc.seed.to_be_bytes().to_vec(), gen_counter.to_be_bytes().to_vec()].concat());
        let block: Proposal = Arc::new(Block::new_with_header(&make_header(1, addrs[i], genesis.hash(), root, &addrs)));
        blocks.borrow_mut().insert(block.hash(), block.clone());
        let req = json!({"cmd": "op", "node": i, "op": "request", "block": hexs(&quorum_rlp::encode(&*block))});
        apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, i, req, None, &move |n| n.core.request(block.clone()), "request", 0, &mut rng);
    }
    for step in 1..=sc.steps {
        let i = rng.below(sc.n);
        let roll = rng.below(100);
        if roll < 66 && !queue.is_empty() {
            // deliver a queued message (sometimes keeping it for a duplicate delivery)
            let k = rng.below(queue.len());
            let (d, code, payload) = if rng.pct(7) { queue[k].clone() } else { queue.swap_remove(k) };
            stats.msgs += 1;
            let req = json!({"cmd": "op", "node": d, "op": "msg", "code": code, "payload": hexs(&payload)});
            let p2 = payload.clone();
            apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, d, req, None, &move |n| n.core.message(code, &p2), "msg", step, &mut rng);
        } else if roll < 68 && !queue.is_empty() {
            let k = rng.below(queue.len());
            queue.swap_remove(k);
        } else if roll < 71 {
            stats.timeouts += 1;
            let req = json!({"cmd": "op", "node": i, "op": "timeout"});
            apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, i, req, None, &|n| n.core.timeout(), "timeout", step, &mut rng);
        } else if roll < 80 {
            // a block request for the node's next height (sometimes a wrong one)
            let seq = nodes[i].height + 1;
            let number = match rng.below(10) {
                0 => seq + 1 + rng.below(3) as u64,
                1 => seq.saturating_sub(1),
                _ => seq,
            };
            gen_counter += 1;
            let mut root = keccak256(&[sc.seed.to_be_bytes().to_vec(), gen_counter.to_be_bytes().to_vec()].concat());
            match rng.below(100) {
                0..=6 => root.0[0] = 0xBD,
                7..=13 => root.0[0] = 0xFB,
                _ => {}
            }
            let parent = nodes[i].backend.chain.lock().unwrap().last().map(|(p, _)| p.hash()).unwrap_or_default();
            let block: Proposal = Arc::new(Block::new_with_header(&make_header(number, addrs[i], parent, root, &addrs)));
            blocks.borrow_mut().insert(block.hash(), block.clone());
            let req = json!({"cmd": "op", "node": i, "op": "request", "block": hexs(&quorum_rlp::encode(&*block))});
            let b2 = block.clone();
            apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, i, req, None, &move |n| n.core.request(b2.clone()), "request", step, &mut rng);
        } else if roll < 92 {
            // a decided block reaches the node's chain (its own commit, or sync)
            let next = nodes[i].height + 1;
            if let Some(b) = decided.get(&next).cloned() {
                stats.advances += 1;
                let proposer = b.coinbase();
                let req = json!({"cmd": "op", "node": i, "op": "advance", "block": hexs(&quorum_rlp::encode(&*b)), "proposer": addr_hex(&proposer)});
                nodes[i].backend.chain.lock().unwrap().push((b.clone(), proposer));
                nodes[i].height = next;
                apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, i, req, None, &|n| n.core.final_committed(), "advance", step, &mut rng);
                // the miner asks for the next block
                if rng.pct(90) {
                    gen_counter += 1;
                    let root = keccak256(&[sc.seed.to_be_bytes().to_vec(), gen_counter.to_be_bytes().to_vec()].concat());
                    let block: Proposal = Arc::new(Block::new_with_header(&make_header(next + 1, addrs[i], b.hash(), root, &addrs)));
                    blocks.borrow_mut().insert(block.hash(), block.clone());
                    let req = json!({"cmd": "op", "node": i, "op": "request", "block": hexs(&quorum_rlp::encode(&*block))});
                    apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, i, req, None, &move |n| n.core.request(block.clone()), "request", step, &mut rng);
                }
            }
        } else if !history.is_empty() {
            // a damaged or replayed message
            stats.mutated += 1;
            let (code, mut payload) = history[rng.below(history.len())].clone();
            let mut code = code;
            match rng.below(6) {
                0 => {
                    let k = rng.below(payload.len());
                    payload[k] ^= 1 << rng.below(8);
                }
                1 => {
                    let k = rng.below(payload.len());
                    payload.truncate(k);
                }
                2 => code = rng.below(6) as u64,
                3 => payload.extend_from_slice(&[0, 1, 2]),
                _ => {} // replay an old message unchanged
            }
            let req = json!({"cmd": "op", "node": i, "op": "msg", "code": code, "payload": hexs(&payload)});
            apply(&mut nodes, &mut go, &mut stats, &mut queue, &mut seen, &mut history, &mut decided, i, req, None, &move |n| n.core.message(code, &payload), "mutated", step, &mut rng);
        }
    }
    stats
}

fn run_kind(kind: &'static str, seeds: &[u64], sizes: &[usize], steps: usize) {
    if oracle_disabled(kind) {
        return;
    }
    let mut total = Stats::default();
    for (k, &seed) in seeds.iter().enumerate() {
        let n = sizes[k % sizes.len()];
        let sc = Scenario { kind, seed, n, policy: (k % 2) as u64, ceil2: if k % 3 == 0 { None } else { Some((k % 3) as u64 - 1) }, steps };
        let s = run_scenario(&sc);
        total.ops += s.ops;
        total.msgs += s.msgs;
        total.broadcasts += s.broadcasts;
        total.gossips += s.gossips;
        total.commits += s.commits;
        total.advances += s.advances;
        total.timeouts += s.timeouts;
        total.max_round = total.max_round.max(s.max_round);
        total.backlog_seen = total.backlog_seen.max(s.backlog_seen);
        total.mutated += s.mutated;
        total.panics += s.panics;
        total.ops_with_output += s.ops_with_output;
        total.pending_seen = total.pending_seen.max(s.pending_seen);
        total.rc_with_prepared += s.rc_with_prepared;
        total.preprepare_with_justification += s.preprepare_with_justification;
        total.commits_nonzero_round += s.commits_nonzero_round;
        total.locked_at_round_change += s.locked_at_round_change;
    }
    eprintln!("core lockstep {kind} (sizes {sizes:?}): {total:?}");
    // the corpus must exercise the interesting paths
    assert!(total.commits > 20, "{kind}: too few commits: {total:?}");
    assert!(total.advances > 20, "{kind}: too few chain advances: {total:?}");
    assert!(total.max_round >= 2, "{kind}: no round changes: {total:?}");
    assert!(total.backlog_seen > 0, "{kind}: the backlog was never used: {total:?}");
    assert_eq!(total.panics, 0, "{kind}: panics: {total:?}");
    if kind == "ibft" {
        assert!(total.locked_at_round_change > 0, "ibft: the lock was never carried into a round change: {total:?}");
    }
    if kind == "qbft" {
        assert!(total.rc_with_prepared > 0 && total.preprepare_with_justification > 0, "qbft: no justified round changes: {total:?}");
    }
}

#[test]
fn core_lockstep_qbft() {
    run_kind("qbft", &(1..=24).collect::<Vec<u64>>(), &[4, 5, 7, 6], 2000);
}

#[test]
fn core_lockstep_ibft() {
    run_kind("ibft", &(1..=24).collect::<Vec<u64>>(), &[4, 5, 7, 6], 2000);
}


// --------------------------------------------------------------------------------------------
// real threads, real timers: the cores' own event loops (`start` / `stop`) in an in-memory
// network, one validator down so that the first proposer's absence needs a ROUND-CHANGE.

/// A synthetic proposal root for the real-time network that avoids the bytes the shared
/// test backend treats as special (`verify`: 0xBD bad proposal, 0xFB future block): every
/// proposal of the real-time network is meant to be valid, so a hash collision with those
/// sentinels must not turn a block into a deliberate test of proposal rejection.
fn realtime_root(seed: &[u8]) -> Hash {
    for nonce in 0u64.. {
        let mut v = seed.to_vec();
        v.extend_from_slice(&nonce.to_be_bytes());
        let h = keccak256(&v);
        if h.as_bytes()[0] != 0xBD && h.as_bytes()[0] != 0xFB {
            return h;
        }
    }
    unreachable!()
}

fn realtime_network(kind: &'static str, down: Option<usize>, heights: u64) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;
    let qbft = kind == "qbft";
    let n = 4;
    let keys: Vec<PrivateKey> = (0..n).map(|i| quorum_crypto::to_ecdsa(&keccak256(&[b'r', i as u8 + 1]).0).unwrap()).collect();
    let addrs: Vec<Address> = keys.iter().map(|k| quorum_crypto::pubkey_to_address(&k.public_key())).collect();
    let genesis: Proposal = Arc::new(Block::new_with_header(&make_header(0, Address::default(), Hash::default(), Hash::default(), &addrs)));
    let policy = ProposerPolicy::new(0);
    let backends: Vec<Arc<LockBackend>> = (0..n)
        .map(|i| {
            Arc::new(LockBackend {
                key: keys[i].clone(),
                addr: addrs[i],
                mux: EventMux::new(),
                vals: addrs.clone(),
                policy: policy.clone(),
                chain: Mutex::new(vec![(genesis.clone(), Address::default())]),
                out: Mutex::new(Vec::new()),
                qbft,
                on_commit: Default::default(),
                on_send: Default::default(),
            })
        })
        .collect();
    let muxes: Vec<Arc<EventMux>> = backends.iter().map(|b| b.mux.clone()).collect();
    let seen: Arc<Mutex<HashSet<(usize, Hash)>>> = Arc::new(Mutex::new(HashSet::new()));
    let stop = Arc::new(AtomicBool::new(false));
    // Deliver broadcasts/gossips in one global order. Without this the test relay can post a
    // node's next-round PREPARE/COMMIT before the proposer's PRE-PREPARE to a slow destination,
    // filling that node's backlog with a COMMIT ahead of a PREPARE for the same sender (the
    // Go-compatible backlog stops at the future COMMIT and never delivers the PREPARE).
    let relay_lock = Arc::new(Mutex::new(()));
    for i in 0..n {
        // relay: the message goes to every other validator that is up (and to itself for a broadcast)
        let (muxes2, seen2, stop2, relay2) = (muxes.clone(), seen.clone(), stop.clone(), relay_lock.clone());
        let _ = backends[i].on_send.set(Box::new(move |is_b, code, payload| {
            if stop2.load(Ordering::SeqCst) {
                return;
            }
            let _relay = relay2.lock().unwrap();
            let h = keccak256(payload);
            for d in 0..muxes2.len() {
                if Some(d) == down || (d == i && !is_b) {
                    continue;
                }
                if seen2.lock().unwrap().insert((d, h)) {
                    let _ = muxes2[d].post(crate::events::MessageEvent { code, payload: payload.to_vec() });
                }
            }
        }));
        // commit: the block is written to the chain and the head event follows. The next
        // block is requested by the driver only after every active node has processed this
        // commit (like a miner that only starts on the new head), so the network does not
        // pipeline the next PRE-PREPARE ahead of another node's FinalCommitted event.
        let b = backends[i].clone();
        let _ = backends[i].on_commit.set(Box::new(move |p: &Proposal| {
            let proposer = p.coinbase();
            let height = p.number_u64() as usize;
            {
                let mut chain = b.chain.lock().unwrap();
                if height == chain.len() {
                    chain.push((p.clone(), proposer));
                } else {
                    // The block was already imported from a peer by the block sync (or a
                    // duplicate commit event arrived); it must be the same block.
                    assert!(height < chain.len(), "commit of block {height} leaves a gap in the chain (length {})", chain.len());
                    assert_eq!(chain[height].0.hash(), p.hash(), "conflicting committed block at height {height}");
                }
            }
            let _ = b.mux.post(crate::events::FinalCommittedEvent {});
        }));
    }
    enum RtCore {
        Qbft(Arc<crate::qbft_core::Core>),
        Ibft(Arc<crate::ibft_core::Core>),
    }
    impl RtCore {
        fn start(&self) {
            match self {
                RtCore::Qbft(c) => c.start().unwrap(),
                RtCore::Ibft(c) => c.start().unwrap(),
            }
        }
        fn stop(&self) {
            match self {
                RtCore::Qbft(c) => c.stop().unwrap(),
                RtCore::Ibft(c) => c.stop().unwrap(),
            }
        }
        /// Whether the handler has processed the commits through `seq` (its current
        /// sequence is at least `seq`).
        fn at(&self, seq: u64) -> bool {
            let target = U256::from(seq);
            match self {
                RtCore::Qbft(c) => {
                    let st = c.lock_state();
                    st.current.as_ref().map(|r| r.sequence >= target).unwrap_or(false)
                }
                RtCore::Ibft(c) => {
                    let st = c.lock();
                    st.current.as_ref().map(|r| r.sequence >= target).unwrap_or(false)
                }
            }
        }
        fn describe(&self) -> String {
            match self {
                RtCore::Qbft(c) => {
                    let st = c.lock_state();
                    match st.current.as_ref() {
                        Some(r) => format!("seq={} round={} state={}", r.sequence, r.round, st.state),
                        None => "no current".to_string(),
                    }
                }
                RtCore::Ibft(c) => {
                    let st = c.lock();
                    match st.current.as_ref() {
                        Some(r) => format!("seq={} round={} state={}", r.sequence, r.round, st.state),
                        None => "no current".to_string(),
                    }
                }
            }
        }
    }
    let active: Vec<usize> = (0..n).filter(|i| Some(*i) != down).collect();
    let mut cores: Vec<RtCore> = Vec::new();
    for &i in &active {
        let mut cfg = Config::default();
        cfg.request_timeout = 1000;
        cfg.block_period = 0;
        cfg.epoch = 30000;
        cfg.proposer_policy = policy.clone();
        cfg.ceil2_nby3_block = None;
        cfg.test_qbft_block = None;
        let cfg = Arc::new(cfg);
        let core = if qbft { RtCore::Qbft(crate::qbft_core::new(backends[i].clone(), cfg)) } else { RtCore::Ibft(crate::ibft_core::new(backends[i].clone(), cfg)) };
        core.start();
        cores.push(core);
    }
    for i in 0..n {
        if Some(i) != down {
            let b = Arc::new(Block::new_with_header(&make_header(1, addrs[i], genesis.hash(), realtime_root(&[b'q', i as u8]), &addrs)));
            let _ = muxes[i].post(RequestEvent { proposal: b });
        }
    }
    let started = Instant::now();
    let mut requested = 1u64;
    // A validator can miss the commits of a height (for example when its ROUND-CHANGE timer
    // fires just as its peers commit: the COMMITs of the old round are past messages for it)
    // and then spins in round changes for that sequence. A real validator catches up by block
    // sync: once it is behind a peer's committed chain for `LAG_SYNC_AFTER`, import the
    // peers' committed blocks and fire the new-head event.
    // The peer's chain only grows from real quorum commits, so this does not skip consensus:
    // it only lets a node that missed the commit messages adopt the already-committed block.
    const LAG_SYNC_AFTER: Duration = Duration::from_millis(500);
    let mut lag_since: Vec<Option<Instant>> = vec![None; n];
    loop {
        let done = active.iter().all(|&i| backends[i].chain.lock().unwrap().len() as u64 > heights);
        if done {
            break;
        }
        let max_len = active.iter().map(|&i| backends[i].chain.lock().unwrap().len()).max().unwrap();
        for &i in &active {
            let len = backends[i].chain.lock().unwrap().len();
            if len < max_len {
                let since = *lag_since[i].get_or_insert_with(Instant::now);
                if since.elapsed() >= LAG_SYNC_AFTER {
                    let source = active
                        .iter()
                        .copied()
                        .find(|&j| backends[j].chain.lock().unwrap().len() == max_len)
                        .expect("an active validator at the longest chain");
                    {
                        let mut mine = backends[i].chain.lock().unwrap();
                        let src = backends[source].chain.lock().unwrap();
                        assert!(mine.len() < src.len());
                        for h in 0..mine.len() {
                            assert_eq!(mine[h].0.hash(), src[h].0.hash(), "{kind}: validators disagree at height {h}");
                        }
                        let missing: Vec<(Proposal, Address)> = src[mine.len()..].to_vec();
                        mine.extend(missing);
                    }
                    eprintln!("{kind}: block sync node {i} from {source}: chain len {len} -> {max_len} (down {down:?})");
                    lag_since[i] = None;
                    let _ = muxes[i].post(crate::events::FinalCommittedEvent {});
                }
            } else {
                lag_since[i] = None;
            }
        }
        // Blocks already committed on the longest active chain are not proposed again.
        requested = requested.max(max_len.saturating_sub(1) as u64);
        let next = requested + 1;
        let committed = active.iter().all(|&i| backends[i].chain.lock().unwrap().len() as u64 >= next);
        let advanced = cores.iter().all(|c| c.at(next));
        if committed && advanced {
            for &i in &active {
                let parent = { let c = backends[i].chain.lock().unwrap(); c.last().unwrap().0.clone() };
                let b = Arc::new(Block::new_with_header(&make_header(next, addrs[i], parent.hash(), realtime_root(&[addrs[i].as_bytes(), &parent.number_u64().to_be_bytes()].concat()), &addrs)));
                let _ = muxes[i].post(RequestEvent { proposal: b });
            }
            requested = next;
        }
        assert!(started.elapsed() < Duration::from_secs(90), "{kind}: no consensus on {heights} blocks in time (down {down:?}): chains {:?} cores {:?}", (0..n).map(|i| backends[i].chain.lock().unwrap().len()).collect::<Vec<_>>(), cores.iter().map(|c| c.describe()).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(5));
    }
    stop.store(true, Ordering::SeqCst);
    for c in &cores {
        c.stop();
    }
    // every validator that is up committed the same blocks
    let up: Vec<usize> = (0..n).filter(|i| Some(*i) != down).collect();
    for h in 1..=heights as usize {
        let first = backends[up[0]].chain.lock().unwrap()[h].0.hash();
        for &i in &up[1..] {
            assert_eq!(backends[i].chain.lock().unwrap()[h].0.hash(), first, "{kind}: validators disagree at height {h}");
        }
    }
    if down.is_some() {
        // the absent validator was the proposer of some height, which needed a ROUND-CHANGE (>= one request timeout)
        assert!(started.elapsed() >= Duration::from_millis(900), "{kind}: finished faster than one round change timeout");
    }
}

#[test]
fn core_realtime_qbft() {
    realtime_network("qbft", None, 4);
    realtime_network("qbft", Some(1), 4);
}

#[test]
fn core_realtime_ibft() {
    realtime_network("ibft", None, 4);
    realtime_network("ibft", Some(1), 4);
}
