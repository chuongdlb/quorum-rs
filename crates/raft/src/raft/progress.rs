//! `raft/progress.go`: the leader's view of a follower.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressState {
    /// The leader sends at most one replication message per heartbeat interval and probes the
    /// follower's actual progress.
    Probe,
    /// The leader optimistically increases `next` to the latest entry sent and streams.
    Replicate,
    /// The leader has sent a snapshot and waits for the follower.
    Snapshot,
}

impl fmt::Display for ProgressState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProgressState::Probe => write!(f, "ProgressStateProbe"),
            ProgressState::Replicate => write!(f, "ProgressStateReplicate"),
            ProgressState::Snapshot => write!(f, "ProgressStateSnapshot"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub matched: u64,
    pub next: u64,
    pub state: ProgressState,
    /// Paused is used in `Probe`: the leader stops sending replication messages until a
    /// heartbeat response resumes it.
    pub paused: bool,
    /// Index of the snapshot sent while in `Snapshot` state.
    pub pending_snapshot: u64,
    /// Whether the progress received a message from the follower during the last election
    /// timeout.
    pub recent_active: bool,
    pub ins: Inflights,
    pub is_learner: bool,
}

impl Progress {
    pub fn new(next: u64, matched: u64, max_inflight: usize, is_learner: bool) -> Progress {
        Progress {
            matched,
            next,
            state: ProgressState::Probe,
            paused: false,
            pending_snapshot: 0,
            recent_active: false,
            ins: Inflights::new(max_inflight),
            is_learner,
        }
    }

    fn reset_state(&mut self, state: ProgressState) {
        self.paused = false;
        self.pending_snapshot = 0;
        self.state = state;
        self.ins.reset();
    }

    pub fn become_probe(&mut self) {
        // If the original state is ProgressStateSnapshot, progress knows that the pending
        // snapshot has been sent to this peer successfully, then probes from pendingSnapshot+1.
        if self.state == ProgressState::Snapshot {
            let pending = self.pending_snapshot;
            self.reset_state(ProgressState::Probe);
            self.next = (self.matched + 1).max(pending + 1);
        } else {
            self.reset_state(ProgressState::Probe);
            self.next = self.matched + 1;
        }
    }

    pub fn become_replicate(&mut self) {
        self.reset_state(ProgressState::Replicate);
        self.next = self.matched + 1;
    }

    pub fn become_snapshot(&mut self, snapshoti: u64) {
        self.reset_state(ProgressState::Snapshot);
        self.pending_snapshot = snapshoti;
    }

    /// `maybeUpdate`: returns false if the given n index comes from an outdated message.
    pub fn maybe_update(&mut self, n: u64) -> bool {
        let mut updated = false;
        if self.matched < n {
            self.matched = n;
            updated = true;
            self.resume();
        }
        if self.next < n + 1 {
            self.next = n + 1;
        }
        updated
    }

    pub fn optimistic_update(&mut self, n: u64) {
        self.next = n + 1;
    }

    /// `maybeDecrTo`: returns false if the given rejected index comes from an out of order
    /// message.
    pub fn maybe_decr_to(&mut self, rejected: u64, last: u64) -> bool {
        if self.state == ProgressState::Replicate {
            // the rejection must be stale if the progress has matched and "rejected" is smaller
            // than "match".
            if rejected <= self.matched {
                return false;
            }
            // directly decrease next to match + 1
            self.next = self.matched + 1;
            return true;
        }
        // the rejection must be stale if "rejected" does not match next - 1
        if self.next - 1 != rejected {
            return false;
        }
        self.next = rejected.min(last + 1);
        if self.next < 1 {
            self.next = 1;
        }
        self.resume();
        true
    }

    pub fn pause(&mut self) {
        self.paused = true;
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// `IsPaused`: whether sending log entries to this node has been paused.
    pub fn is_paused(&self) -> bool {
        match self.state {
            ProgressState::Probe => self.paused,
            ProgressState::Replicate => self.ins.full(),
            ProgressState::Snapshot => true,
        }
    }

    pub fn snapshot_failure(&mut self) {
        self.pending_snapshot = 0;
    }

    /// `needSnapshotAbort`: true if in snapshot state and `match` has caught up to the pending
    /// snapshot index.
    pub fn need_snapshot_abort(&self) -> bool {
        self.state == ProgressState::Snapshot && self.matched >= self.pending_snapshot
    }
}

impl fmt::Display for Progress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "next = {}, match = {}, state = {}, waiting = {}, pendingSnapshot = {}",
            self.next,
            self.matched,
            self.state,
            self.is_paused(),
            self.pending_snapshot
        )
    }
}

/// `inflights`: a ring buffer of the indexes of in-flight append messages.
#[derive(Clone, Debug)]
pub struct Inflights {
    /// the starting index in the buffer
    start: usize,
    /// number of inflights in the buffer
    count: usize,
    /// the size of the buffer
    size: usize,
    /// ring buffer contents (grown on demand, like Go)
    buffer: Vec<u64>,
}

impl Inflights {
    pub fn new(size: usize) -> Inflights {
        Inflights { start: 0, count: 0, size, buffer: Vec::new() }
    }

    pub fn add(&mut self, inflight: u64) {
        if self.full() {
            panic!("cannot add into a full inflights");
        }
        let mut next = self.start + self.count;
        if next >= self.size {
            next -= self.size;
        }
        if next >= self.buffer.len() {
            self.grow_buf();
        }
        self.buffer[next] = inflight;
        self.count += 1;
    }

    fn grow_buf(&mut self) {
        let mut new_size = self.buffer.len() * 2;
        if new_size == 0 {
            new_size = 1;
        } else if new_size > self.size {
            new_size = self.size;
        }
        self.buffer.resize(new_size, 0);
    }

    /// `freeTo`: frees the inflights smaller or equal to the given `to` flight.
    pub fn free_to(&mut self, to: u64) {
        if self.count == 0 || to < self.buffer[self.start] {
            // out of the left side of the window
            return;
        }
        let mut idx = self.start;
        let mut i = 0;
        while i < self.count {
            if to < self.buffer[idx] {
                // found the first large inflight
                break;
            }
            // increase index and maybe rotate
            idx += 1;
            if idx >= self.size {
                idx -= self.size;
            }
            i += 1;
        }
        // free i inflights and set new start index
        self.count -= i;
        self.start = idx;
        if self.count == 0 {
            // inflights is empty, reset the start index so that we don't grow the buffer
            // unnecessarily
            self.start = 0;
        }
    }

    pub fn free_first_one(&mut self) {
        let first = self.buffer[self.start];
        self.free_to(first);
    }

    pub fn full(&self) -> bool {
        self.count == self.size
    }

    pub fn reset(&mut self) {
        self.count = 0;
        self.start = 0;
    }

    pub fn count(&self) -> usize {
        self.count
    }
}
