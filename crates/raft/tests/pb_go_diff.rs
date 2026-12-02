//! The hand written protobuf codec against the gogoproto generated one of etcd: structured
//! random values and mutated/garbage byte strings are fed to both; accept/reject decisions and
//! re-encodings must agree.

mod common;

use common::*;
use quorum_raft::pb::*;
use std::io::Write;
use std::process::{Command, Stdio};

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
    fn u(&mut self) -> u64 {
        match self.below(6) {
            0 => 0,
            1 => self.below(300),
            2 => u64::MAX,
            3 => self.next() >> 40,
            _ => self.next(),
        }
    }
    fn bytes(&mut self) -> Bytes {
        match self.below(4) {
            0 => None,
            1 => Some(vec![]),
            _ => {
                let n = self.below(40) as usize;
                Some((0..n).map(|_| self.next() as u8).collect())
            }
        }
    }
}

fn gen_entry(r: &mut Rng) -> Entry {
    Entry { term: r.u(), index: r.u(), typ: EntryType(r.below(3) as i32), data: r.bytes(), ..Default::default() }
}
fn gen_conf(r: &mut Rng) -> ConfState {
    ConfState { nodes: (0..r.below(4)).map(|_| r.u()).collect(), learners: (0..r.below(3)).map(|_| r.u()).collect(), ..Default::default() }
}
fn gen_snapshot(r: &mut Rng) -> Snapshot {
    Snapshot { data: r.bytes(), metadata: SnapshotMetadata { conf_state: gen_conf(r), index: r.u(), term: r.u(), ..Default::default() }, ..Default::default() }
}
fn gen_message(r: &mut Rng) -> Message {
    Message {
        typ: MessageType(r.below(20) as i32),
        to: r.u(),
        from: r.u(),
        term: r.u(),
        log_term: r.u(),
        index: r.u(),
        entries: (0..r.below(4)).map(|_| gen_entry(r)).collect(),
        commit: r.u(),
        snapshot: if r.below(2) == 0 { Snapshot::default() } else { gen_snapshot(r) },
        reject: r.below(2) == 0,
        reject_hint: r.u(),
        context: r.bytes(),
        ..Default::default()
    }
}

fn mutate(r: &mut Rng, b: &[u8]) -> Vec<u8> {
    let mut v = b.to_vec();
    match r.below(5) {
        0 if !v.is_empty() => {
            let i = r.below(v.len() as u64) as usize;
            v[i] ^= 1 << r.below(8);
        }
        1 if !v.is_empty() => {
            let n = r.below(v.len() as u64) as usize;
            v.truncate(n);
        }
        2 => {
            let n = r.below(6) as usize;
            for _ in 0..n {
                v.push(r.next() as u8);
            }
        }
        3 if !v.is_empty() => {
            let i = r.below(v.len() as u64) as usize;
            v[i] = r.next() as u8;
        }
        _ => {}
    }
    v
}

fn rust_rt(kind: &str, b: &[u8]) -> Option<Vec<u8>> {
    match kind {
        "entry" => Entry::unmarshal(b).ok().map(|m| m.marshal()),
        "message" => Message::unmarshal(b).ok().map(|m| m.marshal()),
        "snapshot" => Snapshot::unmarshal(b).ok().map(|m| m.marshal()),
        "hardstate" => HardState::unmarshal(b).ok().map(|m| m.marshal()),
        "confstate" => ConfState::unmarshal(b).ok().map(|m| m.marshal()),
        "confchange" => ConfChange::unmarshal(b).ok().map(|m| m.marshal()),
        "record" => Record::unmarshal(b).ok().map(|m| m.marshal()),
        "walsnap" => WalSnapshot::unmarshal(b).ok().map(|m| m.marshal()),
        "snapfile" => SnapFile::unmarshal(b).ok().map(|m| m.marshal()),
        _ => unreachable!(),
    }
}

#[test]
fn codec_agrees_with_gogoproto() {
    let Some(bin) = oracle_bin() else { return };
    let mut r = Rng(0x9e3779b97f4a7c15);
    let mut cases: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for _ in 0..4000 {
        let e = gen_entry(&mut r);
        assert_eq!(e.marshal().len(), e.size());
        cases.push(("entry", e.marshal()));
        let m = gen_message(&mut r);
        assert_eq!(m.marshal().len(), m.size());
        cases.push(("message", m.marshal()));
        let s = gen_snapshot(&mut r);
        assert_eq!(s.marshal().len(), s.size());
        cases.push(("snapshot", s.marshal()));
        cases.push(("hardstate", HardState { term: r.u(), vote: r.u(), commit: r.u() }.marshal()));
        cases.push(("confstate", gen_conf(&mut r).marshal()));
        cases.push(("confchange", ConfChange { id: r.u(), typ: ConfChangeType(r.below(4) as i32), node_id: r.u(), context: r.bytes(), ..Default::default() }.marshal()));
        cases.push(("record", Record { typ: r.u() as i64, crc: r.next() as u32, data: r.bytes(), ..Default::default() }.marshal()));
        cases.push(("walsnap", WalSnapshot { index: r.u(), term: r.u() }.marshal()));
        cases.push(("snapfile", SnapFile { crc: r.next() as u32, data: r.bytes(), ..Default::default() }.marshal()));
    }
    // mutated versions of every structured case, plus pure garbage
    let n = cases.len();
    for i in 0..n {
        let (k, b) = cases[i].clone();
        for _ in 0..3 {
            cases.push((k, mutate(&mut r, &b)));
        }
    }
    let kinds = ["entry", "message", "snapshot", "hardstate", "confstate", "confchange", "record", "walsnap", "snapfile"];
    for _ in 0..6000 {
        let len = r.below(30) as usize;
        let b: Vec<u8> = (0..len).map(|_| r.next() as u8).collect();
        cases.push((kinds[r.below(kinds.len() as u64) as usize], b));
    }

    let mut child = Command::new(bin).arg("pb-rt").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input: String = cases.iter().map(|(k, b)| format!("{} {}\n", k, hex_enc(b))).collect();
    let writer = std::thread::spawn(move || {
        stdin.write_all(input.as_bytes()).unwrap();
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success());
    let lines: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(lines.len(), cases.len());
    let (mut accepted, mut rejected) = (0, 0);
    for ((k, b), l) in cases.iter().zip(lines) {
        let go = l.strip_prefix("ok ").map(hex_dec);
        let rs = rust_rt(k, b);
        if matches!(*k, "hardstate" | "walsnap") {
            // `Copy` types: unknown fields are not kept; Go re-emits them after the known fields
            assert_eq!(go.is_some(), rs.is_some(), "kind {} input {}", k, hex_enc(b));
            if let (Some(g), Some(x)) = (&go, &rs) {
                assert!(g.starts_with(x), "kind {} input {}", k, hex_enc(b));
            }
        } else {
            assert_eq!(go, rs, "kind {} input {}", k, hex_enc(b));
        }
        if go.is_some() {
            accepted += 1
        } else {
            rejected += 1
        }
    }
    assert!(accepted > 20000 && rejected > 1000, "accepted {} rejected {}", accepted, rejected);
    let _ = Command::new("true");
}
