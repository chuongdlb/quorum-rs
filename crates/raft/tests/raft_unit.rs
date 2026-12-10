//! Unit tests for the log, unstable, storage and progress code, modelled on etcd raft's
//! log_test.go, log_unstable_test.go, storage_test.go and progress_test.go.
//!
//! NOT a verbatim port: the Go module cache of the toolchain (GOPROXY=off) holds the pinned
//! Consensys etcd v3.3.13-quorum197 module zip with every `_test.go` file stripped (checked:
//! `unzip -l` lists 0 test files, and no other etcd copy is cached), so these cases were
//! written from knowledge of the upstream tests. The behaviour evidence for the state machine
//! is the Go differential in raft_sim.rs, which runs the real etcd code.

use quorum_raft::pb::{ConfState, Entry, HardState, Snapshot, SnapshotMetadata};
use quorum_raft::raft::log::RaftLog;
use quorum_raft::raft::progress::{Inflights, Progress, ProgressState};
use quorum_raft::raft::storage::{MemoryStorage, Storage};
use quorum_raft::raft::unstable::Unstable;
use quorum_raft::raft::{RaftError, NO_LIMIT};
use std::sync::Arc;

fn e(index: u64, term: u64) -> Entry {
    Entry { index, term, ..Default::default() }
}

fn snap(index: u64, term: u64) -> Snapshot {
    Snapshot { metadata: SnapshotMetadata { index, term, ..Default::default() }, ..Default::default() }
}

// ---- storage_test.go

fn ents_storage() -> MemoryStorage {
    let ms = MemoryStorage::new();
    // ents: index 3 term 3, 4/4, 5/5 with a dummy at index 3
    let mut inner = vec![e(3, 3), e(4, 4), e(5, 5)];
    // Go builds MemoryStorage{ents: ...}; replicate through snapshot + append
    ms.apply_snapshot(snap(3, 3)).unwrap();
    inner.remove(0);
    ms.append(&inner).unwrap();
    ms
}

#[test]
fn storage_term() {
    let ms = ents_storage();
    assert_eq!(ms.term(2), Err(RaftError::Compacted));
    assert_eq!(ms.term(3), Ok(3));
    assert_eq!(ms.term(4), Ok(4));
    assert_eq!(ms.term(5), Ok(5));
    assert_eq!(ms.term(6), Err(RaftError::Unavailable));
}

#[test]
fn storage_entries() {
    let ms = MemoryStorage::new();
    ms.apply_snapshot(snap(3, 3)).unwrap();
    ms.append(&[e(4, 4), e(5, 5), e(6, 6)]).unwrap();
    let size = |n: usize| -> u64 { [e(4, 4), e(5, 5), e(6, 6)][..n].iter().map(|x| x.size() as u64).sum() };
    assert_eq!(ms.entries(2, 6, NO_LIMIT), Err(RaftError::Compacted));
    assert_eq!(ms.entries(3, 4, NO_LIMIT), Err(RaftError::Compacted));
    assert_eq!(ms.entries(4, 5, NO_LIMIT).unwrap(), vec![e(4, 4)]);
    assert_eq!(ms.entries(4, 6, NO_LIMIT).unwrap(), vec![e(4, 4), e(5, 5)]);
    assert_eq!(ms.entries(4, 7, NO_LIMIT).unwrap(), vec![e(4, 4), e(5, 5), e(6, 6)]);
    // even if maxsize is zero, the first entry should be returned
    assert_eq!(ms.entries(4, 7, 0).unwrap(), vec![e(4, 4)]);
    // limit to 2
    assert_eq!(ms.entries(4, 7, size(2)).unwrap(), vec![e(4, 4), e(5, 5)]);
    // limit to 2 (one byte short of three)
    assert_eq!(ms.entries(4, 7, size(3) - 1).unwrap(), vec![e(4, 4), e(5, 5)]);
    assert_eq!(ms.entries(4, 7, size(3)).unwrap(), vec![e(4, 4), e(5, 5), e(6, 6)]);
}

#[test]
fn storage_last_first_index_and_compact() {
    let ms = ents_storage();
    assert_eq!(ms.last_index(), Ok(5));
    assert_eq!(ms.first_index(), Ok(4));
    assert_eq!(ms.compact(4), Ok(()));
    assert_eq!(ms.first_index(), Ok(5));
    assert_eq!(ms.compact(4), Err(RaftError::Compacted));
    let ms = ents_storage();
    assert_eq!(ms.compact(2), Err(RaftError::Compacted));
    assert_eq!(ms.compact(3), Err(RaftError::Compacted));
    assert_eq!(ms.compact(5), Ok(()));
    assert_eq!(ms.last_index(), Ok(5));
    assert_eq!(ms.first_index(), Ok(6));
    assert_eq!(ms.term(5), Ok(5));
    assert_eq!(ms.entries(6, 6, NO_LIMIT), Err(RaftError::Unavailable));
}

#[test]
fn storage_create_snapshot() {
    let cs = ConfState { nodes: vec![1, 2, 3], ..Default::default() };
    let data = b"data".to_vec();
    let ms = ents_storage();
    assert_eq!(ms.create_snapshot(4, Some(&cs), data.clone()).unwrap().metadata.index, 4);
    let ms = ents_storage();
    let s = ms.create_snapshot(5, Some(&cs), data.clone()).unwrap();
    assert_eq!((s.metadata.index, s.metadata.term, s.data.clone()), (5, 5, Some(data.clone())));
    assert_eq!(s.metadata.conf_state, cs);
    assert_eq!(ms.create_snapshot(4, Some(&cs), data), Err(RaftError::SnapOutOfDate));
}

#[test]
fn storage_append() {
    let base = || {
        let ms = MemoryStorage::new();
        ms.apply_snapshot(snap(3, 3)).unwrap();
        ms.append(&[e(4, 4), e(5, 5)]).unwrap();
        ms
    };
    let dump = |ms: &MemoryStorage| ms.entries(ms.first_index().unwrap(), ms.last_index().unwrap() + 1, NO_LIMIT).ok();
    // already compacted prefix is ignored
    let ms = base();
    ms.append(&[e(3, 3), e(4, 4), e(5, 5)]).unwrap();
    assert_eq!(dump(&ms).unwrap(), vec![e(4, 4), e(5, 5)]);
    // replacement with a different term
    let ms = base();
    ms.append(&[e(3, 3), e(4, 6), e(5, 6)]).unwrap();
    assert_eq!(dump(&ms).unwrap(), vec![e(4, 6), e(5, 6)]);
    // extend
    let ms = base();
    ms.append(&[e(3, 3), e(4, 4), e(5, 5), e(6, 5)]).unwrap();
    assert_eq!(dump(&ms).unwrap(), vec![e(4, 4), e(5, 5), e(6, 5)]);
    // truncate incoming entries, truncate existing entries and append
    let ms = base();
    ms.append(&[e(2, 3), e(3, 3), e(4, 5)]).unwrap();
    assert_eq!(dump(&ms).unwrap(), vec![e(4, 5)]);
    // truncate existing entries and append
    let ms = base();
    ms.append(&[e(4, 5)]).unwrap();
    assert_eq!(dump(&ms).unwrap(), vec![e(4, 5)]);
    // direct append
    let ms = base();
    ms.append(&[e(6, 5)]).unwrap();
    assert_eq!(dump(&ms).unwrap(), vec![e(4, 4), e(5, 5), e(6, 5)]);
}

#[test]
fn storage_apply_snapshot() {
    let cs = ConfState { nodes: vec![1, 2, 3], ..Default::default() };
    let s4 = Snapshot { data: Some(b"d".to_vec()), metadata: SnapshotMetadata { index: 4, term: 4, conf_state: cs.clone(), ..Default::default() }, ..Default::default() };
    let s3 = Snapshot { data: Some(b"d".to_vec()), metadata: SnapshotMetadata { index: 3, term: 3, conf_state: cs, ..Default::default() }, ..Default::default() };
    let ms = MemoryStorage::new();
    assert_eq!(ms.apply_snapshot(s4.clone()), Ok(()));
    // apply snapshot with compacted index fails
    assert_eq!(ms.apply_snapshot(s3), Err(RaftError::SnapOutOfDate));
    assert_eq!(ms.first_index(), Ok(5));
    assert_eq!(ms.last_index(), Ok(4));
    assert_eq!(ms.snapshot().unwrap(), s4);
}

#[test]
fn storage_initial_state() {
    let ms = MemoryStorage::new();
    ms.set_hard_state(HardState { term: 2, vote: 3, commit: 4 }).unwrap();
    let (hs, cs) = ms.initial_state().unwrap();
    assert_eq!(hs, HardState { term: 2, vote: 3, commit: 4 });
    assert_eq!(cs, ConfState::default());
}

// ---- log_test.go

fn new_log(stored: &[Entry]) -> RaftLog {
    let ms = MemoryStorage::new();
    if !stored.is_empty() {
        // stored entries start at index stored[0].index; model the dummy via a snapshot
        let first = stored[0].index;
        if first > 1 {
            ms.apply_snapshot(snap(first - 1, 1)).unwrap();
        }
        ms.append(stored).unwrap();
    }
    RaftLog::new(Arc::new(ms))
}

#[test]
fn log_find_conflict() {
    let previous = vec![e(1, 1), e(2, 2), e(3, 3)];
    let cases: Vec<(Vec<Entry>, u64)> = vec![
        (vec![], 0),
        (vec![e(1, 1), e(2, 2), e(3, 3)], 0),
        (vec![e(2, 2), e(3, 3)], 0),
        (vec![e(3, 3)], 0),
        (vec![e(1, 1), e(2, 2), e(3, 3), e(4, 4), e(5, 4)], 4),
        (vec![e(2, 2), e(3, 3), e(4, 4), e(5, 4)], 4),
        (vec![e(3, 3), e(4, 4), e(5, 4)], 4),
        (vec![e(4, 4), e(5, 4)], 4),
        (vec![e(1, 4), e(2, 4)], 1),
        (vec![e(2, 1), e(3, 4), e(4, 4)], 2),
        (vec![e(3, 1), e(4, 2), e(5, 4), e(6, 4)], 3),
    ];
    for (i, (ents, w)) in cases.iter().enumerate() {
        let mut l = RaftLog::new(Arc::new(MemoryStorage::new()));
        l.append(&previous);
        assert_eq!(l.find_conflict(ents), *w, "case {}", i);
    }
}

#[test]
fn log_is_up_to_date() {
    let mut l = RaftLog::new(Arc::new(MemoryStorage::new()));
    l.append(&[e(1, 1), e(2, 2), e(3, 3)]);
    let cases = [
        (l.last_index() - 1, 4, true),
        (l.last_index(), 4, true),
        (l.last_index() + 1, 4, true),
        (l.last_index() - 1, 2, false),
        (l.last_index(), 2, false),
        (l.last_index() + 1, 2, false),
        (l.last_index() - 1, 3, false),
        (l.last_index(), 3, true),
        (l.last_index() + 1, 3, true),
    ];
    for (i, (idx, t, w)) in cases.iter().enumerate() {
        assert_eq!(l.is_up_to_date(*idx, *t), *w, "case {}", i);
    }
}

#[test]
fn log_append() {
    let previous = vec![e(1, 1), e(2, 2)];
    #[allow(clippy::type_complexity)]
    let cases: Vec<(Vec<Entry>, u64, Vec<Entry>, u64)> = vec![
        (vec![], 2, vec![e(1, 1), e(2, 2)], 3),
        (vec![e(3, 2)], 3, vec![e(1, 1), e(2, 2), e(3, 2)], 3),
        // conflicts with index 1
        (vec![e(1, 2)], 1, vec![e(1, 2)], 1),
        // conflicts with index 2
        (vec![e(2, 3), e(3, 3)], 3, vec![e(1, 1), e(2, 3), e(3, 3)], 2),
    ];
    for (i, (ents, windex, wents, wunstable)) in cases.iter().enumerate() {
        let ms = MemoryStorage::new();
        ms.append(&previous).unwrap();
        let mut l = RaftLog::new(Arc::new(ms));
        assert_eq!(l.append(ents), *windex, "case {}", i);
        assert_eq!(l.entries(1, NO_LIMIT).unwrap(), *wents, "case {}", i);
        assert_eq!(l.unstable.offset, *wunstable, "case {}", i);
    }
}

#[test]
fn log_maybe_append() {
    let previous = vec![e(1, 1), e(2, 2), e(3, 3)];
    let (last_index, last_term, commit) = (3u64, 3u64, 1u64);
    struct C {
        log_term: u64,
        index: u64,
        committed: u64,
        ents: Vec<Entry>,
        wlasti: Option<u64>,
        wcommit: u64,
        wpanic: bool,
    }
    let c = |log_term, index, committed, ents: Vec<Entry>, wlasti, wcommit, wpanic| C { log_term, index, committed, ents, wlasti, wcommit, wpanic };
    let cases = vec![
        // not match: term is different
        c(last_term - 1, last_index, last_index, vec![e(last_index + 1, 4)], None, commit, false),
        // not match: index out of bound
        c(last_term, last_index + 1, last_index, vec![e(last_index + 2, 4)], None, commit, false),
        // match with the last existing entry
        c(last_term, last_index, last_index, vec![], Some(last_index), last_index, false),
        // do not increase commit higher than lastnewi
        c(last_term, last_index, last_index + 1, vec![], Some(last_index), last_index, false),
        // commit up to the commit in the message
        c(last_term, last_index, last_index - 1, vec![], Some(last_index), last_index - 1, false),
        // commit do not decrease
        c(last_term, last_index, 0, vec![], Some(last_index), commit, false),
        // commit do not decrease
        c(0, 0, last_index, vec![], Some(0), commit, false),
        c(last_term, last_index, last_index, vec![e(last_index + 1, 4)], Some(last_index + 1), last_index, false),
        c(last_term, last_index, last_index + 1, vec![e(last_index + 1, 4)], Some(last_index + 1), last_index + 1, false),
        // do not increase commit higher than lastnewi
        c(last_term, last_index, last_index + 2, vec![e(last_index + 1, 4)], Some(last_index + 1), last_index + 1, false),
        c(last_term, last_index, last_index + 2, vec![e(last_index + 1, 4), e(last_index + 2, 4)], Some(last_index + 2), last_index + 2, false),
        // match with the entry in the middle
        c(last_term - 1, last_index - 1, last_index, vec![e(last_index, 4)], Some(last_index), last_index, false),
        c(last_term - 2, last_index - 2, last_index, vec![e(last_index - 1, 4)], Some(last_index - 1), last_index - 1, false),
        c(last_term - 3, last_index - 3, last_index, vec![e(last_index - 2, 4)], Some(last_index - 2), last_index - 2, true),
        c(last_term - 2, last_index - 2, last_index, vec![e(last_index - 1, 4), e(last_index, 4)], Some(last_index), last_index, false),
    ];
    for (i, tt) in cases.into_iter().enumerate() {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut l = RaftLog::new(Arc::new(MemoryStorage::new()));
            l.append(&previous);
            l.committed = commit;
            let g = l.maybe_append(tt.index, tt.log_term, tt.committed, &tt.ents);
            (g, l.committed, l.slice(l.last_index() - tt.ents.len() as u64, l.last_index() + 1, NO_LIMIT))
        }));
        match res {
            Err(_) => assert!(tt.wpanic, "case {} panicked unexpectedly", i),
            Ok((g, gcommit, _)) => {
                assert!(!tt.wpanic, "case {} did not panic", i);
                assert_eq!(g, tt.wlasti, "case {} lasti", i);
                assert_eq!(gcommit, tt.wcommit, "case {} commit", i);
            }
        }
    }
}

#[test]
fn log_has_next_ents_and_next_ents() {
    let snapshot = snap(3, 1);
    let ents = vec![e(4, 1), e(5, 1), e(6, 1)];
    let cases: Vec<(u64, Vec<Entry>)> = vec![(0, vec![e(4, 1), e(5, 1)]), (3, vec![e(4, 1), e(5, 1)]), (4, vec![e(5, 1)]), (5, vec![])];
    for (i, (applied, wents)) in cases.iter().enumerate() {
        let ms = MemoryStorage::new();
        ms.apply_snapshot(snapshot.clone()).unwrap();
        let mut l = RaftLog::new(Arc::new(ms));
        l.append(&ents);
        l.maybe_commit(5, 1);
        l.applied_to(*applied);
        assert_eq!(l.next_ents(), *wents, "case {}", i);
        assert_eq!(l.has_next_ents(), !wents.is_empty(), "case {}", i);
    }
}

#[test]
fn log_compaction_side_effects() {
    let (last_index, unstable_index) = (1000u64, 750u64);
    let ms = MemoryStorage::new();
    for i in 1..=unstable_index {
        ms.append(&[e(i, i)]).unwrap();
    }
    let ms2 = ms.clone();
    let mut l = RaftLog::new(Arc::new(ms));
    for i in unstable_index..last_index {
        l.append(&[e(i + 1, i + 1)]);
    }
    assert!(l.maybe_commit(last_index, last_index));
    l.applied_to(l.committed);
    let offset = 500;
    ms2.compact(offset).unwrap();
    assert_eq!(l.last_index(), last_index);
    for j in offset..=l.last_index() {
        assert_eq!(l.term(j), Ok(j), "term({})", j);
    }
    for j in offset..=l.last_index() {
        assert!(l.match_term(j, j), "match_term({})", j);
    }
    let unstable = l.unstable_entries();
    assert_eq!(unstable.len(), 250);
    assert_eq!(unstable[0].index, 751);
    let prev = l.last_index();
    l.append(&[e(prev + 1, prev + 1)]);
    assert_eq!(l.last_index(), prev + 1);
    assert_eq!(l.entries(l.last_index(), NO_LIMIT).unwrap().len(), 1);
}

#[test]
fn log_stable_to_with_snap() {
    let (snapi, snapt) = (5u64, 2u64);
    let cases: Vec<(u64, u64, Vec<Entry>, u64)> = vec![
        (snapi + 1, snapt, vec![], snapi + 1),
        (snapi, snapt, vec![], snapi + 1),
        (snapi - 1, snapt, vec![], snapi + 1),
        (snapi + 1, snapt + 1, vec![], snapi + 1),
        (snapi, snapt + 1, vec![], snapi + 1),
        (snapi - 1, snapt + 1, vec![], snapi + 1),
        (snapi + 1, snapt, vec![e(snapi + 1, snapt)], snapi + 2),
        (snapi, snapt, vec![e(snapi + 1, snapt)], snapi + 1),
        (snapi - 1, snapt, vec![e(snapi + 1, snapt)], snapi + 1),
        (snapi + 1, snapt + 1, vec![e(snapi + 1, snapt)], snapi + 1),
        (snapi, snapt + 1, vec![e(snapi + 1, snapt)], snapi + 1),
        (snapi - 1, snapt + 1, vec![e(snapi + 1, snapt)], snapi + 1),
    ];
    for (i, (stablei, stablet, new_ents, wunstable)) in cases.into_iter().enumerate() {
        let ms = MemoryStorage::new();
        ms.apply_snapshot(snap(snapi, snapt)).unwrap();
        let mut l = RaftLog::new(Arc::new(ms));
        l.append(&new_ents);
        l.stable_to(stablei, stablet);
        assert_eq!(l.unstable.offset, wunstable, "case {}", i);
    }
}

#[test]
fn log_slice() {
    let (offset, num) = (100u64, 100u64);
    let (last, half) = (offset + num, offset + num / 2);
    let halfe = e(half, half);
    let ms = MemoryStorage::new();
    ms.apply_snapshot(snap(offset, 0)).unwrap();
    for i in 1..num / 2 {
        ms.append(&[e(offset + i, offset + i)]).unwrap();
    }
    let mut l = RaftLog::new(Arc::new(ms));
    for i in num / 2..num {
        l.append(&[e(offset + i, offset + i)]);
    }
    let size = halfe.size() as u64;
    // (from, to, limit, expected len or None for error kind, panic)
    assert_eq!(l.slice(offset - 1, offset + 1, NO_LIMIT), Err(RaftError::Compacted));
    assert_eq!(l.slice(offset, offset + 1, NO_LIMIT), Err(RaftError::Compacted));
    assert_eq!(l.slice(half - 1, half + 1, NO_LIMIT).unwrap(), vec![e(half - 1, half - 1), e(half, half)]);
    assert_eq!(l.slice(half, half + 1, NO_LIMIT).unwrap(), vec![e(half, half)]);
    assert_eq!(l.slice(last - 1, last, NO_LIMIT).unwrap(), vec![e(last - 1, last - 1)]);
    // limits
    assert_eq!(l.slice(half - 1, half + 1, 0).unwrap().len(), 1);
    assert_eq!(l.slice(half - 1, half + 1, size + 1).unwrap().len(), 1);
    assert_eq!(l.slice(half - 2, half + 1, size + 1).unwrap().len(), 1);
    assert_eq!(l.slice(half - 1, half + 1, size * 2).unwrap().len(), 2);
    assert_eq!(l.slice(half - 1, half + 2, size * 3).unwrap().len(), 3);
    assert_eq!(l.slice(half, half + 2, size).unwrap().len(), 1);
    assert_eq!(l.slice(half, half + 2, size * 2).unwrap().len(), 2);
    // out of bound panics
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| l.slice(last, last + 1, NO_LIMIT)));
    assert!(r.is_err());
}

#[test]
fn log_term_outside_range_is_zero() {
    let offset = 100u64;
    let ms = MemoryStorage::new();
    ms.apply_snapshot(snap(offset, 1)).unwrap();
    let mut l = RaftLog::new(Arc::new(ms));
    for i in 1..20u64 {
        l.append(&[e(offset + i, i)]);
    }
    assert_eq!(l.term(offset - 1), Ok(0));
    assert_eq!(l.term(offset), Ok(1));
    assert_eq!(l.term(offset + 19), Ok(19));
    assert_eq!(l.term(offset + 20), Ok(0));
}

// ---- log_unstable_test.go

#[test]
fn unstable_maybe_first_last_term() {
    let u = Unstable { entries: vec![e(5, 1)], offset: 5, snapshot: None };
    assert_eq!(u.maybe_first_index(), None);
    assert_eq!(u.maybe_last_index(), Some(5));
    assert_eq!(u.maybe_term(5), Some(1));
    assert_eq!(u.maybe_term(6), None);
    assert_eq!(u.maybe_term(4), None);
    let u = Unstable { entries: vec![e(5, 1)], offset: 5, snapshot: Some(snap(4, 1)) };
    assert_eq!(u.maybe_first_index(), Some(5));
    assert_eq!(u.maybe_last_index(), Some(5));
    assert_eq!(u.maybe_term(4), Some(1));
    assert_eq!(u.maybe_term(3), None);
    let u = Unstable { entries: vec![], offset: 5, snapshot: Some(snap(4, 1)) };
    assert_eq!(u.maybe_last_index(), Some(4));
    assert_eq!(u.maybe_term(5), None);
    assert_eq!(u.maybe_term(4), Some(1));
    let u = Unstable::default();
    assert_eq!(u.maybe_last_index(), None);
}

#[test]
fn unstable_stable_to_and_truncate_and_append() {
    let mut u = Unstable { entries: vec![e(5, 1), e(6, 1)], offset: 5, snapshot: None };
    u.stable_to(5, 1);
    assert_eq!((u.offset, u.entries.len()), (6, 1));
    // term mismatch leaves it
    let mut u = Unstable { entries: vec![e(5, 1)], offset: 5, snapshot: None };
    u.stable_to(5, 2);
    assert_eq!((u.offset, u.entries.len()), (5, 1));
    // index out of range
    u.stable_to(6, 1);
    assert_eq!((u.offset, u.entries.len()), (5, 1));
    // append direct
    let mut u = Unstable { entries: vec![e(5, 1)], offset: 5, snapshot: None };
    u.truncate_and_append(&[e(6, 1), e(7, 1)]);
    assert_eq!((u.offset, u.entries.len()), (5, 3));
    // replace the unstable entries
    let mut u = Unstable { entries: vec![e(5, 1)], offset: 5, snapshot: None };
    u.truncate_and_append(&[e(5, 2), e(6, 2)]);
    assert_eq!((u.offset, u.entries.clone()), (5, vec![e(5, 2), e(6, 2)]));
    let mut u = Unstable { entries: vec![e(5, 1)], offset: 5, snapshot: None };
    u.truncate_and_append(&[e(4, 2), e(5, 2), e(6, 2)]);
    assert_eq!((u.offset, u.entries.clone()), (4, vec![e(4, 2), e(5, 2), e(6, 2)]));
    // truncate the existing entries and append
    let mut u = Unstable { entries: vec![e(5, 1), e(6, 1), e(7, 1)], offset: 5, snapshot: None };
    u.truncate_and_append(&[e(6, 2)]);
    assert_eq!((u.offset, u.entries.clone()), (5, vec![e(5, 1), e(6, 2)]));
    let mut u = Unstable { entries: vec![e(5, 1), e(6, 1), e(7, 1)], offset: 5, snapshot: None };
    u.truncate_and_append(&[e(7, 2), e(8, 2)]);
    assert_eq!((u.offset, u.entries.clone()), (5, vec![e(5, 1), e(6, 1), e(7, 2), e(8, 2)]));
}

#[test]
fn unstable_restore_and_stable_snap() {
    let mut u = Unstable { entries: vec![e(5, 1)], offset: 5, snapshot: Some(snap(4, 1)) };
    u.restore(snap(6, 2));
    assert_eq!((u.offset, u.entries.len(), u.snapshot.clone()), (7, 0, Some(snap(6, 2))));
    u.stable_snap_to(5);
    assert!(u.snapshot.is_some());
    u.stable_snap_to(6);
    assert!(u.snapshot.is_none());
}

// ---- progress_test.go

#[test]
fn progress_inflights_add_and_free() {
    let mut inf = Inflights::new(10);
    for i in 0..5 {
        inf.add(i);
    }
    assert_eq!(inf.count(), 5);
    for i in 5..10 {
        inf.add(i);
    }
    assert_eq!(inf.count(), 10);
    assert!(inf.full());
    inf.free_to(4);
    assert_eq!(inf.count(), 5);
    inf.free_to(8);
    assert_eq!(inf.count(), 1);
    // rotating buffer
    for i in 10..15 {
        inf.add(i);
    }
    assert_eq!(inf.count(), 6);
    inf.free_to(12);
    assert_eq!(inf.count(), 2);
    inf.free_to(14);
    assert_eq!(inf.count(), 0);
}

#[test]
fn progress_inflights_free_first_one() {
    let mut inf = Inflights::new(10);
    for i in 0..10 {
        inf.add(i);
    }
    inf.free_first_one();
    assert_eq!(inf.count(), 9);
    inf.free_to(5);
    assert_eq!(inf.count(), 4);
}

#[test]
fn progress_state_transitions() {
    let mut p = Progress::new(5, 3, 4, false);
    assert!(p.maybe_update(4));
    assert!(!p.maybe_update(4));
    assert_eq!((p.matched, p.next), (4, 5));
    p.become_replicate();
    assert_eq!(p.state, ProgressState::Replicate);
    assert_eq!(p.next, 5);
    // stale rejection in replicate
    assert!(!p.maybe_decr_to(3, 10));
    assert!(p.maybe_decr_to(5, 10));
    assert_eq!(p.next, 5);
    p.become_probe();
    assert_eq!(p.state, ProgressState::Probe);
    // rejection that does not match next-1 is stale in probe
    assert!(!p.maybe_decr_to(2, 10));
    assert!(p.maybe_decr_to(4, 10));
    assert_eq!(p.next, 4);
    p.become_snapshot(10);
    assert!(p.is_paused());
    assert!(!p.need_snapshot_abort());
    p.maybe_update(10);
    assert!(p.need_snapshot_abort());
    p.become_probe();
    assert_eq!(p.next, 11);
}
