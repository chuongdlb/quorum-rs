//! Differential test of the raft state machine against the real etcd raft (Consensys v3.3.13
//! fork) running in the Go oracle: the same script drives N RawNodes in a simulated network on
//! both sides, and the traces (every Ready, the wire bytes of every message, conf changes and
//! the state of all nodes after every command) must be identical.

mod common;

use common::*;
use quorum_raft::pb::{ConfChange, ConfChangeType, ConfState, EntryType};
use quorum_raft::raft::core::StateType;
use quorum_raft::raft::rawnode::RawNode;
use quorum_raft::raft::{Config, MemoryStorage, Peer, SnapshotStatus, Storage};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::Arc;

fn hx(b: &Option<Vec<u8>>) -> String {
    match b {
        Some(b) if !b.is_empty() => hex_enc(b),
        _ => "-".to_string(),
    }
}

fn ids_str(v: &[u64]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")
}

fn st_int(s: StateType) -> i32 {
    match s {
        StateType::Follower => 0,
        StateType::Candidate => 1,
        StateType::Leader => 2,
        StateType::PreCandidate => 3,
    }
}

struct SimNode {
    rn: RawNode,
    st: MemoryStorage,
    applied: u64,
    cs: ConfState,
    isolated: bool,
}

#[derive(Default)]
struct Sim {
    nodes: BTreeMap<u64, SimNode>,
    queue: Vec<quorum_raft::pb::Message>,
    seq: usize,
    cq: bool,
    pv: bool,
    maxsize: u64,
    maxinfl: usize,
    seed: Option<u64>,
    out: String,
}

impl Sim {
    fn config(&self, id: u64, st: &MemoryStorage) -> Config {
        let mut c = Config::new(id, 10, 1, Arc::new(st.clone()) as Arc<dyn Storage>);
        c.max_size_per_msg = self.maxsize;
        c.max_inflight_msgs = self.maxinfl;
        c.check_quorum = self.cq;
        c.pre_vote = self.pv;
        c.timeout_seed = self.seed;
        c
    }

    fn process_ready(&mut self, id: u64) {
        loop {
            let n = self.nodes.get_mut(&id).unwrap();
            if !n.rn.has_ready() {
                break;
            }
            let mut rd = n.rn.ready();
            // Go broadcasts in random map order; canonicalise across destinations
            rd.messages.sort_by_key(|m| m.to);
            let mut b = String::new();
            write!(b, "R {} soft=", id).unwrap();
            match rd.soft_state {
                None => b.push('-'),
                Some(s) => write!(b, "{}/{}", s.lead, st_int(s.raft_state)).unwrap(),
            }
            write!(b, " hard={}/{}/{} ents=[", rd.hard_state.term, rd.hard_state.vote, rd.hard_state.commit).unwrap();
            let ent = |e: &quorum_raft::pb::Entry| format!("{}:{}:{}:{}", e.index, e.term, e.typ.0, hx(&e.data));
            b.push_str(&rd.entries.iter().map(ent).collect::<Vec<_>>().join(","));
            b.push_str("] ce=[");
            b.push_str(&rd.committed_entries.iter().map(ent).collect::<Vec<_>>().join(","));
            write!(b, "] snap={}/{} rs=[", rd.snapshot.metadata.index, rd.snapshot.metadata.term).unwrap();
            b.push_str(
                &rd.read_states
                    .iter()
                    .map(|r| format!("{}:{}", r.index, if r.request_ctx.is_empty() { "-".to_string() } else { hex_enc(&r.request_ctx) }))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            write!(b, "] sync={} nmsgs={}", rd.must_sync as i32, rd.messages.len()).unwrap();
            self.out.push_str(&b);
            self.out.push('\n');
            for m in &rd.messages {
                writeln!(self.out, "M {} {}", id, hex_enc(&m.marshal())).unwrap();
            }
            let n = self.nodes.get_mut(&id).unwrap();
            // persist
            if rd.snapshot.metadata.index != 0 && n.st.apply_snapshot(rd.snapshot.clone()).is_ok() {
                if rd.snapshot.metadata.index > n.applied {
                    n.applied = rd.snapshot.metadata.index;
                }
                n.cs = rd.snapshot.metadata.conf_state.clone();
            }
            if !rd.entries.is_empty() {
                n.st.append(&rd.entries).unwrap();
            }
            if rd.hard_state.term != 0 || rd.hard_state.vote != 0 || rd.hard_state.commit != 0 {
                n.st.set_hard_state(rd.hard_state).unwrap();
            }
            // apply
            for e in &rd.committed_entries {
                n.applied = e.index;
                if e.typ == EntryType::EntryConfChange {
                    let cc = ConfChange::unmarshal(e.data.as_deref().unwrap_or(&[])).unwrap();
                    let cs = n.rn.apply_conf_change(&cc);
                    n.cs = cs.clone();
                    writeln!(
                        self.out,
                        "C {} {} {} {} {};{}",
                        id,
                        e.index,
                        cc.typ.0,
                        cc.node_id,
                        ids_str(&cs.nodes),
                        ids_str(&cs.learners)
                    )
                    .unwrap();
                }
            }
            // send
            let src_iso = n.isolated;
            for m in &rd.messages {
                match self.nodes.get(&m.to) {
                    Some(dst) if !src_iso && !dst.isolated => self.queue.push(m.clone()),
                    _ => {}
                }
            }
            self.nodes.get_mut(&id).unwrap().rn.advance(&rd);
        }
    }

    fn round(&mut self) {
        let ids: Vec<u64> = self.nodes.keys().copied().collect();
        for id in ids {
            self.process_ready(id);
        }
        let q = std::mem::take(&mut self.queue);
        for m in q {
            let (d_iso, s_iso) = match (self.nodes.get(&m.to), self.nodes.get(&m.from)) {
                (Some(d), Some(s)) => (d.isolated, s.isolated),
                _ => continue,
            };
            if d_iso || s_iso {
                continue;
            }
            let res = match self.nodes.get_mut(&m.to).unwrap().rn.step(m.clone()) {
                Ok(()) => "ok".to_string(),
                Err(e) => e.to_string(),
            };
            writeln!(self.out, "D {}->{} {} {}", m.from, m.to, m.typ.0, res).unwrap();
            if m.typ == quorum_raft::pb::MessageType::MsgSnap {
                self.nodes.get_mut(&m.from).unwrap().rn.report_snapshot(m.to, SnapshotStatus::Finish);
            }
        }
    }

    fn busy(&self) -> bool {
        !self.queue.is_empty() || self.nodes.values().any(|n| n.rn.has_ready())
    }

    fn state(&mut self) {
        for (id, n) in &self.nodes {
            let st = n.rn.status();
            let fi = n.st.first_index().unwrap();
            let li = n.st.last_index().unwrap();
            writeln!(
                self.out,
                "S {} t={} v={} c={} a={} lead={} st={} fi={} li={}",
                id,
                st.hard_state.term,
                st.hard_state.vote,
                st.hard_state.commit,
                st.applied,
                st.soft_state.lead,
                st_int(st.soft_state.raft_state),
                fi,
                li
            )
            .unwrap();
            if st.soft_state.raft_state == StateType::Leader {
                for (k, p) in &st.progress {
                    writeln!(
                        self.out,
                        "P {} {} m={} n={} s={} w={} ps={} ra={} l={}",
                        id,
                        k,
                        p.matched,
                        p.next,
                        p.state,
                        p.is_paused(),
                        p.pending_snapshot,
                        p.recent_active,
                        p.is_learner
                    )
                    .unwrap();
                }
            }
        }
    }

    fn run(&mut self, script: &str) {
        for line in script.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            writeln!(self.out, "> {}", line).unwrap();
            let f: Vec<&str> = line.split_whitespace().collect();
            let a = |i: usize| -> u64 { f[i].parse().unwrap() };
            match f[0] {
                "new" => {
                    let n = a(1);
                    self.cq = a(2) != 0;
                    self.pv = a(3) != 0;
                    self.maxsize = a(4);
                    self.maxinfl = a(5) as usize;
                    let peers: Vec<Peer> = (1..=n).map(|i| Peer { id: i, context: None }).collect();
                    for i in 1..=n {
                        let st = MemoryStorage::new();
                        let rn = RawNode::new(&self.config(i, &st), &peers);
                        self.nodes.insert(
                            i,
                            SimNode {
                                rn,
                                st,
                                applied: 0,
                                cs: ConfState { nodes: (1..=n).collect(), ..Default::default() },
                                isolated: false,
                            },
                        );
                    }
                }
                "campaign" => {
                    let r = self.nodes.get_mut(&a(1)).unwrap().rn.campaign();
                    writeln!(self.out, "E {}", e_str(r)).unwrap();
                }
                "propose" => {
                    let l = a(2) as usize;
                    let mut d = format!("d{}", self.seq);
                    self.seq += 1;
                    while d.len() < l {
                        d.push('x');
                    }
                    let r = self.nodes.get_mut(&a(1)).unwrap().rn.propose(d.into_bytes());
                    writeln!(self.out, "E {}", e_str(r)).unwrap();
                }
                "conf" => {
                    let t = match f[2] {
                        "add" => ConfChangeType::ConfChangeAddNode,
                        "learner" => ConfChangeType::ConfChangeAddLearnerNode,
                        "remove" => ConfChangeType::ConfChangeRemoveNode,
                        "update" => ConfChangeType::ConfChangeUpdateNode,
                        _ => panic!("bad conf kind"),
                    };
                    let cc = ConfChange {
                        typ: t,
                        node_id: a(3),
                        context: Some(format!("ctx{}", a(3)).into_bytes()),
                        ..Default::default()
                    };
                    let r = self.nodes.get_mut(&a(1)).unwrap().rn.propose_conf_change(&cc);
                    writeln!(self.out, "E {}", e_str(r)).unwrap();
                }
                "seed" => self.seed = Some(a(1)),
                "tickall" => {
                    for _ in 0..a(1) {
                        for n in self.nodes.values_mut() {
                            n.rn.tick();
                        }
                    }
                }
                "tickleaders" => {
                    for _ in 0..a(1) {
                        for n in self.nodes.values_mut() {
                            if n.rn.status().soft_state.raft_state == StateType::Leader {
                                n.rn.tick();
                            }
                        }
                    }
                }
                "isolate" => self.nodes.get_mut(&a(1)).unwrap().isolated = true,
                "heal" => self.nodes.get_mut(&a(1)).unwrap().isolated = false,
                "loseall" => self.queue.clear(),
                "compact" => {
                    let n = self.nodes.get_mut(&a(1)).unwrap();
                    if n.applied > 0 {
                        let cs = n.cs.clone();
                        if n.st.create_snapshot(n.applied, Some(&cs), format!("snap{}", n.applied).into_bytes()).is_ok() {
                            let _ = n.st.compact(n.applied);
                        }
                    }
                }
                "transfer" => self.nodes.get_mut(&a(1)).unwrap().rn.transfer_leader(a(2)),
                "readindex" => {
                    self.seq += 1;
                    let ctx = format!("rctx{}", self.seq).into_bytes();
                    self.nodes.get_mut(&a(1)).unwrap().rn.read_index(ctx);
                }
                "unreachable" => self.nodes.get_mut(&a(1)).unwrap().rn.report_unreachable(a(2)),
                "snapfail" => self.nodes.get_mut(&a(1)).unwrap().rn.report_snapshot(a(2), SnapshotStatus::Failure),
                "addnode" => {
                    let id = a(1);
                    let st = MemoryStorage::new();
                    let rn = RawNode::new(&self.config(id, &st), &[]);
                    self.nodes.insert(id, SimNode { rn, st, applied: 0, cs: ConfState::default(), isolated: false });
                }
                "restart" => {
                    let id = a(1);
                    let st = self.nodes[&id].st.clone();
                    let rn = RawNode::new(&self.config(id, &st), &[]);
                    let n = self.nodes.get_mut(&id).unwrap();
                    n.rn = rn;
                    n.applied = 0;
                }
                "step" => self.round(),
                "run" => {
                    let mut rounds = 0;
                    while rounds < 60 && self.busy() {
                        self.round();
                        rounds += 1;
                    }
                    writeln!(self.out, "RUN {}", rounds).unwrap();
                }
                other => panic!("unknown sim command {}", other),
            }
            self.state();
        }
    }
}

fn e_str(r: Result<(), quorum_raft::raft::RaftError>) -> String {
    match r {
        Ok(()) => "<nil>".into(),
        Err(e) => e.to_string(),
    }
}

fn rust_trace(script: &str) -> String {
    let mut sim = Sim::default();
    quiet_panics();
    SILENT.with(|c| c.set(true));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sim.run(script)));
    SILENT.with(|c| c.set(false));
    if r.is_err() {
        sim.out.push_str("PANIC\n");
    }
    sim.out
}

fn go_trace(script: &str) -> String {
    let bin = oracle_bin().expect("oracle disabled");
    let mut child = Command::new(bin).arg("raft-sim").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = script.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success(), "oracle raft-sim failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

thread_local! {
    static SILENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Panics inside a simulated scenario are expected (the Go code panics identically); every other
/// panic is reported normally.
fn quiet_panics() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |i| {
            if !SILENT.with(|c| c.get()) {
                prev(i)
            }
        }));
    });
}

fn compare(name: &str, script: &str) -> String {
    let r = rust_trace(script);
    let g = go_trace(script);
    if r != g {
        let (rl, gl): (Vec<&str>, Vec<&str>) = (r.lines().collect(), g.lines().collect());
        for i in 0..rl.len().max(gl.len()) {
            if rl.get(i) != gl.get(i) {
                let lo = i.saturating_sub(6);
                panic!(
                    "{}: traces differ at line {}\n--- context (go)\n{}\n--- go:   {:?}\n--- rust: {:?}\n--- script:\n{}",
                    name,
                    i + 1,
                    gl[lo..i.min(gl.len())].join("\n"),
                    gl.get(i),
                    rl.get(i),
                    script
                );
            }
        }
    }
    g
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Generates a random but deterministic script. Node ids are never reused after a removal.
fn gen_script(seed: u64, ops: usize) -> String {
    let mut r = Rng(seed.wrapping_mul(0x9e3779b97f4a7c15) | 1);
    let n0 = 1 + r.below(5);
    let maxsize = [0u64, 40, 120, 4096][r.below(4) as usize];
    let maxinfl = [1usize, 2, 4, 256][r.below(4) as usize];
    let mut s = String::new();
    writeln!(s, "seed {}", 1 + r.below(1 << 40)).unwrap();
    writeln!(s, "new {} {} {} {} {}", n0, r.below(2), r.below(2), maxsize, maxinfl).unwrap();
    writeln!(s, "run").unwrap();
    let mut live: Vec<u64> = (1..=n0).collect();
    let mut next_id = n0 + 1;
    writeln!(s, "campaign {}", 1 + r.below(n0)).unwrap();
    writeln!(s, "run").unwrap();
    for _ in 0..ops {
        let pick = |r: &mut Rng, live: &Vec<u64>| live[r.below(live.len() as u64) as usize];
        match r.below(100) {
            0..=24 => {
                let i = pick(&mut r, &live);
                writeln!(s, "propose {} {}", i, 4 + r.below(80)).unwrap();
            }
            25..=34 => writeln!(s, "run").unwrap(),
            35..=39 => writeln!(s, "step").unwrap(),
            40..=44 => writeln!(s, "tickleaders {}", 1 + r.below(12)).unwrap(),
            45..=47 => writeln!(s, "tickall {}", 1 + r.below(25)).unwrap(),
            48..=53 => {
                // only members of the initial configuration can campaign without a nil self
                // progress (a node that has not applied its own AddNode entry panics in Go too)
                let i = 1 + r.below(n0);
                writeln!(s, "campaign {}", i).unwrap();
            }
            54..=58 => {
                let i = pick(&mut r, &live);
                writeln!(s, "isolate {}", i).unwrap();
            }
            59..=63 => {
                let i = pick(&mut r, &live);
                writeln!(s, "heal {}", i).unwrap();
            }
            64..=67 => writeln!(s, "loseall").unwrap(),
            68..=73 => {
                let i = pick(&mut r, &live);
                writeln!(s, "compact {}", i).unwrap();
            }
            74..=77 => {
                let i = pick(&mut r, &live);
                let j = pick(&mut r, &live);
                writeln!(s, "transfer {} {}", i, j).unwrap();
            }
            78..=80 => {
                let i = pick(&mut r, &live);
                writeln!(s, "readindex {}", i).unwrap();
            }
            81..=83 => {
                let (i, j) = (pick(&mut r, &live), pick(&mut r, &live));
                writeln!(s, "unreachable {} {}", i, j).unwrap();
            }
            84..=85 => {
                let (i, j) = (pick(&mut r, &live), pick(&mut r, &live));
                writeln!(s, "snapfail {} {}", i, j).unwrap();
            }
            86..=89 => {
                // add a new member (voter or learner): create the node first, then propose
                let id = next_id;
                next_id += 1;
                let kind = if r.below(3) == 0 { "learner" } else { "add" };
                writeln!(s, "addnode {}", id).unwrap();
                let i = pick(&mut r, &live);
                writeln!(s, "conf {} {} {}", i, kind, id).unwrap();
                live.push(id);
            }
            90..=92 => {
                // promote a learner or remove a member
                let i = pick(&mut r, &live);
                let t = pick(&mut r, &live);
                let kind = ["add", "remove", "update"][r.below(3) as usize];
                writeln!(s, "conf {} {} {}", i, kind, t).unwrap();
            }
            _ => {
                let i = pick(&mut r, &live);
                writeln!(s, "restart {}", i).unwrap();
            }
        }
    }
    s.push_str("heal 1\nrun\ntickleaders 3\nrun\n");
    s
}

#[test]
fn handwritten_election_and_replication_matches_go() {
    if no_go_oracle() {
        return;
    }
    compare(
        "basic",
        "new 3 0 0 4096 256\nrun\ncampaign 1\nrun\npropose 1 20\npropose 1 30\nrun\ntickleaders 3\nrun\nreadindex 1\nrun\ncompact 1\ncompact 2\nrun\n",
    );
    compare(
        "prevote-checkquorum",
        "new 3 1 1 4096 256\nrun\ncampaign 2\nrun\npropose 2 20\nrun\nisolate 2\ntickleaders 12\ncampaign 3\nrun\nheal 2\nrun\ntickleaders 3\nrun\n",
    );
    compare(
        "snapshot-catchup",
        "new 3 0 0 4096 256\nrun\ncampaign 1\nrun\nisolate 3\npropose 1 20\npropose 1 20\npropose 1 20\nrun\ncompact 1\ncompact 2\nheal 3\ntickleaders 3\nrun\ntickleaders 3\nrun\n",
    );
    compare(
        "membership",
        "new 3 0 0 4096 256\nrun\ncampaign 1\nrun\naddnode 4\nconf 1 learner 4\nrun\naddnode 5\nconf 1 add 5\nrun\nconf 1 add 4\nrun\nconf 1 remove 2\nrun\ntransfer 1 3\nrun\ntickleaders 2\nrun\n",
    );
}

#[test]
fn timer_driven_elections_match_go() {
    if no_go_oracle() {
        return;
    }
    // followers time out and campaign (seeded randomized election timeouts, via the Go overlay)
    compare(
        "timer-election",
        "seed 7\nnew 3 0 0 4096 256\nrun\ntickall 30\nrun\npropose 1 10\npropose 2 10\npropose 3 10\nrun\ntickall 40\nrun\nisolate 1\ntickall 40\nrun\nheal 1\ntickall 5\nrun\n",
    );
    compare(
        "timer-election-prevote-cq",
        "seed 99\nnew 5 1 1 4096 256\nrun\ntickall 40\nrun\npropose 1 10\nrun\nisolate 2\nisolate 3\ntickall 60\nrun\nheal 2\nheal 3\ntickall 30\nrun\n",
    );
    let r = rust_trace("seed 7\nnew 3 0 0 4096 256\nrun\ntickall 30\nrun\n");
    assert!(r.contains(" lead=") && r.lines().filter(|l| l.starts_with("S ")).any(|l| !l.contains("lead=0")), "an election happened:\n{}", r);
}

#[test]
fn random_scenarios_match_go() {
    if no_go_oracle() {
        return;
    }
    let n: u64 = std::env::var("RAFT_SIM_SCENARIOS").ok().and_then(|v| v.parse().ok()).unwrap_or(150);
    let ops: usize = std::env::var("RAFT_SIM_OPS").ok().and_then(|v| v.parse().ok()).unwrap_or(70);
    let mut cover: BTreeMap<String, usize> = BTreeMap::new();
    for seed in 1..=n {
        let script = gen_script(seed, ops);
        if let Ok(d) = std::env::var("RAFT_SIM_DUMP") {
            std::fs::write(format!("{}/s{}.txt", d, seed), &script).unwrap();
        }
        let t = compare(&format!("seed {}", seed), &script);
        // coverage accounting over the (identical) trace
        for l in t.lines() {
            let k = if let Some(rest) = l.strip_prefix("D ") {
                let f: Vec<&str> = rest.split(' ').collect();
                format!("D type {} {}", f[1], if f[2] == "ok" { "ok" } else { "err" })
            } else if l == "PANIC" {
                "PANIC".to_string()
            } else if l.starts_with("C ") {
                format!("C type {}", l.split(' ').nth(3).unwrap())
            } else if l.starts_with("P ") && l.contains("s=ProgressStateSnapshot") {
                "P snapshot-state".to_string()
            } else if l.starts_with("P ") && l.contains("l=true") {
                "P learner".to_string()
            } else {
                continue;
            };
            *cover.entry(k).or_default() += 1;
        }
    }
    eprintln!("coverage: {:?}", cover);
    if n >= 100 {
        // MsgApp=3, MsgVote=5, MsgSnap=7, MsgHeartbeat=8, MsgTimeoutNow=17, MsgReadIndex=15
        for k in ["D type 3 ok", "D type 5 ok", "D type 7 ok", "D type 8 ok", "D type 17 ok", "C type 0", "C type 2", "P learner"] {
            assert!(cover.get(k).copied().unwrap_or(0) > 0, "scenario generator never exercised {}: {:?}", k, cover);
        }
        assert!(cover.get("PANIC").copied().unwrap_or(0) * 4 < n as usize, "too many panicking scenarios: {:?}", cover);
    }
}
