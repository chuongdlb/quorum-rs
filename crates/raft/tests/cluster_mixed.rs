//! A live 3-member raft cluster of Go and Rust nodes started fresh from static-nodes.json (raft
//! ids by file order), in both leadership arrangements: leaders are killed until both a Go and a
//! Rust member have led, transactions are sent to the minter and to non-minters (forwarding over
//! eth p2p), and every live member must hold the same chain.

mod common;

use common::cluster::*;
use common::*;

struct Cluster {
    specs: Vec<Spec>,
    members: Vec<Option<Member>>,
    /// `--raftjoinexisting` value of each member (0 for a voter at start), so a hung Go
    /// member can be restarted from its own datadir in the same role.
    joins: Vec<u16>,
    /// declared after `members`: the processes are killed before the directory is removed
    work: Scratch,
    nonce: u64,
    tag: String,
}

fn spec_pk(spec: &Spec) -> String {
    let k = quorum_crypto::from_ecdsa_pub(&spec.key.public_key());
    hex_enc(&k[1..])
}

impl Drop for Cluster {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert_no_go_hang(&self.tag);
        }
    }
}

fn start_member(spec: &Spec, go: bool, join: u16, work: &std::path::Path) -> Member {
    if go || all_go() {
        Member::Go(start_go(spec, join, work))
    } else {
        Member::Rust(start_rust(spec, join, work))
    }
}

impl Cluster {
    fn new(kinds: &[bool], tag: &str) -> Cluster {
        let work = scratch(tag);
        println!("[{tag}] work dir {}", work.display());
        let specs: Vec<Spec> = (0..kinds.len()).map(|i| new_spec(&work, &format!("n{}", i + 1))).collect();
        let refs: Vec<&Spec> = specs.iter().collect();
        write_static_nodes(&specs, &refs);
        let mut members = Vec::new();
        for (i, go) in kinds.iter().enumerate() {
            members.push(Some(start_member(&specs[i], *go, 0, &work)));
        }
        Cluster { specs, members, joins: vec![0; kinds.len()], work, nonce: 0, tag: tag.to_string() }
    }

    /// Adds a member that joins the running cluster (`--raftjoinexisting id`): the datadir has no
    /// static-nodes.json.
    fn add_member(&mut self, go: bool, id: u16) -> usize {
        let spec = new_spec(&self.work, &format!("n{}", id));
        let m = start_member(&spec, go, id, &self.work);
        self.specs.push(spec);
        self.members.push(Some(m));
        self.joins.push(id);
        self.members.len() - 1
    }

    /// Kills member `i` and starts it again from its own datadir.
    /// One transaction to the minter, without waiting for the other members.
    fn mint_no_wait(&mut self, leader: usize) {
        let before = self.members[leader].as_ref().unwrap().head();
        let raw = signed_tx(self.nonce, 0x70 + (self.nonce % 10) as u8);
        self.nonce += 1;
        self.members[leader].as_ref().unwrap().send_raw(&raw);
        wait_for("a block carrying the transaction", 60, || (self.members[leader].as_ref().unwrap().head() > before).then_some(()));
    }

    fn restart(&mut self, i: usize, go: bool) {
        self.members[i].as_mut().unwrap().kill();
        self.members[i] = None;
        let spec = self.specs[i].clone();
        self.members[i] = Some(start_member(&spec, go, 0, &self.work));
    }

    /// The learner's static-nodes.json as the interop harness writes it: the three voters and
    /// itself, so it dials the voters as soon as its p2p server starts.
    fn learner_static_nodes(&self, spec: &Spec) {
        let mut all: Vec<&Spec> = self.specs.iter().collect();
        all.push(spec);
        write_static_nodes(std::slice::from_ref(spec), &all);
    }

    fn live(&self) -> Vec<&Member> {
        self.members.iter().flatten().collect()
    }

    /// The members that report themselves as the minter (`raft_leader` equals their own enode).
    /// `raft_leader` only takes `pm.mu.RLock` once (Go's `LeaderAddress`), so unlike
    /// `raft_role` it can never deadlock against a Go writer waiting on `pm.mu.Lock`.
    fn self_minters(&self) -> Vec<usize> {
        let mut minters = Vec::new();
        for (i, m) in self.members.iter().enumerate() {
            if let Some(m) = m {
                let own = spec_pk(&self.specs[i]);
                if m.leader().as_deref() == Some(own.as_str()) {
                    minters.push(i);
                }
            }
        }
        minters
    }

    fn single_self_minter(&self) -> Option<usize> {
        let minters = self.self_minters();
        (minters.len() == 1).then(|| minters[0])
    }

    /// The index of the single minter among the live members once all of them agree on it.
    fn single_agreed_leader(&self) -> Option<usize> {
        let l = self.single_self_minter()?;
        let pk = spec_pk(&self.specs[l]);
        for m in self.live() {
            if m.leader().as_deref() != Some(pk.as_str()) {
                return None;
            }
        }
        Some(l)
    }

    fn wait_leader(&self) -> usize {
        wait_for("a single agreed leader", 90, || self.single_agreed_leader())
    }

    /// Restarts a Go member that stopped answering an RPC (Go's `NodeInfo` takes
    /// `pm.mu.RLock` and then calls `isVerifierNode`/`isLearnerNode`, which take it again;
    /// when a writer is waiting, `sync.RWMutex` blocks the second RLock for ever). Handled
    /// like a Go member hung at start: SIGQUIT dump, count it, start it again from its datadir.
    fn recover_go_member(&mut self, i: usize) {
        let join = self.joins[i];
        let spec = self.specs[i].clone();
        if let Some(Member::Go(g)) = self.members[i].as_mut() {
            dump_go_stacks_pub(g);
            g.kill();
        }
        note_go_mid_hang();
        self.members[i] = Some(start_member(&spec, true, join, &self.work));
    }

    /// A Go member's RPC, with the hung-Go recovery: a call that gets no answer in 6 s is
    /// dumped (SIGQUIT) and the member is restarted, then the call is retried within the old
    /// 120 s limit. Healthy calls take the normal path.
    fn go_call(&mut self, i: usize, method: &str, params: serde_json::Value) -> serde_json::Value {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let port = self.members[i].as_ref().unwrap().spec().http;
            match rpc_call_once(port, method, params.clone(), 6) {
                Ok(v) => return v,
                Err(e) if is_rpc_timeout(&e) && std::time::Instant::now() < end => {
                    println!("[hang] Go member {} ({method} on port {port}): {e}; restarting it", i + 1);
                    self.recover_go_member(i);
                }
                Err(e) => panic!("{method} on port {port}: {e}"),
            }
        }
    }

    /// A member's `raft_role`. For a Go member in a mixed cluster the role is read from a
    /// Rust member's `raft_cluster` (Go's `NodeInfo` is the process with the recursive-RLock
    /// deadlock; polling it during a conf/role/snapshot change is what hung the Go learner).
    fn role_of(&mut self, i: usize) -> String {
        let is_rust = matches!(self.members.get(i).and_then(|m| m.as_ref()), Some(Member::Rust(_)));
        if !is_rust && !all_go() {
            if let Some(wi) = self.members.iter().enumerate().find_map(|(j, m)| match m {
                Some(Member::Rust(_)) if j != i => Some(j),
                _ => None,
            }) {
                let list = self.members[wi].as_ref().unwrap().cluster();
                let Some(arr) = list.as_array() else { return "unknown".to_string() };
                if arr.is_empty() {
                    return "unknown".to_string();
                }
                let pk = spec_pk(&self.specs[i]);
                for e in arr {
                    if e["nodeId"].as_str() == Some(pk.as_str()) {
                        return e["role"].as_str().unwrap_or("").to_string();
                    }
                }
                return String::new(); // not in a non-empty cluster view: removed
            }
        }
        if is_rust {
            return self.members[i].as_ref().unwrap().role();
        }
        self.go_call(i, "raft_role", serde_json::json!([]))["result"].as_str().unwrap_or("").to_string()
    }

    /// A member's own `raft_cluster` size. A Go member is called directly (the assertion is
    /// about its own view), with the hung-Go recovery of `go_call`.
    fn cluster_of(&mut self, i: usize) -> usize {
        let is_rust = matches!(self.members.get(i).and_then(|m| m.as_ref()), Some(Member::Rust(_)));
        if is_rust {
            return self.members[i].as_ref().unwrap().cluster().as_array().map_or(0, |a| a.len());
        }
        self.go_call(i, "raft_cluster", serde_json::json!([]))["result"].as_array().map_or(0, |a| a.len())
    }

    /// `n` transactions, one block each, the first sent to the (non-minter) member `via`, the
    /// rest to the minter.
    fn mint(&mut self, leader: usize, via_first: usize, n: u64) {
        for i in 0..n {
            let before = self.members[leader].as_ref().unwrap().head();
            let target = if i == 0 { via_first } else { leader };
            let raw = signed_tx(self.nonce, 0x70 + (self.nonce % 10) as u8);
            self.nonce += 1;
            self.members[target].as_ref().unwrap().send_raw(&raw);
            wait_for("a block carrying the transaction", 60, || (self.members[leader].as_ref().unwrap().head() > before).then_some(()));
        }
        let live = self.live();
        wait_same_head(&live, 0, 60);
    }
}

fn run(kinds: &[bool], tag: &str) {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let mut c = Cluster::new(kinds, tag);
    let mut led_go = false;
    let mut led_rust = false;
    for round in 0..8 {
        let leader = c.wait_leader();
        let is_go = c.members[leader].as_ref().unwrap().is_go();
        println!("round {round}: leader is member {} ({})", leader + 1, if is_go { "Go" } else { "Rust" });
        if is_go {
            led_go = true;
        } else {
            led_rust = true;
        }
        // a transaction sent to a non-minter (forwarded to the minter over eth p2p) and some more
        let follower = (0..c.members.len()).find(|i| *i != leader && c.members[*i].is_some()).unwrap();
        c.mint(leader, follower, 4);
        let head = c.live()[0].head();
        println!("round {round}: head {head}");
        if led_go && (led_rust || all_go()) && round >= 1 {
            break;
        }
        // kill the leader (Go: SIGKILL), the others elect a new one, then it rejoins
        c.members[leader].as_mut().unwrap().kill();
        c.members[leader] = None;
        let new_leader = c.wait_leader();
        println!("round {round}: after killing member {}, member {} leads", leader + 1, new_leader + 1);
        c.mint(new_leader, new_leader, 2);
        let spec = c.specs[leader].clone();
        let m = start_member(&spec, kinds[leader], 0, &c.work);
        c.members[leader] = Some(m);
        let live: Vec<&Member> = c.live();
        let h = c.members[new_leader].as_ref().unwrap().head();
        wait_same_head(&live, h, 90);
        println!("round {round}: member {} restarted and caught up to {h}", leader + 1);
    }
    assert!(led_go && (led_rust || all_go()), "both a Go and a Rust member must have led (go {led_go}, rust {led_rust})");
    // a Rust member is killed and restarted from its own WAL/snapshots while the others go on
    let r = (0..kinds.len()).find(|i| !kinds[*i]).unwrap();
    c.members[r].as_mut().unwrap().kill();
    c.members[r] = None;
    let leader = c.wait_leader();
    c.mint(leader, leader, 3);
    let spec = c.specs[r].clone();
    c.members[r] = Some(start_member(&spec, false, 0, &c.work));
    let h = c.members[leader].as_ref().unwrap().head();
    let live = c.live();
    wait_same_head(&live, h, 90);
    println!("Rust member {} restarted from its own state and caught up to {h}", r + 1);
    let leader = c.wait_leader();
    c.mint(leader, r, 2);
    let live = c.live();
    let head = assert_same_chain(&live, 0);
    println!("final: {} members, head {head}", live.len());
}

#[test]
fn cluster_go_rust_go() {
    run(&[true, false, true], "cl-grg");
}

#[test]
fn cluster_rust_go_go() {
    run(&[false, true, true], "cl-rgg");
}

fn rpc_ok(m: &Member, method: &str, params: serde_json::Value) -> serde_json::Value {
    let v = m.call(method, params);
    assert!(v.get("error").is_none(), "{method}: {v}");
    v["result"].clone()
}

fn cluster_size(m: &Member) -> usize {
    m.cluster().as_array().map_or(0, |a| a.len())
}

/// A learner (Go or Rust) is added with `raft_addLearner`, started with `--raftjoinexisting`,
/// catches up (raft snapshot + sync over eth p2p), then is promoted with `raft_promoteToPeer`
/// and takes part in the quorum.
fn learner_scenario(learner_is_go: bool, tag: &str) {
    learner_scenario_with(learner_is_go, tag, false)
}

/// `start_first`: the learner process is up (and knows nothing of the cluster) before the
/// leader is told to add it, as when the leader applies the ConfChange late (interop row
/// I-RAFT under load): the learner must still connect to the others over eth p2p once the raft
/// snapshot has told it who they are.
fn learner_scenario_with(learner_is_go: bool, tag: &str, start_first: bool) {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let mut c = Cluster::new(&[true, false, true], tag);
    let leader = c.wait_leader();
    c.mint(leader, leader, 6);
    // the new member's datadir and enode first, so that the cluster can be told about it
    let spec = new_spec(&c.work, "n4");
    c.learner_static_nodes(&spec);
    let early = if start_first { Some(start_member(&spec, learner_is_go, 4, &c.work)) } else { None };
    if start_first {
        std::thread::sleep(std::time::Duration::from_secs(8));
    }
    let id = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_addLearner", serde_json::json!([spec.enode()]));
    assert_eq!(id, 4, "raft id of the new learner");
    let m = match early {
        Some(m) => m,
        None => start_member(&spec, learner_is_go, 4, &c.work),
    };
    c.specs.push(spec);
    c.members.push(Some(m));
    c.joins.push(4);
    let learner = 3;
    let leader = c.wait_leader();
    let h = c.members[leader].as_ref().unwrap().head();
    let live = c.live();
    wait_same_head(&live, h, 120);
    wait_for("the learner role", 60, || (c.role_of(learner) == "learner").then_some(()));
    let live_idx: Vec<usize> = (0..c.members.len()).filter(|i| c.members[*i].is_some()).collect();
    for i in live_idx {
        assert_eq!(c.cluster_of(i), 4, "raft_cluster on {}", c.specs[i].dir.display());
    }
    println!("learner ({}) joined at head {h}", if learner_is_go { "Go" } else { "Rust" });
    c.mint(leader, leader, 3);
    // promote
    let ok = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_promoteToPeer", serde_json::json!([4]));
    assert_eq!(ok, true);
    wait_for("the verifier role", 60, || (c.role_of(learner) == "verifier").then_some(()));
    c.mint(leader, learner, 4);
    // the promoted member counts for the quorum: with one of the three original members gone
    // (not the leader) the other three still commit
    let victim = (0..3).find(|i| *i != leader).unwrap();
    c.members[victim].as_mut().unwrap().kill();
    c.members[victim] = None;
    c.mint(leader, leader, 3);
    println!("promoted learner counted for the quorum, head {}", c.members[leader].as_ref().unwrap().head());
}

#[test]
fn learner_go_joins_and_is_promoted() {
    learner_scenario(true, "cl-lgo");
}

#[test]
fn learner_rust_joins_and_is_promoted() {
    learner_scenario(false, "cl-lrs");
}

#[test]
fn learner_rust_started_before_it_is_added() {
    learner_scenario_with(false, "cl-lrs-early", true);
}

#[test]
fn learner_go_started_before_it_is_added() {
    learner_scenario_with(true, "cl-lgo-early", true);
}

/// A follower is removed with `raft_removePeer`; the others go on, the removed one leaves the
/// cluster for good.
fn removal_scenario(remove_go: bool, tag: &str) {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let kinds = [true, false, true];
    let mut c = Cluster::new(&kinds, tag);
    // a leader that is not the member to remove
    let (leader, victim) = loop {
        let leader = c.wait_leader();
        if let Some(v) = (0..3).find(|i| *i != leader && kinds[*i] == remove_go) {
            break (leader, v);
        }
        c.restart(leader, kinds[leader]);
    };
    c.mint(leader, leader, 4);
    let victim_id = victim as u64 + 1;
    rpc_ok(c.members[leader].as_ref().unwrap(), "raft_removePeer", serde_json::json!([victim_id]));
    wait_for("the removed member to leave", 60, || (c.role_of(victim) == "").then_some(()));
    wait_for("the removed member's empty raft cluster view", 60, || (c.cluster_of(victim) == 0).then_some(()));
    assert_eq!(c.cluster_of(victim), 0, "removed member's raft_cluster");
    println!("member {} ({}) removed", victim + 1, if remove_go { "Go" } else { "Rust" });
    // the remaining two commit (both are needed)
    let survivors: Vec<usize> = (0..3).filter(|i| *i != victim).collect();
    for i in &survivors {
        let i = *i;
        wait_for("two-member cluster view", 30, || (c.cluster_of(i) == 2).then_some(()));
    }
    c.members[victim].as_mut().unwrap().kill();
    c.members[victim] = None;
    c.mint(leader, leader, 4);
}

#[test]
fn removal_of_a_go_member() {
    removal_scenario(true, "cl-rmgo");
}

#[test]
fn removal_of_a_rust_member() {
    removal_scenario(false, "cl-rmrs");
}

/// A member that was down while the cluster minted more than 250 blocks (a raft snapshot was
/// taken and the log compacted) catches up through the snapshot and a block sync over eth p2p.
fn catchup_scenario(behind_is_go: bool, tag: &str) {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let kinds = [true, false, true];
    let mut c = Cluster::new(&kinds, tag);
    let (leader, behind) = loop {
        let leader = c.wait_leader();
        if let Some(b) = (0..3).find(|i| *i != leader && kinds[*i] == behind_is_go) {
            break (leader, b);
        }
        c.restart(leader, kinds[leader]);
    };
    c.mint(leader, leader, 3);
    c.members[behind].as_mut().unwrap().kill();
    c.members[behind] = None;
    let start = c.members[leader].as_ref().unwrap().head();
    for _ in 0..280 {
        c.mint_no_wait(leader);
    }
    let head = c.members[leader].as_ref().unwrap().head();
    println!("cluster minted {} blocks while member {} was down", head - start, behind + 1);
    assert!(head - start >= 250);
    let spec = c.specs[behind].clone();
    c.members[behind] = Some(start_member(&spec, behind_is_go, 0, &c.work));
    let live = c.live();
    wait_same_head(&live, head, 180);
    match c.members[behind].as_ref().unwrap() {
        Member::Rust(_) => {
            let si = c.members[behind].as_ref().unwrap().tst("tst_snapshotIndex");
            println!("Rust member snapshot index {si}");
            assert!(si >= 250, "the Rust member must have applied a raft snapshot");
        }
        Member::Go(g) => {
            let log = std::fs::read_to_string(&g.log).unwrap();
            assert!(log.contains("applying snapshot to raft storage"), "the Go member must have applied a raft snapshot");
            println!("Go member applied a raft snapshot");
        }
    }
    c.mint(leader, behind, 3);
}

#[test]
fn catchup_of_a_rust_member_by_snapshot_and_sync() {
    catchup_scenario(false, "cl-cur");
}

#[test]
fn catchup_of_a_go_member_by_snapshot_and_sync() {
    catchup_scenario(true, "cl-cug");
}

/// `raft_addPeer` (a voter) and `--raftjoinexisting`, with a Go and a Rust newcomer.
fn voter_scenario(joiner_is_go: bool, tag: &str) {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let mut c = Cluster::new(&[true, false, true], tag);
    let leader = c.wait_leader();
    c.mint(leader, leader, 5);
    let spec = new_spec(&c.work, "n4");
    c.learner_static_nodes(&spec);
    let id = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_addPeer", serde_json::json!([spec.enode()]));
    assert_eq!(id, 4);
    let m = start_member(&spec, joiner_is_go, 4, &c.work);
    c.specs.push(spec);
    c.members.push(Some(m));
    c.joins.push(4);
    let leader = c.wait_leader();
    let h = c.members[leader].as_ref().unwrap().head();
    let live = c.live();
    wait_same_head(&live, h, 120);
    wait_for("the verifier role", 60, || matches!(c.role_of(3).as_str(), "verifier" | "minter").then_some(()));
    c.mint(leader, 3, 4);
    println!("voter ({}) joined, head {}", if joiner_is_go { "Go" } else { "Rust" }, c.members[leader].as_ref().unwrap().head());
}

#[test]
fn voter_go_joins() {
    voter_scenario(true, "cl-vgo");
}

#[test]
fn voter_rust_joins() {
    voter_scenario(false, "cl-vrs");
}

/// A machine-wide stall (as the 7.9 s fsync that hit every member in the I-RAFT run): every
/// member is stopped with SIGSTOP right after the leader accepted `raft_addLearner`, for
/// `stall_secs` seconds. Afterwards the learner must catch up (raft snapshot + eth p2p sync),
/// be promoted, and a new leader must be elected within 30 s after the leader is killed.
fn stall_learner_scenario(learner_is_go: bool, tag: &str, stall_secs: u64) {
    stall_learner_scenario_with(learner_is_go, tag, stall_secs, true)
}

/// `stall_learner`: the learner is frozen with the voters; otherwise it keeps running while the
/// voters are frozen (as in the I-RAFT run, where the voters' ConfChange apply came seconds
/// after the learner process had started and had made its start-up p2p dials).
fn stall_learner_scenario_with(learner_is_go: bool, tag: &str, stall_secs: u64, stall_learner: bool) {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let mut c = Cluster::new(&[true, false, true], tag);
    let leader = c.wait_leader();
    c.mint(leader, leader, 20);
    let spec = new_spec(&c.work, "n4");
    c.learner_static_nodes(&spec);
    let early = start_member(&spec, learner_is_go, 4, &c.work);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let id = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_addLearner", serde_json::json!([spec.enode()]));
    assert_eq!(id, 4);
    // stall everybody (the learner too) for a few seconds
    for m in c.live() {
        m.pause();
    }
    if stall_learner {
        early.pause();
    }
    std::thread::sleep(std::time::Duration::from_secs(stall_secs));
    for m in c.live() {
        m.resume();
    }
    if stall_learner {
        early.resume();
    }
    println!("[{tag}] stalled all members for {stall_secs} s");
    c.specs.push(spec);
    c.members.push(Some(early));
    c.joins.push(4);
    let learner = 3;
    let leader = c.wait_leader();
    c.mint(leader, leader, 3);
    let h = c.members[leader].as_ref().unwrap().head();
    let live = c.live();
    wait_same_head(&live, h, 120);
    println!("[{tag}] learner caught up at head {h}");
    let leader = c.wait_leader();
    let ok = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_promoteToPeer", serde_json::json!([4]));
    assert_eq!(ok, true);
    wait_for("the verifier role", 60, || (c.role_of(learner) == "verifier").then_some(()));
    // kill the leader: with four voters the other three must elect a new one in time
    let leader = c.wait_leader();
    c.members[leader].as_mut().unwrap().kill();
    c.members[leader] = None;
    let new_leader = wait_for("a new leader within 30 s", 30, || c.single_self_minter());
    c.mint(new_leader, new_leader, 3);
    let live = c.live();
    assert_same_chain(&live, 0);
    println!("[{tag}] done");
}

#[test]
fn stall_with_a_rust_learner() {
    stall_learner_scenario(false, "cl-stall-rl", 8);
}

#[test]
fn stall_with_a_go_learner() {
    stall_learner_scenario(true, "cl-stall-gl", 8);
}

/// Every member in turn (the leader first, twice) is frozen with SIGSTOP for `secs` seconds
/// while a transaction is sent to a live member; the cluster must elect a leader and agree on
/// the chain again within 30 s of the resume. With `QUORUM_CLUSTER_ALL_GO=1` this is the Go-only
/// control of the same scenario.
fn stall_members_scenario(kinds: &[bool], tag: &str, secs: u64) {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let mut c = Cluster::new(kinds, tag);
    let leader = c.wait_leader();
    c.mint(leader, leader, 10);
    let mut order: Vec<usize> = vec![usize::MAX, usize::MAX]; // MAX: the current leader
    order.extend(0..kinds.len());
    for (round, target) in order.into_iter().enumerate() {
        let leader = c.wait_leader();
        let idx = if target == usize::MAX { leader } else { target };
        let is_go = c.members[idx].as_ref().unwrap().is_go();
        c.members[idx].as_ref().unwrap().pause();
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let other = (0..kinds.len()).find(|i| *i != idx).unwrap();
        // a transaction sent to a live member while the target is frozen
        let raw = signed_tx(c.nonce, 0x77);
        c.nonce += 1;
        c.members[other].as_ref().unwrap().send_raw(&raw);
        std::thread::sleep(std::time::Duration::from_secs(1));
        c.members[idx].as_ref().unwrap().resume();
        let t = std::time::Instant::now();
        let l2 = wait_for("a single agreed leader after the stall", 30, || c.single_self_minter());
        let h = c.members[l2].as_ref().unwrap().head();
        let live = c.live();
        wait_same_head(&live, h, 30);
        println!("[{tag}] round {round}: froze member {} ({}{}) for {secs} s; leader now {} ; agreed at head {h} after {:?}", idx + 1, if is_go { "Go" } else { "Rust" }, if idx == leader { ", the leader" } else { "" }, l2 + 1, t.elapsed());
        c.mint(l2, l2, 2);
    }
    let live = c.live();
    assert_same_chain(&live, 0);
}

#[test]
fn stall_each_member_go_rust_go() {
    stall_members_scenario(&[true, false, true], "cl-stm-grg", 6);
}

#[test]
fn stall_each_member_rust_go_go() {
    stall_members_scenario(&[false, true, true], "cl-stm-rgg", 6);
}

#[test]
fn stall_voters_only_with_a_rust_learner() {
    stall_learner_scenario_with(false, "cl-stallv-rl", 8, false);
}

#[test]
fn stall_voters_only_with_a_go_learner() {
    stall_learner_scenario_with(true, "cl-stallv-gl", 8, false);
}

/// Go's `NodeInfo()` (handler.go:191) takes `pm.mu.RLock` and calls `isVerifierNode()` which takes
/// it again: with a writer waiting (`addPeer`, `handleRoleChange`) `sync.RWMutex` blocks the
/// second RLock and the member never answers `raft_role` again. This test hammers `raft_role` on
/// every member of a Go-only cluster (so no Rust code is involved) while leaders are killed and
/// restarted and a learner is added, and reports whether a member hung (SIGQUIT stack dump
/// kept in `QUORUM_HANG_DUMP_DIR` if set). It does not fail on a hang: it documents the Go
/// behaviour; `QUORUM_EXPECT_NO_GO_HANG=1` makes a hang fail it.
#[test]
fn go_only_raft_role_hammer() {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let mut c = Cluster::new(&[true, true, true], "cl-hammer");
    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();
    for i in 0..3 {
        let port = c.specs[i].http;
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || (port, rpc_hammer(port, "raft_role", &stop))));
    }
    let leader = c.wait_leader();
    c.mint(leader, leader, 5);
    for round in 0..4 {
        let leader = c.wait_leader();
        c.members[leader].as_mut().unwrap().kill();
        c.members[leader] = None;
        let l2 = c.wait_leader();
        c.mint(l2, l2, 2);
        let spec = c.specs[leader].clone();
        c.members[leader] = Some(start_member(&spec, true, 0, &c.work));
        println!("[hammer] round {round} done");
    }
    stop.store(true, Ordering::Relaxed);
    let mut hung = Vec::new();
    for t in threads {
        let (port, r) = t.join().unwrap();
        match r {
            Some(n) => println!("[hammer] member on port {port}: {n} raft_role calls answered"),
            None => hung.push(port),
        }
    }
    println!("[hammer] hung members: {hung:?}");
    for port in &hung {
        for m in c.members.iter_mut().flatten() {
            if m.spec().http == *port {
                if let Member::Go(g) = m {
                    println!("[hammer] SIGQUIT dump of the member on port {port}:");
                    dump_go_stacks_pub(g);
                }
            }
        }
    }
    if std::env::var("QUORUM_EXPECT_NO_GO_HANG").map(|v| v == "1").unwrap_or(false) {
        assert!(hung.is_empty(), "a Go member hung on raft_role");
    }
}
