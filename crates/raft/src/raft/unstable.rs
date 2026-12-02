//! `raft/log_unstable.go`: entries and a snapshot not yet written to stable storage.

use crate::pb::{Entry, Snapshot};

#[derive(Default, Debug)]
pub struct Unstable {
    /// The incoming unstable snapshot, if any.
    pub snapshot: Option<Snapshot>,
    /// All entries that have not yet been written to storage.
    pub entries: Vec<Entry>,
    pub offset: u64,
}

impl Unstable {
    /// Index of the first possible entry in `entries` if it has a snapshot.
    pub fn maybe_first_index(&self) -> Option<u64> {
        self.snapshot.as_ref().map(|s| s.metadata.index + 1)
    }

    /// Index of the last possible entry in `entries` if it has at least one entry or a snapshot.
    pub fn maybe_last_index(&self) -> Option<u64> {
        if !self.entries.is_empty() {
            return Some(self.offset + self.entries.len() as u64 - 1);
        }
        self.snapshot.as_ref().map(|s| s.metadata.index)
    }

    pub fn maybe_term(&self, i: u64) -> Option<u64> {
        if i < self.offset {
            if let Some(s) = &self.snapshot {
                if s.metadata.index == i {
                    return Some(s.metadata.term);
                }
            }
            return None;
        }
        let last = self.maybe_last_index()?;
        if i > last {
            return None;
        }
        Some(self.entries[(i - self.offset) as usize].term)
    }

    pub fn stable_to(&mut self, i: u64, t: u64) {
        let gt = match self.maybe_term(i) {
            Some(gt) => gt,
            None => return,
        };
        // if i < offset, term is matched with the snapshot; only update the unstable entries if
        // term is matched with an unstable entry.
        if gt == t && i >= self.offset {
            self.entries.drain(..(i + 1 - self.offset) as usize);
            self.offset = i + 1;
            self.shrink_entries_array();
        }
    }

    fn shrink_entries_array(&mut self) {
        // Go reallocates when the array wastes more than half of its capacity
        if self.entries.is_empty() {
            self.entries = Vec::new();
        } else if self.entries.len() * 2 < self.entries.capacity() {
            self.entries.shrink_to_fit();
        }
    }

    pub fn stable_snap_to(&mut self, i: u64) {
        if let Some(s) = &self.snapshot {
            if s.metadata.index == i {
                self.snapshot = None;
            }
        }
    }

    pub fn restore(&mut self, s: Snapshot) {
        self.offset = s.metadata.index + 1;
        self.entries = Vec::new();
        self.snapshot = Some(s);
    }

    pub fn truncate_and_append(&mut self, ents: &[Entry]) {
        let after = ents[0].index;
        if after == self.offset + self.entries.len() as u64 {
            // after is the next index in the entries: directly append
            self.entries.extend_from_slice(ents);
        } else if after <= self.offset {
            log::info!("replace the unstable entries from index {}", after);
            // The log is being truncated to before our current offset portion, so set the
            // offset and replace the entries
            self.offset = after;
            self.entries = ents.to_vec();
        } else {
            // truncate to after and copy to u.entries then append
            log::info!("truncate the unstable entries before index {}", after);
            let kept = self.slice(self.offset, after).to_vec();
            self.entries = kept;
            self.entries.extend_from_slice(ents);
        }
    }

    pub fn slice(&self, lo: u64, hi: u64) -> &[Entry] {
        self.must_check_out_of_bounds(lo, hi);
        &self.entries[(lo - self.offset) as usize..(hi - self.offset) as usize]
    }

    /// `u.offset <= lo <= hi <= u.offset+len(u.entries)`
    fn must_check_out_of_bounds(&self, lo: u64, hi: u64) {
        if lo > hi {
            panic!("invalid unstable.slice {} > {}", lo, hi);
        }
        let upper = self.offset + self.entries.len() as u64;
        if lo < self.offset || hi > upper {
            panic!("unstable.slice[{},{}) out of bound [{},{}]", lo, hi, self.offset, upper);
        }
    }
}
