//! `raft/storage.go`: the stable storage interface of raft and `MemoryStorage`.

use super::util::limit_size;
use super::RaftError;
use crate::pb::{ConfState, Entry, HardState, Snapshot};
use std::sync::{Arc, Mutex};

/// `raft.Storage`: stable storage the raft log reads from.
pub trait Storage: Send + Sync {
    /// Returns the saved `HardState` and `ConfState`.
    fn initial_state(&self) -> Result<(HardState, ConfState), RaftError>;
    /// Returns a slice of log entries in the range `[lo, hi)`, limited to `max_size` bytes.
    fn entries(&self, lo: u64, hi: u64, max_size: u64) -> Result<Vec<Entry>, RaftError>;
    /// Returns the term of entry `i`, which must be in the range `[first_index-1, last_index]`.
    fn term(&self, i: u64) -> Result<u64, RaftError>;
    fn last_index(&self) -> Result<u64, RaftError>;
    fn first_index(&self) -> Result<u64, RaftError>;
    fn snapshot(&self) -> Result<Snapshot, RaftError>;
}

#[derive(Debug)]
struct Inner {
    hard_state: HardState,
    snapshot: Snapshot,
    /// `ents[i]` has raft log position `i + snapshot.metadata.index`
    ents: Vec<Entry>,
}

impl Inner {
    fn last_index(&self) -> u64 {
        self.ents[0].index + self.ents.len() as u64 - 1
    }
    fn first_index(&self) -> u64 {
        self.ents[0].index + 1
    }
}

/// `raft.MemoryStorage`; cloning shares the same storage (Go passes the pointer).
#[derive(Clone, Debug)]
pub struct MemoryStorage {
    inner: Arc<Mutex<Inner>>,
}

impl Default for MemoryStorage {
    fn default() -> Self {
        MemoryStorage::new()
    }
}

impl MemoryStorage {
    pub fn new() -> MemoryStorage {
        MemoryStorage {
            // When starting from scratch populate the list with a dummy entry at term zero.
            inner: Arc::new(Mutex::new(Inner {
                hard_state: HardState::default(),
                snapshot: Snapshot::default(),
                ents: vec![Entry::default()],
            })),
        }
    }

    pub fn set_hard_state(&self, st: HardState) -> Result<(), RaftError> {
        self.inner.lock().unwrap().hard_state = st;
        Ok(())
    }

    /// Overwrites the contents of this storage object with those of the given snapshot.
    pub fn apply_snapshot(&self, snap: Snapshot) -> Result<(), RaftError> {
        let mut ms = self.inner.lock().unwrap();
        // handle check for old snapshot being applied
        let ms_index = ms.snapshot.metadata.index;
        let snap_index = snap.metadata.index;
        if ms_index >= snap_index {
            return Err(RaftError::SnapOutOfDate);
        }
        ms.ents = vec![Entry { term: snap.metadata.term, index: snap.metadata.index, ..Default::default() }];
        ms.snapshot = snap;
        Ok(())
    }

    /// Makes a snapshot which can be retrieved with `snapshot()` and can be used to
    /// reconstruct the state at that point.
    pub fn create_snapshot(&self, i: u64, cs: Option<&ConfState>, data: Vec<u8>) -> Result<Snapshot, RaftError> {
        let mut ms = self.inner.lock().unwrap();
        if i <= ms.snapshot.metadata.index {
            return Err(RaftError::SnapOutOfDate);
        }
        let offset = ms.ents[0].index;
        if i > ms.last_index() {
            panic!("snapshot {} is out of bound lastindex({})", i, ms.last_index());
        }
        ms.snapshot.metadata.index = i;
        ms.snapshot.metadata.term = ms.ents[(i - offset) as usize].term;
        if let Some(cs) = cs {
            ms.snapshot.metadata.conf_state = cs.clone();
        }
        ms.snapshot.data = Some(data);
        Ok(ms.snapshot.clone())
    }

    /// Discards all log entries prior to `compact_index`.
    pub fn compact(&self, compact_index: u64) -> Result<(), RaftError> {
        let mut ms = self.inner.lock().unwrap();
        let offset = ms.ents[0].index;
        if compact_index <= offset {
            return Err(RaftError::Compacted);
        }
        if compact_index > ms.last_index() {
            panic!("compact {} is out of bound lastindex({})", compact_index, ms.last_index());
        }
        let i = (compact_index - offset) as usize;
        let mut ents = Vec::with_capacity(1 + ms.ents.len() - i);
        ents.push(Entry { index: ms.ents[i].index, term: ms.ents[i].term, ..Default::default() });
        ents.extend_from_slice(&ms.ents[i + 1..]);
        ms.ents = ents;
        Ok(())
    }

    /// Adds new entries to the log (truncating conflicting suffixes).
    pub fn append(&self, entries: &[Entry]) -> Result<(), RaftError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut ms = self.inner.lock().unwrap();
        let first = ms.first_index();
        let last = entries[0].index + entries.len() as u64 - 1;
        // shortcut if there is no new entry.
        if last < first {
            return Ok(());
        }
        // truncate compacted entries
        let mut entries = entries;
        if first > entries[0].index {
            entries = &entries[(first - entries[0].index) as usize..];
        }
        let offset = entries[0].index - ms.ents[0].index;
        let len = ms.ents.len() as u64;
        if len > offset {
            ms.ents.truncate(offset as usize);
            ms.ents.extend_from_slice(entries);
        } else if len == offset {
            ms.ents.extend_from_slice(entries);
        } else {
            panic!("missing log entry [last: {}, append at: {}]", ms.last_index(), entries[0].index);
        }
        Ok(())
    }
}

impl Storage for MemoryStorage {
    fn initial_state(&self) -> Result<(HardState, ConfState), RaftError> {
        let ms = self.inner.lock().unwrap();
        Ok((ms.hard_state, ms.snapshot.metadata.conf_state.clone()))
    }

    fn entries(&self, lo: u64, hi: u64, max_size: u64) -> Result<Vec<Entry>, RaftError> {
        let ms = self.inner.lock().unwrap();
        let offset = ms.ents[0].index;
        if lo <= offset {
            return Err(RaftError::Compacted);
        }
        if hi > ms.last_index() + 1 {
            panic!("entries' hi({}) is out of bound lastindex({})", hi, ms.last_index());
        }
        // only contains dummy entries.
        if ms.ents.len() == 1 {
            return Err(RaftError::Unavailable);
        }
        let ents = &ms.ents[(lo - offset) as usize..(hi - offset) as usize];
        Ok(limit_size(ents, max_size).to_vec())
    }

    fn term(&self, i: u64) -> Result<u64, RaftError> {
        let ms = self.inner.lock().unwrap();
        let offset = ms.ents[0].index;
        if i < offset {
            return Err(RaftError::Compacted);
        }
        if (i - offset) as usize >= ms.ents.len() {
            return Err(RaftError::Unavailable);
        }
        Ok(ms.ents[(i - offset) as usize].term)
    }

    fn last_index(&self) -> Result<u64, RaftError> {
        Ok(self.inner.lock().unwrap().last_index())
    }

    fn first_index(&self) -> Result<u64, RaftError> {
        Ok(self.inner.lock().unwrap().first_index())
    }

    fn snapshot(&self) -> Result<Snapshot, RaftError> {
        Ok(self.inner.lock().unwrap().snapshot.clone())
    }
}
