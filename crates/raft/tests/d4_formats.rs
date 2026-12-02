//! Rule 10: the Go written raft WAL and snapshots of the auditor's D4 datadir are read by the
//! Rust code, and what the Rust code writes is read by the Go etcd packages (and is byte
//! identical to what Go writes for the same record sequence).

mod common;

use common::*;
use quorum_raft::pb::{Entry, EntryType, HardState, Record, Snapshot, WalSnapshot};
use quorum_raft::snap::{self, Snapshotter};
use quorum_raft::wal::{self, Wal};
use std::path::Path;

fn parse_dump(s: &str) -> (HardState, Vec<Entry>) {
    let mut lines = s.lines();
    let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
    assert_eq!(first[0], "state");
    let st = HardState { term: first[1].parse().unwrap(), vote: first[2].parse().unwrap(), commit: first[3].parse().unwrap() };
    let mut ents = Vec::new();
    for l in lines {
        let f: Vec<&str> = l.split_whitespace().collect();
        assert_eq!(f[0], "ent");
        ents.push(Entry {
            term: f[1].parse().unwrap(),
            index: f[2].parse().unwrap(),
            typ: EntryType(f[3].parse().unwrap()),
            data: if f[4] == "-" { None } else { Some(hex_dec(&f[4][1..])) },
            ..Default::default()
        });
    }
    (st, ents)
}

fn rust_read(dir: &Path, snap: WalSnapshot) -> (Option<Vec<u8>>, HardState, Vec<Entry>) {
    let mut w = Wal::open(dir, snap).unwrap();
    let r = w.read_all().unwrap();
    w.close().unwrap();
    r
}

#[test]
fn d4_wal_matches_go_reader() {
    let Some(data) = extract_datadir("D4-raft") else { return };
    let wal_dir = data.join("raft-wal");
    // the snapshots recorded by Quorum: {0,0} (creation), {1,1} (first conf change) and {251,2}
    for (index, term) in [(0u64, 0u64), (1, 1), (0xfb, 2)] {
        let go = run_oracle(&["wal-dump", wal_dir.to_str().unwrap(), &index.to_string(), &term.to_string()]);
        let (gst, gents) = parse_dump(&go);
        // copy: Open locks and ReadAll zeroes the torn tail, do not touch the archive copy twice
        let work = scratch("d4wal");
        copy_dir(&wal_dir, &work.join("raft-wal"));
        let (md, st, ents) = rust_read(&work.join("raft-wal"), WalSnapshot { index, term });
        assert_eq!(md, None, "metadata is nil in Quorum's WAL");
        assert_eq!(st, gst, "hard state at snapshot {}/{}", index, term);
        assert_eq!(ents, gents, "entries at snapshot {}/{}", index, term);
    }
    // fixed facts of the archive
    let work = scratch("d4wal2");
    copy_dir(&wal_dir, &work.join("raft-wal"));
    let (_, st, ents) = rust_read(&work.join("raft-wal"), WalSnapshot::default());
    assert_eq!(st, HardState { term: 2, vote: 1, commit: 451 });
    assert_eq!(ents.len(), 451);
    assert_eq!(ents[0].typ, EntryType::EntryConfChange);
    assert_eq!(ents[1].data, None, "leader's empty entry has no data field");
    assert_eq!(ents.last().unwrap().index, 451);
    // reading does not change the Go written file (the tail is already zero)
    let before = std::fs::read(wal_dir.join(wal::wal_name(0, 0))).unwrap();
    let after = std::fs::read(work.join("raft-wal").join(wal::wal_name(0, 0))).unwrap();
    assert!(before == after, "ReadAll must leave a clean Go WAL unchanged");
    // wrong snapshot is rejected like Go does
    let work = scratch("d4wal3");
    copy_dir(&wal_dir, &work.join("raft-wal"));
    let mut w = Wal::open(&work.join("raft-wal"), WalSnapshot { index: 0xfb, term: 3 }).unwrap();
    assert!(matches!(w.read_all(), Err(wal::WalError::SnapshotMismatch)));
    let work = scratch("d4wal4");
    copy_dir(&wal_dir, &work.join("raft-wal"));
    let mut w = Wal::open(&work.join("raft-wal"), WalSnapshot { index: 7, term: 2 }).unwrap();
    assert!(matches!(w.read_all(), Err(wal::WalError::SnapshotNotFound)));
}

#[test]
fn d4_snapshots_read_and_rewrite_identically() {
    let Some(data) = extract_datadir("D4-raft") else { return };
    let snapdir = data.join("raft-snap");
    assert_eq!(dir_listing(&snapdir), vec!["0000000000000001-0000000000000001.snap", "0000000000000002-00000000000000fb.snap"]);
    let s = Snapshotter::new(&snapdir);
    let loaded = s.load().unwrap();
    assert_eq!((loaded.metadata.term, loaded.metadata.index), (2, 0xfb));
    assert_eq!(loaded.metadata.conf_state.nodes, vec![1]);
    assert!(loaded.metadata.conf_state.learners.is_empty());
    for f in dir_listing(&snapdir) {
        let go_bytes = std::fs::read(snapdir.join(&f)).unwrap();
        let sn = snap::read(&snapdir.join(&f)).unwrap();
        // re-encoded by Rust: byte identical file
        let out = scratch("snapre");
        Snapshotter::new(&out).save_snap(&sn).unwrap();
        assert_eq!(dir_listing(&out), vec![f.clone()]);
        let rs_bytes = std::fs::read(out.join(&f)).unwrap();
        assert!(rs_bytes == go_bytes, "{}: Rust re-encoding differs from the Go file", f);
        // and Go reads the Rust file with the same content
        let go_view = run_oracle(&["snap-read", out.join(&f).to_str().unwrap()]);
        let mut it = go_view.split_whitespace();
        assert_eq!(it.next().unwrap(), sn.metadata.term.to_string());
        assert_eq!(it.next().unwrap(), sn.metadata.index.to_string());
        assert_eq!(go_view.trim().rsplit(' ').next().unwrap(), hex_enc(sn.data.as_ref().unwrap()));
    }
}

#[test]
fn d4_wal_replay_is_byte_identical_and_go_reads_it() {
    let Some(data) = extract_datadir("D4-raft") else { return };
    let go_dir = data.join("raft-wal");
    let recs = wal::read_records(&go_dir).unwrap();
    // initial records: crc(0), metadata(nil), snapshot{0,0}
    assert_eq!(recs[0].typ, wal::CRC_TYPE);
    assert_eq!(recs[1], Record { typ: wal::METADATA_TYPE, crc: 0, data: None, ..Default::default() }.with_crc(recs[1].crc));
    assert_eq!(recs[2].typ, wal::SNAPSHOT_TYPE);

    // replay every record after the first three in order with the public API
    let base = scratch("walreplay");
    let dir = base.join("raft-wal");
    std::fs::create_dir(&dir).unwrap();
    let mut w = Wal::create(&dir, None).unwrap();
    w.close().unwrap();
    let mut w = Wal::open(&dir, WalSnapshot::default()).unwrap();
    w.read_all().unwrap();
    for r in &recs[3..] {
        match r.typ {
            wal::ENTRY_TYPE => {
                let e = Entry::unmarshal(r.data.as_ref().unwrap()).unwrap();
                w.save(&HardState::default(), &[e]).unwrap();
            }
            wal::STATE_TYPE => {
                let st = HardState::unmarshal(r.data.as_ref().unwrap()).unwrap();
                w.save(&st, &[]).unwrap();
            }
            wal::SNAPSHOT_TYPE => {
                w.save_snapshot(WalSnapshot::unmarshal(r.data.as_ref().unwrap()).unwrap()).unwrap();
            }
            t => panic!("unexpected record type {}", t),
        }
    }
    w.close().unwrap();
    assert_eq!(dir_listing(&dir), vec![wal::wal_name(0, 0)]);
    let go_bytes = std::fs::read(go_dir.join(wal::wal_name(0, 0))).unwrap();
    let rs_bytes = std::fs::read(dir.join(wal::wal_name(0, 0))).unwrap();
    assert_eq!(go_bytes.len(), 64_000_000);
    assert_eq!(rs_bytes.len(), 64_000_000, "segment is preallocated to 64,000,000 bytes");
    let first_diff = go_bytes.iter().zip(rs_bytes.iter()).position(|(a, b)| a != b);
    assert_eq!(first_diff, None, "Rust replay of the Go record sequence differs from the Go file");

    // Go reads the Rust written WAL: same dump as for the original
    let want = run_oracle(&["wal-dump", go_dir.to_str().unwrap(), "251", "2"]);
    let got = run_oracle(&["wal-dump", dir.to_str().unwrap(), "251", "2"]);
    assert_eq!(want, got);
}

trait WithCrc {
    fn with_crc(self, crc: u32) -> Record;
}
impl WithCrc for Record {
    fn with_crc(mut self, crc: u32) -> Record {
        self.crc = crc;
        self
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

#[allow(dead_code)]
fn unused(_: Snapshot) {}
