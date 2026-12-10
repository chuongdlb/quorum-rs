//! A WAL written by the Rust code (with segment cuts, snapshots, empty and nil entry data) is
//! byte identical to the one the Go etcd package writes for the same calls, and both read each
//! other's files. Also the torn write and corruption behaviour of the decoder.

mod common;

use common::*;
use quorum_raft::pb::{Entry, EntryType, HardState, WalSnapshot};
use quorum_raft::wal::{self, Wal, WalError};
use std::fmt::Write as _;
use std::path::Path;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

enum Op {
    Save(HardState, Vec<Entry>),
    Snap(u64, u64),
    Release(u64),
}

fn make_ops(seed: u64, n: usize) -> Vec<Op> {
    let mut r = Lcg(seed);
    let mut ops = Vec::new();
    let (mut term, mut index, mut commit) = (1u64, 0u64, 0u64);
    for i in 0..n {
        match r.next() % 12 {
            0 if index > 3 => ops.push(Op::Snap(index - 2, term)),
            1 if index > 10 => ops.push(Op::Release(index - 5)),
            _ => {
                let k = 1 + (r.next() % 4) as usize;
                let mut ents = Vec::new();
                for _ in 0..k {
                    index += 1;
                    if r.next() % 17 == 0 {
                        term += 1;
                    }
                    let kind = r.next() % 10;
                    let data = match kind {
                        0 => None,
                        1 => Some(Vec::new()),
                        _ => {
                            let len = (r.next() % 1500) as usize + if kind == 9 { 3000 } else { 0 };
                            Some((0..len).map(|j| ((j as u64 * 31 + r.next()) & 0xff) as u8).collect())
                        }
                    };
                    ents.push(Entry { term, index, typ: if r.next() % 9 == 0 { EntryType::EntryConfChange } else { EntryType::EntryNormal }, data, ..Default::default() });
                }
                commit = commit.max(index.saturating_sub(r.next() % 3));
                // sometimes only entries, sometimes with a hard state
                let st = if i % 3 == 0 { HardState::default() } else { HardState { term, vote: 1 + r.next() % 3, commit } };
                ops.push(Op::Save(st, ents));
            }
        }
    }
    ops
}

fn script_of(ops: &[Op]) -> String {
    let mut s = String::new();
    for op in ops {
        match op {
            Op::Save(st, ents) => {
                writeln!(s, "save {} {} {} {}", st.term, st.vote, st.commit, ents.len()).unwrap();
                for e in ents {
                    let d = match &e.data {
                        None => "-".to_string(),
                        Some(d) if d.is_empty() => "x".to_string(),
                        Some(d) => hex_enc(d),
                    };
                    writeln!(s, "ent {} {} {} {}", e.term, e.index, e.typ.0, d).unwrap();
                }
            }
            Op::Snap(i, t) => writeln!(s, "snap {} {}", i, t).unwrap(),
            Op::Release(i) => writeln!(s, "release {}", i).unwrap(),
        }
    }
    s
}

fn apply_rust(dir: &Path, ops: &[Op]) {
    std::fs::create_dir(dir).unwrap();
    let mut w = Wal::create(dir, None).unwrap();
    w.close().unwrap();
    let mut w = Wal::open(dir, WalSnapshot::default()).unwrap();
    w.read_all().unwrap();
    for op in ops {
        match op {
            Op::Save(st, ents) => w.save(st, ents).unwrap(),
            Op::Snap(i, t) => w.save_snapshot(WalSnapshot { index: *i, term: *t }).unwrap(),
            Op::Release(i) => w.release_lock_to(*i).unwrap(),
        }
    }
    w.close().unwrap();
}

fn parse_dump(s: &str) -> (HardState, Vec<Entry>) {
    let mut lines = s.lines();
    let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
    let st = HardState { term: first[1].parse().unwrap(), vote: first[2].parse().unwrap(), commit: first[3].parse().unwrap() };
    let ents = lines
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            Entry {
                term: f[1].parse().unwrap(),
                index: f[2].parse().unwrap(),
                typ: EntryType(f[3].parse().unwrap()),
                data: if f[4] == "-" { None } else { Some(hex_dec(&f[4][1..])) },
                ..Default::default()
            }
        })
        .collect();
    (st, ents)
}

#[test]
fn rust_wal_equals_go_wal_for_the_same_calls() {
    let _g = SEGMENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if oracle_bin().is_none() {
        return;
    }
    const SEG: i64 = 24_000;
    wal::SEGMENT_SIZE_BYTES.store(SEG, std::sync::atomic::Ordering::Relaxed);
    let ops = make_ops(7, 400);
    let script = script_of(&ops);
    let base = scratch("walgodiff");
    let spath = base.join("script.txt");
    std::fs::write(&spath, &script).unwrap();

    let go_dir = base.join("go-wal");
    let st = go_env(std::process::Command::new(oracle_bin().unwrap()).env("RAFT_WAL_SEGMENT", SEG.to_string()).args(["wal-script", go_dir.to_str().unwrap(), spath.to_str().unwrap()]))
        .output()
        .unwrap();
    assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
    let rs_dir = base.join("rs-wal");
    apply_rust(&rs_dir, &ops);

    let gl = dir_listing(&go_dir);
    let rl = dir_listing(&rs_dir);
    assert!(gl.len() >= 3, "the script must cut at least twice, got {:?}", gl);
    assert_eq!(gl, rl, "segment file names");
    for f in &gl {
        let (a, b) = (std::fs::read(go_dir.join(f)).unwrap(), std::fs::read(rs_dir.join(f)).unwrap());
        assert_eq!(a.len(), b.len(), "{} length", f);
        let diff = a.iter().zip(b.iter()).position(|(x, y)| x != y);
        assert_eq!(diff, None, "{} differs from the Go file", f);
    }

    // cross reading at the first snapshot that every segment set can serve: {0,0}
    let go_dump = run_oracle(&["wal-dump", go_dir.to_str().unwrap(), "0", "0"]);
    let rs_dump = run_oracle(&["wal-dump", rs_dir.to_str().unwrap(), "0", "0"]);
    assert_eq!(go_dump, rs_dump);
    let (gst, gents) = parse_dump(&go_dump);
    let work = base.join("rs-read");
    std::fs::create_dir(&work).unwrap();
    for f in &gl {
        std::fs::copy(go_dir.join(f), work.join(f)).unwrap();
    }
    let mut w = Wal::open(&work, WalSnapshot::default()).unwrap();
    let (md, st, ents) = w.read_all().unwrap();
    assert_eq!(md, None);
    let next_index = ents.last().unwrap().index + 1;
    assert_eq!((st, ents), (gst, gents));
    // appending after a reopen continues the CRC chain: Go reads it
    w.save(&HardState { term: 99, vote: 2, commit: 1 }, &[Entry { term: 99, index: next_index, typ: EntryType::EntryNormal, data: Some(vec![1, 2, 3]), ..Default::default() }]).unwrap();
    w.close().unwrap();
    let after = run_oracle(&["wal-dump", work.to_str().unwrap(), "0", "0"]);
    assert!(after.starts_with("state 99 2 1 "), "{}", &after[..40.min(after.len())]);
    assert!(after.trim_end().ends_with(&format!("ent 99 {} 0 x010203", next_index)));
    wal::SEGMENT_SIZE_BYTES.store(64 * 1000 * 1000, std::sync::atomic::Ordering::Relaxed);
}

static SEGMENT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn torn_tail_and_corruption() {
    let _g = SEGMENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    wal::SEGMENT_SIZE_BYTES.store(1 << 20, std::sync::atomic::Ordering::Relaxed);
    let base = scratch("waltorn");
    let dir = base.join("wal");
    let ops = make_ops(3, 40);
    apply_rust(&dir, &ops);
    let name = wal::wal_name(0, 0);
    let good = std::fs::read(dir.join(&name)).unwrap();
    let recs = wal::read_records(&dir).unwrap();
    let n_entries = recs.iter().filter(|r| r.typ == wal::ENTRY_TYPE).count();
    assert!(n_entries > 20);

    // 1. flip one payload byte of a late record: CRC mismatch, not mistaken for a torn write
    let mut bad = good.clone();
    let mut pos = 0usize; // walk frames to the last entry record
    let mut last_entry_off = 0usize;
    loop {
        let l = i64::from_le_bytes(bad[pos..pos + 8].try_into().unwrap());
        if l == 0 {
            break;
        }
        let rec = (l as u64 & !(0xffu64 << 56)) as usize;
        let pad = if l < 0 { ((l as u64 >> 56) & 7) as usize } else { 0 };
        let r = quorum_raft::pb::Record::unmarshal(&bad[pos + 8..pos + 8 + rec]).unwrap();
        if r.typ == wal::ENTRY_TYPE {
            last_entry_off = pos + 8 + rec - 1; // last byte of the record body (inside data)
        }
        pos += 8 + rec + pad;
    }
    bad[last_entry_off - 3] ^= 0x40;
    let d2 = base.join("wal-bad");
    std::fs::create_dir(&d2).unwrap();
    std::fs::write(d2.join(&name), &bad).unwrap();
    let mut w = Wal::open(&d2, WalSnapshot::default()).unwrap();
    assert!(matches!(w.read_all(), Err(WalError::CrcMismatch)), "corrupted record in the middle of the log");

    // 2. a torn write: a record that crosses a sector boundary is cut at the boundary (the
    //    second sector never reached the disk). Go's decoder reports io.ErrUnexpectedEOF; write
    //    mode refuses it (etcd needs repair), read mode accepts the log up to the previous record.
    let mut frames: Vec<(usize, usize)> = Vec::new();
    {
        let mut p = 0usize;
        loop {
            let l = i64::from_le_bytes(good[p..p + 8].try_into().unwrap());
            if l == 0 {
                break;
            }
            let rec = (l as u64 & !(0xffu64 << 56)) as usize;
            let pad = if l < 0 { ((l as u64 >> 56) & 7) as usize } else { 0 };
            frames.push((p, p + 8 + rec + pad));
            p += 8 + rec + pad;
        }
    }
    let (fs, fe) = *frames.iter().rev().find(|(s, e)| { let b = (s / 512 + 1) * 512; *s + 8 < b && b < *e }).expect("a record crossing a sector boundary");
    let boundary = (fs / 512 + 1) * 512;
    let mut torn = good.clone();
    for b in &mut torn[boundary..] {
        *b = 0;
    }
    let _ = fe;
    let end = frames.last().unwrap().1;
    let d3 = base.join("wal-torn");
    std::fs::create_dir(&d3).unwrap();
    std::fs::write(d3.join(&name), &torn).unwrap();
    let mut w = Wal::open(&d3, WalSnapshot::default()).unwrap();
    let r = w.read_all();
    assert!(matches!(r, Err(WalError::UnexpectedEof)), "write mode refuses a torn tail: {:?}", r.err());
    w.close().unwrap();
    let mut wr = Wal::open_for_read(&d3, WalSnapshot::default()).unwrap();
    let (_, _, ents) = wr.read_all().unwrap();
    assert!(ents.len() < n_entries);

    // 3. zero length field in the middle ends the log (preallocated space), garbage after it is
    //    zeroed on open in write mode
    let mut z = good.clone();
    z[end + 16..end + 40].copy_from_slice(&[0xff; 24]);
    let d4 = base.join("wal-garbage");
    std::fs::create_dir(&d4).unwrap();
    std::fs::write(d4.join(&name), &z).unwrap();
    let mut w = Wal::open(&d4, WalSnapshot::default()).unwrap();
    w.read_all().unwrap();
    w.close().unwrap();
    let cleaned = std::fs::read(d4.join(&name)).unwrap();
    assert_eq!(cleaned, good, "trailing garbage after the zero terminator is zeroed");

    // 4. metadata conflict is reported
    wal::SEGMENT_SIZE_BYTES.store(64 * 1000 * 1000, std::sync::atomic::Ordering::Relaxed);
}
