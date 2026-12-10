//! `raft/log.go`: the raft log (stable storage plus the unstable tail).

use super::storage::Storage;
use super::unstable::Unstable;
use super::util::limit_size;
use super::{RaftError, NO_LIMIT};
use crate::pb::{Entry, Snapshot};
use std::sync::Arc;

pub struct RaftLog {
    /// storage contains all stable entries since the last snapshot.
    pub storage: Arc<dyn Storage>,
    /// unstable contains all unstable entries and snapshot; they will be saved into storage.
    pub unstable: Unstable,
    /// committed is the highest log position that is known to be in stable storage on a quorum
    /// of nodes.
    pub committed: u64,
    /// applied is the highest log position that the application has been instructed to apply
    /// to its state machine. Invariant: applied <= committed
    pub applied: u64,
}

impl RaftLog {
    /// `newLog`: returns a log using the given storage; it recovers the log to the state that
    /// it just commits and applies the latest snapshot.
    pub fn new(storage: Arc<dyn Storage>) -> RaftLog {
        let first_index = storage.first_index().expect("first_index");
        let last_index = storage.last_index().expect("last_index");
        RaftLog {
            storage,
            unstable: Unstable { offset: last_index + 1, ..Default::default() },
            committed: first_index - 1,
            applied: first_index - 1,
        }
    }

    pub fn to_string(&self) -> String {
        format!(
            "committed={}, applied={}, unstable.offset={}, len(unstable.Entries)={}",
            self.committed,
            self.applied,
            self.unstable.offset,
            self.unstable.entries.len()
        )
    }

    /// `maybeAppend`: returns `(last new index, true)` if the entries could be appended.
    pub fn maybe_append(&mut self, index: u64, log_term: u64, committed: u64, ents: &[Entry]) -> Option<u64> {
        if self.match_term(index, log_term) {
            let lastnewi = index + ents.len() as u64;
            let ci = self.find_conflict(ents);
            if ci == 0 {
            } else if ci <= self.committed {
                panic!("entry {} conflict with committed entry [committed({})]", ci, self.committed);
            } else {
                let offset = index + 1;
                self.append(&ents[(ci - offset) as usize..]);
            }
            self.commit_to(committed.min(lastnewi));
            return Some(lastnewi);
        }
        None
    }

    pub fn append(&mut self, ents: &[Entry]) -> u64 {
        if ents.is_empty() {
            return self.last_index();
        }
        let after = ents[0].index - 1;
        if after < self.committed {
            panic!("after({}) is out of range [committed({})]", after, self.committed);
        }
        self.unstable.truncate_and_append(ents);
        self.last_index()
    }

    /// `findConflict`: finds the index of the conflict (first entry that exists in the log with
    /// a different term, or the first entry not in the log), 0 if there is none.
    pub fn find_conflict(&self, ents: &[Entry]) -> u64 {
        for ne in ents {
            if !self.match_term(ne.index, ne.term) {
                if ne.index <= self.last_index() {
                    log::info!(
                        "found conflict at index {} [existing term: {}, conflicting term: {}]",
                        ne.index,
                        self.zero_term_on_err_compacted(self.term(ne.index)),
                        ne.term
                    );
                }
                return ne.index;
            }
        }
        0
    }

    pub fn unstable_entries(&self) -> Vec<Entry> {
        self.unstable.entries.clone()
    }

    /// `nextEnts`: returns all the available entries for execution (committed, not applied).
    pub fn next_ents(&self) -> Vec<Entry> {
        let off = (self.applied + 1).max(self.first_index());
        if self.committed + 1 > off {
            return self
                .slice(off, self.committed + 1, NO_LIMIT)
                .unwrap_or_else(|e| panic!("unexpected error when getting unapplied entries ({})", e));
        }
        Vec::new()
    }

    pub fn has_next_ents(&self) -> bool {
        let off = (self.applied + 1).max(self.first_index());
        self.committed + 1 > off
    }

    pub fn snapshot(&self) -> Result<Snapshot, RaftError> {
        if let Some(s) = &self.unstable.snapshot {
            return Ok(s.clone());
        }
        self.storage.snapshot()
    }

    pub fn first_index(&self) -> u64 {
        if let Some(i) = self.unstable.maybe_first_index() {
            return i;
        }
        self.storage.first_index().expect("first_index")
    }

    pub fn last_index(&self) -> u64 {
        if let Some(i) = self.unstable.maybe_last_index() {
            return i;
        }
        self.storage.last_index().expect("last_index")
    }

    pub fn commit_to(&mut self, tocommit: u64) {
        // never decrease commit
        if self.committed < tocommit {
            if self.last_index() < tocommit {
                panic!(
                    "tocommit({}) is out of range [lastIndex({})]. Was the raft log corrupted, truncated, or lost?",
                    tocommit,
                    self.last_index()
                );
            }
            self.committed = tocommit;
        }
    }

    pub fn applied_to(&mut self, i: u64) {
        if i == 0 {
            return;
        }
        if self.committed < i || i < self.applied {
            panic!("applied({}) is out of range [prevApplied({}), committed({})]", i, self.applied, self.committed);
        }
        self.applied = i;
    }

    pub fn stable_to(&mut self, i: u64, t: u64) {
        self.unstable.stable_to(i, t)
    }

    pub fn stable_snap_to(&mut self, i: u64) {
        self.unstable.stable_snap_to(i)
    }

    pub fn last_term(&self) -> u64 {
        self.term(self.last_index()).unwrap_or_else(|e| panic!("unexpected error when getting the last term ({})", e))
    }

    /// `term`: the term of entry `i`; 0 outside `[firstIndex-1, lastIndex]` (no error).
    pub fn term(&self, i: u64) -> Result<u64, RaftError> {
        // the valid term range is [index of dummy entry, last index]
        let dummy_index = self.first_index() - 1;
        if i < dummy_index || i > self.last_index() {
            // TODO: return an error instead?
            return Ok(0);
        }
        if let Some(t) = self.unstable.maybe_term(i) {
            return Ok(t);
        }
        match self.storage.term(i) {
            Ok(t) => Ok(t),
            Err(e @ RaftError::Compacted) | Err(e @ RaftError::Unavailable) => Err(e),
            Err(e) => panic!("{}", e),
        }
    }

    pub fn entries(&self, i: u64, max_size: u64) -> Result<Vec<Entry>, RaftError> {
        if i > self.last_index() {
            return Ok(Vec::new());
        }
        self.slice(i, self.last_index() + 1, max_size)
    }

    /// `allEntries`: returns all entries in the log.
    pub fn all_entries(&self) -> Vec<Entry> {
        match self.entries(self.first_index(), NO_LIMIT) {
            Ok(e) => e,
            // try again if there was a racing compaction
            Err(RaftError::Compacted) => self.all_entries(),
            Err(e) => panic!("{}", e),
        }
    }

    /// `isUpToDate`: determines if the given (lastIndex, term) log is more up-to-date.
    pub fn is_up_to_date(&self, lasti: u64, term: u64) -> bool {
        term > self.last_term() || (term == self.last_term() && lasti >= self.last_index())
    }

    pub fn match_term(&self, i: u64, term: u64) -> bool {
        match self.term(i) {
            Ok(t) => t == term,
            Err(_) => false,
        }
    }

    pub fn maybe_commit(&mut self, max_index: u64, term: u64) -> bool {
        if max_index > self.committed && self.zero_term_on_err_compacted(self.term(max_index)) == term {
            self.commit_to(max_index);
            return true;
        }
        false
    }

    pub fn restore(&mut self, s: Snapshot) {
        log::info!(
            "log [{}] starts to restore snapshot [index: {}, term: {}]",
            self.to_string(),
            s.metadata.index,
            s.metadata.term
        );
        self.committed = s.metadata.index;
        self.unstable.restore(s);
    }

    /// `slice`: returns a slice of log entries from lo through hi-1, inclusive.
    pub fn slice(&self, lo: u64, hi: u64, max_size: u64) -> Result<Vec<Entry>, RaftError> {
        self.must_check_out_of_bounds(lo, hi)?;
        if lo == hi {
            return Ok(Vec::new());
        }
        let mut ents: Vec<Entry> = Vec::new();
        if lo < self.unstable.offset {
            let stored = match self.storage.entries(lo, hi.min(self.unstable.offset), max_size) {
                Ok(s) => s,
                Err(RaftError::Compacted) => return Err(RaftError::Compacted),
                Err(RaftError::Unavailable) => {
                    panic!("entries[{}:{}) is unavailable from storage", lo, hi.min(self.unstable.offset))
                }
                Err(e) => panic!("{}", e),
            };
            // check if ents has reached the size limitation
            if (stored.len() as u64) < hi.min(self.unstable.offset) - lo {
                return Ok(stored);
            }
            ents = stored;
        }
        if hi > self.unstable.offset {
            let unstable = self.unstable.slice(lo.max(self.unstable.offset), hi);
            ents.extend_from_slice(unstable);
        }
        let n = limit_size(&ents, max_size).len();
        ents.truncate(n);
        Ok(ents)
    }

    /// `l.firstIndex <= lo <= hi <= l.firstIndex + len(l.entries)`
    fn must_check_out_of_bounds(&self, lo: u64, hi: u64) -> Result<(), RaftError> {
        if lo > hi {
            panic!("invalid slice {} > {}", lo, hi);
        }
        let fi = self.first_index();
        if lo < fi {
            return Err(RaftError::Compacted);
        }
        let length = self.last_index() + 1 - fi;
        if lo < fi || hi > fi + length {
            panic!("slice[{},{}) out of bound [{},{}]", lo, hi, fi, self.last_index());
        }
        Ok(())
    }

    pub fn zero_term_on_err_compacted(&self, r: Result<u64, RaftError>) -> u64 {
        match r {
            Ok(t) => t,
            Err(RaftError::Compacted) => 0,
            Err(e) => panic!("unexpected error ({})", e),
        }
    }
}
