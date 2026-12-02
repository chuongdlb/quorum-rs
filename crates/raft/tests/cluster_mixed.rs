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
    work: std::path::PathBuf,
    nonce: u64,
}

fn start_member(spec: &Spec, go: bool, join: u16, work: &std::path::Path) -> Member {
    if go {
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
        Cluster { specs, members, work, nonce: 0 }
    }

    /// Adds a member that joins the running cluster (`--raftjoinexisting id`): the datadir has no
    /// static-nodes.json.
    fn add_member(&mut self, go: bool, id: u16) -> usize {
        let spec = new_spec(&self.work, &format!("n{}", id));
        let m = start_member(&spec, go, id, &self.work);
        self.specs.push(spec);
        self.members.push(Some(m));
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

    fn live(&self) -> Vec<&Member> {
        self.members.iter().flatten().collect()
    }

    /// The index of the single minter among the live members once all of them agree on it.
    fn wait_leader(&self) -> usize {
        wait_for("a single agreed leader", 90, || {
            let mut minters = Vec::new();
            for (i, m) in self.members.iter().enumerate() {
                if let Some(m) = m {
                    if m.role() == "minter" {
                        minters.push(i);
                    }
                }
            }
            if minters.len() != 1 {
                return None;
            }
            let l = minters[0];
            let want = self.members[l].as_ref().unwrap().leader()?;
            let pk = {
                let k = quorum_crypto::from_ecdsa_pub(&self.specs[l].key.public_key());
                hex_enc(&k[1..])
            };
            if want != pk {
                return None;
            }
            for m in self.live() {
                if m.leader().as_deref() != Some(pk.as_str()) {
                    return None;
                }
            }
            Some(l)
        })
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
        if led_go && led_rust && round >= 1 {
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
    assert!(led_go && led_rust, "both a Go and a Rust member must have led (go {led_go}, rust {led_rust})");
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
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let mut c = Cluster::new(&[true, false, true], tag);
    let leader = c.wait_leader();
    c.mint(leader, leader, 6);
    // the new member's datadir and enode first, so that the cluster can be told about it
    let spec = new_spec(&c.work, "n4");
    let id = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_addLearner", serde_json::json!([spec.enode()]));
    assert_eq!(id, 4, "raft id of the new learner");
    let m = start_member(&spec, learner_is_go, 4, &c.work);
    c.specs.push(spec);
    c.members.push(Some(m));
    let learner = 3;
    let leader = c.wait_leader();
    let h = c.members[leader].as_ref().unwrap().head();
    let live = c.live();
    wait_same_head(&live, h, 120);
    wait_for("the learner role", 60, || (c.members[learner].as_ref().unwrap().role() == "learner").then_some(()));
    for m in c.live() {
        assert_eq!(cluster_size(m), 4, "raft_cluster on {}", m.spec().dir.display());
    }
    println!("learner ({}) joined at head {h}", if learner_is_go { "Go" } else { "Rust" });
    c.mint(leader, leader, 3);
    // promote
    let ok = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_promoteToPeer", serde_json::json!([4]));
    assert_eq!(ok, true);
    wait_for("the verifier role", 60, || (c.members[learner].as_ref().unwrap().role() == "verifier").then_some(()));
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
    wait_for("the removed member to leave", 60, || (c.members[victim].as_ref().unwrap().role() == "").then_some(()));
    let m = c.members[victim].as_ref().unwrap();
    assert_eq!(m.cluster().as_array().map_or(99, |a| a.len()), 0, "removed member's raft_cluster");
    println!("member {} ({}) removed", victim + 1, if remove_go { "Go" } else { "Rust" });
    // the remaining two commit (both are needed)
    let survivors: Vec<usize> = (0..3).filter(|i| *i != victim).collect();
    for i in &survivors {
        wait_for("two-member cluster view", 30, || (cluster_size(c.members[*i].as_ref().unwrap()) == 2).then_some(()));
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
    let id = rpc_ok(c.members[leader].as_ref().unwrap(), "raft_addPeer", serde_json::json!([spec.enode()]));
    assert_eq!(id, 4);
    let m = start_member(&spec, joiner_is_go, 4, &c.work);
    c.specs.push(spec);
    c.members.push(Some(m));
    let leader = c.wait_leader();
    let h = c.members[leader].as_ref().unwrap().head();
    let live = c.live();
    wait_same_head(&live, h, 120);
    wait_for("the verifier role", 60, || (matches!(c.members[3].as_ref().unwrap().role().as_str(), "verifier" | "minter")).then_some(()));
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
