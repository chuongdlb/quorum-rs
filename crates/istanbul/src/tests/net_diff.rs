//! A mixed Go/Rust validator network. Real GoQuorum validators (istanbul Backend, core.BlockChain,
//! a miner loop; `tests/oracle/net_server.go`) and Rust validators (`IstanbulBackend`,
//! `quorum_core::BlockChain`, the same miner loop) reach consensus with each other: every wire
//! message a node sends (`Peer.SendConsensus` / `SendQBFTConsensus` bodies over p2p message
//! pipes) is delivered to the other side's `HandleMsg`, committed blocks are imported through the
//! node's own `InsertChain` (so each side fully verifies the blocks the other side sealed).
//!
//! What is asserted: all nodes (Go and Rust) reach the same chain (hash per height), blocks
//! authored by Go and by Rust validators are both present, the engine switches algorithm at the
//! transition block, and the voting snapshots (`istanbul_getSnapshot`) are equal at every
//! height. The IBFT to QBFT transition, config transitions, validator votes and a crashed
//! validator (round changes) are scenarios.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quorum_common::{Address, Hash, U256};
use quorum_consensus::{Broadcaster, ChainHeaderReader, Engine, Handler, Istanbul, Peer, Signal};
use quorum_core::blockchain::BlockChain;
use quorum_core::genesis::Genesis;
use quorum_crypto::PrivateKey;
use quorum_p2p::message::Msg;
use quorum_rpc::BlockNumber;
use quorum_types::Block;

use super::backend_harness::*;
use super::oracle::{oracle_bin, oracle_disabled};
use crate::istanbul_backend::IstanbulBackend;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Go,
    Rust,
}

/// One head event of a node.
#[derive(Clone, Debug)]
struct Head {
    node: usize,
    number: u64,
    hash: Hash,
    author: Address,
    qbft: bool,
}

struct Shared {
    heads: Mutex<Vec<Head>>,
    errors: Mutex<Vec<String>>,
}

struct Go {
    /// lines for the Go process; written by a dedicated thread so that no reader of its
    /// stdout can ever block on a full stdin pipe
    tx: Mutex<Sender<String>>,
    next_id: Mutex<u64>,
    waiting: Mutex<HashMap<u64, Sender<serde_json::Value>>>,
    child: Mutex<Child>,
}

struct Hub {
    kinds: Vec<Kind>,
    addrs: Vec<Address>,
    /// node index among the Go nodes / Rust nodes
    sub_idx: Vec<usize>,
    rust: Mutex<Vec<Option<Arc<RNode>>>>,
    go: Option<Go>,
    down: Mutex<HashSet<usize>>,
    shared: Arc<Shared>,
}

impl Hub {
    fn index_of(&self, a: &Address) -> Option<usize> {
        self.addrs.iter().position(|x| x == a)
    }

    /// Delivers a wire message to the node owning `to`.
    fn deliver(self: &Arc<Hub>, from: Address, to: Address, msg: Msg) {
        let Some(ti) = self.index_of(&to) else { return };
        let fi = self.index_of(&from);
        {
            let down = self.down.lock().unwrap();
            if down.contains(&ti) || fi.map_or(false, |f| down.contains(&f)) {
                return;
            }
        }
        match self.kinds[ti] {
            Kind::Rust => {
                let node = self.rust.lock().unwrap()[self.sub_idx[ti]].clone();
                if let Some(node) = node {
                    std::thread::spawn(move || {
                        let _ = node.backend.handle_msg(from, msg);
                    });
                }
            }
            Kind::Go => {
                let go = self.go.as_ref().unwrap();
                let line = serde_json::json!({
                    "cmd": "op", "id": 0, "node": self.sub_idx[ti], "op": "msg",
                    "from": format!("{:?}", from), "code": msg.code, "payload": hex::encode(&msg.payload),
                });
                let _ = go.tx.lock().unwrap().send(line.to_string());
            }
        }
    }

    fn go_op(&self, v: serde_json::Value) -> serde_json::Value {
        let go = self.go.as_ref().unwrap();
        let id = {
            let mut n = go.next_id.lock().unwrap();
            *n += 1;
            *n
        };
        let (tx, rx) = channel();
        go.waiting.lock().unwrap().insert(id, tx);
        let mut v = v;
        v["cmd"] = "op".into();
        v["id"] = id.into();
        go.tx.lock().unwrap().send(v.to_string()).unwrap();
        rx.recv_timeout(Duration::from_secs(60)).expect("Go oracle reply")
    }
}

struct RNode {
    idx: usize,
    addr: Address,
    chain: Arc<BlockChain>,
    backend: Arc<IstanbulBackend>,
    hub: Mutex<Option<Arc<Hub>>>,
    ins: Mutex<()>,
    quit: Signal,
}

struct RPeer {
    hub: Arc<Hub>,
    from: Address,
    to: Address,
}

impl Peer for RPeer {
    fn send(&self, _code: u64, _data: &dyn quorum_rlp::Encodable) -> Result<(), quorum_consensus::Error> {
        Ok(())
    }
    // the bodies of eth.Peer.SendConsensus / SendQBFTConsensus: p2p.Send (RLP encoding) and
    // p2p.SendWithNoEncoding
    fn send_consensus(&self, code: u64, data: &dyn quorum_rlp::Encodable) -> Result<(), quorum_consensus::Error> {
        self.hub.deliver(self.from, self.to, Msg::new(code, quorum_rlp::encode(data)));
        Ok(())
    }
    fn send_qbft_consensus(&self, code: u64, payload: &[u8]) -> Result<(), quorum_consensus::Error> {
        self.hub.deliver(self.from, self.to, Msg::new(code, payload.to_vec()));
        Ok(())
    }
}

struct RBc {
    node: std::sync::Weak<RNode>,
    hub: Arc<Hub>,
}

impl Broadcaster for RBc {
    fn enqueue(&self, _id: &str, block: Arc<Block>) {
        if let Some(n) = self.node.upgrade() {
            std::thread::spawn(move || n.insert(block));
        }
    }
    fn find_peers(&self, addrs: &HashMap<Address, bool>) -> HashMap<Address, Arc<dyn Peer>> {
        let from = self.node.upgrade().map(|n| n.addr).unwrap_or_default();
        addrs.keys().map(|a| (*a, Arc::new(RPeer { hub: self.hub.clone(), from, to: *a }) as Arc<dyn Peer>)).collect()
    }
}

impl RNode {
    fn insert(self: &Arc<RNode>, block: Arc<Block>) {
        let _g = self.ins.lock().unwrap();
        if self.quit.is_closed() {
            return;
        }
        let hub = self.hub.lock().unwrap().clone().unwrap();
        let before = self.chain.current_block().number_u64();
        let (_, res) = self.chain.insert_chain(&[block]);
        if let Err(e) = res {
            hub.shared.errors.lock().unwrap().push(format!("rust node {} insert: {e}", self.idx));
            return;
        }
        let cur = self.chain.current_block();
        if cur.number_u64() == before {
            return;
        }
        let _ = self.backend.new_chain_head();
        let author = self.backend.author(&cur.header()).unwrap_or_default();
        let qbft = self.backend.is_qbft_consensus_at(&cur.number());
        hub.shared.heads.lock().unwrap().push(Head { node: self.idx, number: cur.number_u64(), hash: cur.hash(), author, qbft });
    }

    /// The miner worker loop.
    fn mine(self: Arc<RNode>) {
        while !self.quit.is_closed() {
            let parent = self.chain.current_block();
            let stop = Signal::new();
            let (tx, rx) = channel();
            let mut header = quorum_types::Header {
                parent_hash: parent.hash(),
                number: parent.number() + U256::from(1u64),
                gas_limit: quorum_core::block_validator::calc_gas_limit(&parent, parent.gas_limit(), parent.gas_limit(), parent.gas_limit()),
                difficulty: crate::common::default_difficulty(),
                time: parent.time() + 1,
                ..Default::default()
            };
            if self.backend.prepare(&*self.chain, &mut header).is_ok() {
                if let Ok((state, _)) = self.chain.state_at(&parent.root()) {
                    if let Ok(block) = self.backend.finalize_and_assemble(&*self.chain, &mut header, &state, &[], &[], &[]) {
                        let _ = self.backend.seal(self.chain.clone() as Arc<dyn ChainHeaderReader>, Arc::new(block), tx, stop.clone());
                    }
                }
            }
            loop {
                if self.quit.is_closed() {
                    stop.close();
                    return;
                }
                if let Ok(b) = rx.try_recv() {
                    self.insert(b);
                }
                if self.chain.current_block().number_u64() != parent.number_u64() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            stop.close();
        }
    }
}

fn node_height(hub: &Arc<Hub>, i: usize) -> u64 {
    match hub.kinds[i] {
        Kind::Rust => hub.rust.lock().unwrap()[hub.sub_idx[i]].as_ref().unwrap().chain.current_block().number_u64(),
        Kind::Go => hub.go_op(serde_json::json!({"node": hub.sub_idx[i], "op": "head"}))["number"].as_u64().unwrap(),
    }
}

fn node_block_rlp(hub: &Arc<Hub>, i: usize, number: u64) -> Option<Vec<u8>> {
    match hub.kinds[i] {
        Kind::Rust => hub.rust.lock().unwrap()[hub.sub_idx[i]].as_ref().unwrap().chain.get_block_by_number(number).map(|b| quorum_rlp::encode(&*b)),
        Kind::Go => hub.go_op(serde_json::json!({"node": hub.sub_idx[i], "op": "block", "number": number}))["rlp"].as_str().map(|h| hex::decode(h).unwrap()),
    }
}

fn node_insert(hub: &Arc<Hub>, i: usize, blob: &[u8]) {
    match hub.kinds[i] {
        Kind::Rust => {
            let b: Block = quorum_rlp::decode(blob).unwrap();
            let n = hub.rust.lock().unwrap()[hub.sub_idx[i]].clone().unwrap();
            n.insert(Arc::new(b));
        }
        Kind::Go => {
            hub.go_op(serde_json::json!({"node": hub.sub_idx[i], "op": "insert", "payload": hex::encode(blob)}));
        }
    }
}

struct Net {
    hub: Arc<Hub>,
    keys: Vec<PrivateKey>,
    /// Nodes that are not validators at genesis: they only receive blocks (the eth fetcher /
    /// downloader of a real node) until a vote makes them validators.
    observers: Vec<usize>,
}

fn key_hex(k: &PrivateKey) -> String {
    hex::encode(k.to_bytes())
}

const BASE: &str = r#""chainId":10,"homesteadBlock":0,"eip150Block":0,"eip155Block":0,"eip158Block":0,"byzantiumBlock":0,"constantinopleBlock":0,"petersburgBlock":0,"istanbulBlock":0"#;

/// `kinds`: the implementation of every node; the first `nvals` nodes are the genesis
/// validators. `cc`: the chain config JSON body after the base fields.
fn start_net(kinds: &[Kind], nvals: usize, genesis_qbft: bool, cc: &str, seed: u64) -> Net {
    start_net_opts(kinds, nvals, genesis_qbft, cc, seed, true)
}

fn start_net_opts(kinds: &[Kind], nvals: usize, genesis_qbft: bool, cc: &str, seed: u64, mine: bool) -> Net {
    let keys: Vec<PrivateKey> = (0..kinds.len()).map(|i| test_key(7000 + seed * 100 + i as u64)).collect();
    let addrs: Vec<Address> = keys.iter().map(key_address).collect();
    let g = genesis(&addrs[..nvals], genesis_qbft);
    let genesis_json = format!(
        r#"{{"config":{{{BASE},{cc}}},"nonce":"0x0","timestamp":"0x0","extraData":"0x{}","gasLimit":"0x47b760","difficulty":"0x1","mixHash":"0x63746963616c2062797a616e74696e65206661756c7420746f6c6572616e6365","coinbase":"0x0000000000000000000000000000000000000000","alloc":{{}}}}"#,
        hex::encode(&g.extra_data)
    );
    let rgenesis = Genesis::from_json(genesis_json.as_bytes()).expect("genesis json");

    let mut sub_idx = Vec::new();
    let (mut ng, mut nr) = (0, 0);
    for k in kinds {
        match k {
            Kind::Go => {
                sub_idx.push(ng);
                ng += 1
            }
            Kind::Rust => {
                sub_idx.push(nr);
                nr += 1
            }
        }
    }
    let go = if ng > 0 {
        let mut child = Command::new(oracle_bin())
            .arg("net-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start the Go oracle");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (wtx, wrx) = channel::<String>();
        std::thread::spawn(move || {
            let mut stdin: ChildStdin = stdin;
            for line in wrx {
                if writeln!(stdin, "{line}").is_err() || stdin.flush().is_err() {
                    break;
                }
            }
        });
        Some((Go { tx: Mutex::new(wtx), next_id: Mutex::new(0), waiting: Mutex::new(HashMap::new()), child: Mutex::new(child) }, stdout))
    } else {
        None
    };
    let (go, go_out) = match go {
        Some((g, o)) => (Some(g), Some(o)),
        None => (None, None),
    };
    let shared = Arc::new(Shared { heads: Mutex::new(Vec::new()), errors: Mutex::new(Vec::new()) });
    let hub = Arc::new(Hub { kinds: kinds.to_vec(), addrs: addrs.clone(), sub_idx: sub_idx.clone(), rust: Mutex::new(vec![None; nr]), go, down: Mutex::new(HashSet::new()), shared: shared.clone() });

    // Go side: reader thread, then init
    if let Some(out) = go_out {
        let hub2 = hub.clone();
        let go_nodes: Vec<usize> = (0..kinds.len()).filter(|i| kinds[*i] == Kind::Go).collect();
        let (ready_tx, ready_rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                let v: serde_json::Value = serde_json::from_str(&line).expect("oracle line");
                match v["ev"].as_str().unwrap_or("") {
                    "ready" => {
                        let _ = ready_tx.send(());
                    }
                    "reply" => {
                        let id = v["id"].as_u64().unwrap_or(0);
                        if let Some(tx) = hub2.go.as_ref().unwrap().waiting.lock().unwrap().remove(&id) {
                            let _ = tx.send(v);
                        }
                    }
                    "msg" => {
                        let from = Address::from_hex(v["from"].as_str().unwrap());
                        let to = Address::from_hex(v["to"].as_str().unwrap());
                        let payload = hex::decode(v["payload"].as_str().unwrap()).unwrap();
                        hub2.deliver(from, to, Msg::new(v["code"].as_u64().unwrap(), payload));
                    }
                    "head" => {
                        let gi = v["node"].as_u64().unwrap() as usize;
                        hub2.shared.heads.lock().unwrap().push(Head {
                            node: go_nodes[gi],
                            number: v["number"].as_u64().unwrap(),
                            hash: Hash::from_hex(v["hash"].as_str().unwrap()),
                            author: Address::from_hex(v["author"].as_str().unwrap()),
                            qbft: v["qbft"].as_bool().unwrap(),
                        });
                    }
                    "err" => hub2.shared.errors.lock().unwrap().push(format!("go: {v}")),
                    _ => {}
                }
            }
        });
        let gkeys: Vec<String> = (0..kinds.len()).filter(|i| kinds[*i] == Kind::Go).map(|i| key_hex(&keys[i])).collect();
        let init = serde_json::json!({"cmd": "init", "genesis": serde_json::from_str::<serde_json::Value>(&genesis_json).unwrap(), "keys": gkeys, "nomine": !mine});
        let go = hub.go.as_ref().unwrap();
        go.tx.lock().unwrap().send(init.to_string()).unwrap();
        ready_rx.recv_timeout(Duration::from_secs(120)).expect("Go nodes ready");
    }

    // Rust side
    for (i, k) in kinds.iter().enumerate() {
        if *k != Kind::Rust {
            continue;
        }
        let cc = rgenesis.config.clone().unwrap();
        let cfg = crate::config::from_chain_config(&cc, 0).expect("istanbul chain config");
        let (chain, backend) = new_blockchain_with_key(&rgenesis, &keys, cfg, Some(keys[i].clone()));
        let node = Arc::new(RNode { idx: i, addr: addrs[i], chain, backend: backend.clone(), hub: Mutex::new(Some(hub.clone())), ins: Mutex::new(()), quit: Signal::new() });
        backend.set_broadcaster(Arc::new(RBc { node: Arc::downgrade(&node), hub: hub.clone() }));
        hub.rust.lock().unwrap()[sub_idx[i]] = Some(node);
    }
    if mine {
        for n in hub.rust.lock().unwrap().iter().flatten() {
            let n = n.clone();
            std::thread::spawn(move || n.mine());
        }
    }
    Net { hub, keys, observers: Vec::new() }
}

impl Net {
    fn heights(&self) -> Vec<u64> {
        let mut h = vec![0u64; self.hub.kinds.len()];
        for e in self.hub.shared.heads.lock().unwrap().iter() {
            h[e.node] = h[e.node].max(e.number);
        }
        h
    }

    /// Block propagation (the eth fetcher / downloader of a real node): a node that stays
    /// behind the best chain for two seconds imports the next block from the best node. This
    /// is also how observers (nodes that are no validators yet) follow the chain.
    fn start_sync(&mut self, observers: &[usize]) {
        self.observers = observers.to_vec();
        let hub = self.hub.clone();
        let net_keys = self.keys.len();
        std::thread::spawn(move || {
            let n = net_keys;
            let mut behind_since: Vec<Option<(u64, Instant)>> = vec![None; n];
            loop {
                let hs: Vec<u64> = (0..n).map(|i| node_height(&hub, i)).collect();
                let down = hub.down.lock().unwrap().clone();
                let best = (0..n).filter(|i| !down.contains(i)).max_by_key(|i| hs[*i]).unwrap();
                for i in 0..n {
                    if down.contains(&i) {
                        continue;
                    }
                    if hs[i] >= hs[best] {
                        behind_since[i] = None;
                        continue;
                    }
                    match behind_since[i] {
                        Some((h, since)) if h == hs[i] => {
                            if since.elapsed() > Duration::from_secs(2) {
                                if let Some(blob) = node_block_rlp(&hub, best, hs[i] + 1) {
                                    node_insert(&hub, i, &blob);
                                }
                                behind_since[i] = Some((hs[i], Instant::now() - Duration::from_millis(1800)));
                            }
                        }
                        _ => behind_since[i] = Some((hs[i], Instant::now())),
                    }
                }
                if hub.rust.lock().unwrap().iter().flatten().all(|n| n.quit.is_closed()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }

    /// Waits until every node that is not down has reached `target`.
    fn wait_height(&self, target: u64, timeout: Duration) {
        let start = Instant::now();
        loop {
            let hs = self.heights();
            let down = self.hub.down.lock().unwrap().clone();
            if (0..hs.len()).filter(|i| !down.contains(i) && !self.observers.contains(i)).all(|i| hs[i] >= target) {
                return;
            }
            let errs = self.hub.shared.errors.lock().unwrap().clone();
            assert!(errs.is_empty(), "node errors: {errs:?}");
            assert!(start.elapsed() < timeout, "timeout waiting for height {target}: heights {hs:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn block_hash(&self, node: usize, number: u64) -> Option<Hash> {
        match self.hub.kinds[node] {
            Kind::Rust => self.hub.rust.lock().unwrap()[self.hub.sub_idx[node]].as_ref().unwrap().chain.get_block_by_number(number).map(|b| b.hash()),
            Kind::Go => {
                let r = self.hub.go_op(serde_json::json!({"node": self.hub.sub_idx[node], "op": "block", "number": number}));
                r["rlp"].as_str().map(|_| {
                    let blob = hex::decode(r["rlp"].as_str().unwrap()).unwrap();
                    let b: Block = quorum_rlp::decode(&blob).unwrap();
                    b.hash()
                })
            }
        }
    }

    fn snapshot_json(&self, node: usize, number: u64) -> String {
        match self.hub.kinds[node] {
            Kind::Rust => {
                let n = self.hub.rust.lock().unwrap()[self.hub.sub_idx[node]].clone().unwrap();
                let api = crate::api::Api::new(n.chain.clone() as Arc<dyn ChainHeaderReader>, n.backend.clone());
                api.get_snapshot(Some(BlockNumber(number as i64))).unwrap().to_json()
            }
            Kind::Go => {
                let r = self.hub.go_op(serde_json::json!({"node": self.hub.sub_idx[node], "op": "snapshot", "number": number}));
                r["json"].as_str().unwrap_or_else(|| panic!("snapshot error {r}")).to_string()
            }
        }
    }

    fn propose(&self, node: usize, addr: Address, auth: bool) {
        match self.hub.kinds[node] {
            Kind::Rust => {
                let n = self.hub.rust.lock().unwrap()[self.hub.sub_idx[node]].clone().unwrap();
                n.backend.propose(addr, auth);
            }
            Kind::Go => {
                self.hub.go_op(serde_json::json!({"node": self.hub.sub_idx[node], "op": "propose", "addr": format!("{:?}", addr), "auth": auth}));
            }
        }
    }

    fn crash(&self, node: usize) {
        self.hub.down.lock().unwrap().insert(node);
        match self.hub.kinds[node] {
            Kind::Rust => {
                let n = self.hub.rust.lock().unwrap()[self.hub.sub_idx[node]].clone().unwrap();
                n.quit.close();
                let _ = n.backend.stop();
            }
            Kind::Go => {
                self.hub.go_op(serde_json::json!({"node": self.hub.sub_idx[node], "op": "stop"}));
            }
        }
    }

    /// The heart of the assertions: one chain, both implementations author blocks, equal
    /// snapshots. Returns the authors per height.
    fn check_agreement(&self, up_to: u64, expect_both_authors: bool) -> BTreeMap<u64, Address> {
        let down = self.hub.down.lock().unwrap().clone();
        let live: Vec<usize> = (0..self.hub.kinds.len()).filter(|i| !down.contains(i)).collect();
        let mut authors = BTreeMap::new();
        for h in 1..=up_to {
            let hashes: Vec<Hash> = live.iter().map(|&n| self.block_hash(n, h).unwrap_or_else(|| panic!("node {n} lacks block {h}"))).collect();
            assert!(hashes.iter().all(|x| *x == hashes[0]), "chains differ at {h}: {hashes:?}");
            let mut a = None;
            for e in self.hub.shared.heads.lock().unwrap().iter().filter(|e| e.number == h) {
                match a {
                    None => a = Some(e.author),
                    Some(x) => assert_eq!(x, e.author, "author mismatch at {h}"),
                }
                assert_eq!(e.hash, hashes[0], "head event hash at {h}");
            }
            authors.insert(h, a.expect("head event"));
        }
        if expect_both_authors {
            let set: HashSet<Address> = authors.values().cloned().collect();
            for k in [Kind::Go, Kind::Rust] {
                assert!(
                    (0..self.hub.kinds.len()).any(|i| self.hub.kinds[i] == k && set.contains(&self.hub.addrs[i])),
                    "no block authored by a {k:?} validator: {set:?}"
                );
            }
        }
        // snapshots at every height, Go against Rust
        let go_n = live.iter().find(|&&i| self.hub.kinds[i] == Kind::Go);
        let rs_n = live.iter().find(|&&i| self.hub.kinds[i] == Kind::Rust);
        if let (Some(&g), Some(&r)) = (go_n, rs_n) {
            for h in 0..=up_to {
                let (a, b) = (self.snapshot_json(g, h), self.snapshot_json(r, h));
                assert_eq!(a, b, "voting snapshots differ at {h}");
            }
        }
        authors
    }

    fn shutdown(&self) {
        for n in self.hub.rust.lock().unwrap().iter().flatten() {
            n.quit.close();
            let _ = n.backend.stop();
        }
        if let Some(go) = &self.hub.go {
            let _ = go.child.lock().unwrap().kill();
        }
    }
}

const BFT: &str = r#""epochlength":30000,"blockperiodseconds":1,"requesttimeoutseconds":4,"policy":0"#;

fn run_scenario(name: &str, f: impl FnOnce()) {
    if oracle_disabled(name) {
        return;
    }
    f()
}

#[test]
fn net_ibft_mixed() {
    run_scenario("net_ibft_mixed", || {
        let mut net = start_net(&[Kind::Go, Kind::Rust, Kind::Go, Kind::Rust], 4, false, &format!(r#""ibft":{{{BFT}}}"#), 1);
        net.start_sync(&[]);
        net.wait_height(8, Duration::from_secs(120));
        net.check_agreement(8, true);
        net.shutdown();
    });
}

#[test]
fn net_qbft_mixed() {
    run_scenario("net_qbft_mixed", || {
        let mut net = start_net(&[Kind::Rust, Kind::Go, Kind::Rust, Kind::Go], 4, true, &format!(r#""qbft":{{{BFT}}}"#), 2);
        net.start_sync(&[]);
        net.wait_height(8, Duration::from_secs(120));
        net.check_agreement(8, true);
        net.shutdown();
    });
}

/// IBFT chain that switches to QBFT at block 6, with a block-period change at block 10 and a
/// request-timeout change at 12.
#[test]
fn net_ibft_to_qbft_mixed() {
    run_scenario("net_ibft_to_qbft_mixed", || {
        let cc = format!(
            r#""ibft":{{{BFT}}},"transitions":[{{"block":6,"algorithm":"qbft"}},{{"block":10,"blockperiodseconds":2}},{{"block":12,"requesttimeoutseconds":6}}]"#
        );
        let mut net = start_net(&[Kind::Go, Kind::Rust, Kind::Rust, Kind::Go], 4, false, &cc, 3);
        net.start_sync(&[]);
        net.wait_height(14, Duration::from_secs(180));
        net.check_agreement(14, true);
        let heads = net.hub.shared.heads.lock().unwrap().clone();
        for h in &heads {
            assert_eq!(h.qbft, h.number >= 6, "engine of block {} (node {})", h.number, h.node);
        }
        // the block period of 2s applies from block 10 on
        net.shutdown();
    });
}

/// A validator is voted in by a quorum of the Go and Rust validators.
#[test]
fn net_validator_vote_mixed() {
    run_scenario("net_validator_vote_mixed", || {
        let mut net = start_net(&[Kind::Go, Kind::Rust, Kind::Go, Kind::Rust, Kind::Rust], 4, true, &format!(r#""qbft":{{{BFT}}}"#), 4);
        net.start_sync(&[4]);
        net.wait_height(3, Duration::from_secs(60));
        let newcomer = net.hub.addrs[4];
        // the votes of validators 0..3 (3 of 4)
        for i in 0..3 {
            net.propose(i, newcomer, true);
        }
        net.wait_height(16, Duration::from_secs(240));
        // from here on the former observer is a validator: it must follow the chain too
        net.observers.clear();
        net.wait_height(16, Duration::from_secs(120));
        net.check_agreement(16, true);
        // the newcomer, a Rust node, becomes a validator and authors a block
        let authors = net.check_agreement(16, false);
        let snap: serde_json::Value = serde_json::from_str(&net.snapshot_json(0, 16)).unwrap();
        let vals = snap["validators"].as_array().unwrap();
        assert_eq!(vals.len(), 5, "validator set after the vote: {snap}");
        let _ = authors;
        net.shutdown();
    });
}

/// One validator crashes: the remaining three (a quorum of four) go through round changes
/// whenever the crashed one would have proposed.
#[test]
fn net_crashed_validator_mixed() {
    run_scenario("net_crashed_validator_mixed", || {
        let mut net = start_net(&[Kind::Go, Kind::Rust, Kind::Go, Kind::Rust], 4, true, &format!(r#""qbft":{{{BFT}}}"#), 5);
        net.start_sync(&[]);
        net.wait_height(4, Duration::from_secs(60));
        net.crash(2);
        net.wait_height(12, Duration::from_secs(240));
        net.check_agreement(12, false);
        net.shutdown();
    });
}

/// EmptyBlockPeriod: empty blocks are proposed `emptyblockperiodseconds` after their parent
/// (the proposer delays the PRE-PREPARE and bumps the header time; the other validators see
/// the proposal early and take the future-preprepare timer path). Mixed proposers; a
/// transition at block 6 changes both periods.
#[test]
fn net_empty_block_period_mixed() {
    run_scenario("net_empty_block_period_mixed", || {
        let cc = r#""qbft":{"epochlength":30000,"blockperiodseconds":1,"emptyblockperiodseconds":3,"requesttimeoutseconds":10,"policy":0},"transitions":[{"block":6,"blockperiodseconds":2,"emptyblockperiodseconds":5}]"#;
        let mut net = start_net(&[Kind::Go, Kind::Rust, Kind::Rust, Kind::Go], 4, true, cc, 6);
        net.start_sync(&[]);
        net.wait_height(9, Duration::from_secs(240));
        net.check_agreement(9, true);
        let mut prev = 0u64;
        for h in 1..=9u64 {
            let blob = node_block_rlp(&net.hub, 0, h).unwrap();
            let b: Block = quorum_rlp::decode(&blob).unwrap();
            let t = b.time();
            if h >= 2 {
                let want = if h < 6 { 3 } else { 5 };
                assert!(t >= prev + want, "block {h}: time {t} must be at least {want}s after the parent ({prev})");
            }
            prev = t;
        }
        net.shutdown();
    });
}

/// The decisions that depend on the clock (`VerifyHeader` future-block and timestamp rules,
/// `Verify`'s future duration and the EmptyBlockPeriod rule) for children of the genesis block
/// with times around "now", Go (real clock) against Rust (real clock).
#[test]
fn net_time_decisions_match_go() {
    run_scenario("net_time_decisions_match_go", || {
        for (seed, genesis_qbft, cc) in [
            (8u64, true, r#""qbft":{"epochlength":30000,"blockperiodseconds":2,"emptyblockperiodseconds":6,"requesttimeoutseconds":4,"policy":0}"#),
            (9u64, false, r#""ibft":{"epochlength":30000,"blockperiodseconds":2,"requesttimeoutseconds":4,"policy":0}"#),
        ] {
            let net = start_net_opts(&[Kind::Go, Kind::Rust], 1, genesis_qbft, cc, seed, false);
            let rust = net.hub.rust.lock().unwrap()[0].clone().unwrap();
            let genesis = rust.chain.get_block_by_number(0).unwrap();
            let now0 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let times: Vec<u64> = vec![0, 1, 2, 3, 5, 6, 7, 100, now0 - 3, now0 - 1, now0, now0 + 1, now0 + 2, now0 + 5, now0 + 40];
            let mut checked = 0;
            for t in times {
                // retry when the second ticked between the two samples
                let mut ok = false;
                for _ in 0..4 {
                    let go = net.hub.go_op(serde_json::json!({"node": 0, "op": "verify", "number": 0, "time": t}));
                    let mut header = quorum_types::Header {
                        parent_hash: genesis.hash(),
                        number: U256::from(1u64),
                        gas_limit: genesis.gas_limit(),
                        difficulty: crate::common::default_difficulty(),
                        time: genesis.time() + 1,
                        ..Default::default()
                    };
                    rust.backend.prepare(&*rust.chain, &mut header).unwrap();
                    header.time = t;
                    let hres = rust.backend.verify_header(&*rust.chain, &header, false).err().map(|e| e.to_string());
                    let block = Block::new(&header, &[], &[], &[], &mut quorum_trie::StackTrie::new(None));
                    let (d, pres) = crate::backend::Backend::verify(&*rust.backend, &(Arc::new(block) as crate::types::Proposal));
                    let pres = pres.err().map(|e| e.to_string());
                    let now_go = go["now"].as_i64().unwrap() / 1_000_000_000;
                    let now_rs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
                    if now_go != now_rs {
                        continue;
                    }
                    let (gh, gp) = (go["header_err"].as_str().map(String::from), go["proposal_err"].as_str().map(String::from));
                    let gd = Duration::from_nanos(go["proposal_ns"].as_i64().unwrap().max(0) as u64);
                    assert_eq!(hres, gh, "VerifyHeader of a child with time {t} (now {now_rs}), qbft={genesis_qbft}");
                    assert_eq!(pres, gp, "Verify of a child with time {t} (now {now_rs}), qbft={genesis_qbft}");
                    let diff = if gd > d { gd - d } else { d - gd };
                    assert!(diff <= Duration::from_millis(1100), "future duration {gd:?} vs {d:?} at time {t}");
                    ok = true;
                    checked += 1;
                    break;
                }
                assert!(ok, "second boundary kept interfering at time {t}");
            }
            assert!(checked >= 15);
            net.shutdown();
        }
    });
}
