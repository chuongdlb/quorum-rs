//! Go `p2p/enode/iter.go`: node iterators.

use super::{Node, ID};
use quorum_common::duration::Duration;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// Go `enode.Iterator`: represents a sequence of nodes. `next` moves to the next node in the
/// sequence. It returns false when the sequence has ended or the iterator is closed. `close`
/// may be called concurrently with `next` and `node`, and interrupts `next` if it is blocked.
pub trait NodeIterator: Send + Sync {
    /// Moves to the next node.
    fn next(&self) -> bool;
    /// Returns the current node.
    fn node(&self) -> Option<Node>;
    /// Ends the iterator.
    fn close(&self);
}

/// Go `ReadNodes`: reads at most n nodes from the given iterator. The return value contains
/// no duplicates and no nil values. To prevent looping indefinitely for small repeating node
/// sequences, this function calls `next` at most n times.
pub fn read_nodes(it: &dyn NodeIterator, n: usize) -> Vec<Node> {
    let mut seen: HashMap<ID, Node> = HashMap::with_capacity(n);
    let mut i = 0;
    while i < n && it.next() {
        // Remove duplicates, keeping the node with higher seq.
        if let Some(node) = it.node() {
            match seen.get(&node.id()) {
                Some(prev) if prev.seq() > node.seq() => {}
                _ => {
                    seen.insert(node.id(), node);
                }
            }
        }
        i += 1;
    }
    seen.into_values().collect()
}

/// Go `IterNodes`: creates an iterator which walks through the given nodes once.
pub fn iter_nodes(nodes: Vec<Node>) -> SliceIter {
    SliceIter { inner: Mutex::new(SliceState { nodes, index: -1, cycle: false }) }
}

/// Go `CycleNodes`: creates an iterator which cycles through the given nodes indefinitely.
pub fn cycle_nodes(nodes: Vec<Node>) -> SliceIter {
    SliceIter { inner: Mutex::new(SliceState { nodes, index: -1, cycle: true }) }
}

struct SliceState {
    nodes: Vec<Node>,
    index: isize,
    cycle: bool,
}

/// Go `sliceIter`.
pub struct SliceIter {
    inner: Mutex<SliceState>,
}

impl NodeIterator for SliceIter {
    fn next(&self) -> bool {
        let mut it = self.inner.lock().unwrap();
        if it.nodes.is_empty() {
            return false;
        }
        it.index += 1;
        if it.index as usize == it.nodes.len() {
            if it.cycle {
                it.index = 0;
            } else {
                it.nodes.clear();
                return false;
            }
        }
        true
    }

    fn node(&self) -> Option<Node> {
        let it = self.inner.lock().unwrap();
        if it.nodes.is_empty() {
            return None;
        }
        it.nodes.get(it.index.max(0) as usize).cloned()
    }

    fn close(&self) {
        self.inner.lock().unwrap().nodes.clear();
    }
}

/// Go `enode.Filter`: wraps an iterator such that `next` only returns nodes for which the
/// `check` function returns true.
pub fn filter(it: Box<dyn NodeIterator>, check: impl Fn(&Node) -> bool + Send + Sync + 'static) -> FilterIter {
    FilterIter { it, check: Box::new(check) }
}

/// Go `filterIter`.
pub struct FilterIter {
    it: Box<dyn NodeIterator>,
    check: Box<dyn Fn(&Node) -> bool + Send + Sync>,
}

impl NodeIterator for FilterIter {
    fn next(&self) -> bool {
        while self.it.next() {
            if let Some(n) = self.it.node() {
                if (self.check)(&n) {
                    return true;
                }
            }
        }
        false
    }
    fn node(&self) -> Option<Node> {
        self.it.node()
    }
    fn close(&self) {
        self.it.close()
    }
}

struct MixSource {
    id: u64,
    it: Arc<dyn NodeIterator>,
    /// Node offered by the source's reader thread, waiting to be taken.
    slot: Option<Node>,
    done: bool,
    timeout: Duration,
}

struct MixState {
    sources: Vec<MixSource>,
    last: usize,
    closed: bool,
    next_id: u64,
    cur: Option<Node>,
}

struct MixShared {
    mu: Mutex<MixState>,
    cv: Condvar,
}

/// Go `enode.FairMix`: aggregates multiple node iterators. The mixer itself is an iterator
/// which ends only when `close` is called. Source iterators added via `add_source` are
/// removed from the mix when they end.
///
/// `next` chooses the next node from a random source or from whichever source is ready first
/// if the chosen source doesn't return a node within the timeout. When the timeout is
/// negative `next` waits for the chosen source without limit.
pub struct FairMix {
    shared: Arc<MixShared>,
    timeout: Duration,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl FairMix {
    /// Go `NewFairMix`.
    pub fn new(timeout: Duration) -> FairMix {
        FairMix {
            shared: Arc::new(MixShared {
                mu: Mutex::new(MixState { sources: Vec::new(), last: 0, closed: false, next_id: 0, cur: None }),
                cv: Condvar::new(),
            }),
            timeout,
            threads: Mutex::new(Vec::new()),
        }
    }

    /// Go `AddSource`: adds a source of nodes.
    pub fn add_source(&self, it: Arc<dyn NodeIterator>) {
        let id;
        {
            let mut st = self.shared.mu.lock().unwrap();
            if st.closed {
                return;
            }
            id = st.next_id;
            st.next_id += 1;
            st.sources.push(MixSource { id, it: it.clone(), slot: None, done: false, timeout: self.timeout });
        }
        let shared = self.shared.clone();
        let h = std::thread::spawn(move || run_source(shared, id, it));
        self.threads.lock().unwrap().push(h);
    }

    #[cfg(test)]
    pub(crate) fn sources_len(&self) -> usize {
        self.shared.mu.lock().unwrap().sources.len()
    }

    /// Go `nextFromAny`: waits for any source to produce a node, or for `close`.
    fn next_from_any(&self, mut st: std::sync::MutexGuard<'_, MixState>) -> bool {
        loop {
            for s in st.sources.iter_mut() {
                if let Some(n) = s.slot.take() {
                    st.cur = Some(n);
                    self.shared.cv.notify_all();
                    return true;
                }
            }
            if st.closed {
                return false;
            }
            st = self.shared.cv.wait(st).unwrap();
        }
    }
}

/// Go `runSource`.
fn run_source(shared: Arc<MixShared>, id: u64, it: Arc<dyn NodeIterator>) {
    while it.next() {
        let n = match it.node() {
            Some(n) => n,
            None => continue,
        };
        let mut st = shared.mu.lock().unwrap();
        match st.sources.iter_mut().find(|s| s.id == id) {
            Some(s) => s.slot = Some(n),
            None => return,
        }
        shared.cv.notify_all();
        // wait until the node was taken or the mixer is closed
        loop {
            if st.closed {
                return;
            }
            match st.sources.iter().find(|s| s.id == id) {
                Some(s) if s.slot.is_none() => break,
                Some(_) => {}
                None => return,
            }
            st = shared.cv.wait(st).unwrap();
        }
    }
    let mut st = shared.mu.lock().unwrap();
    if let Some(s) = st.sources.iter_mut().find(|s| s.id == id) {
        s.done = true;
    }
    shared.cv.notify_all();
}

impl NodeIterator for FairMix {
    /// Go `FairMix.Next`.
    fn next(&self) -> bool {
        let deadline = if self.timeout.0 >= 0 { self.timeout.to_std().map(|d| Instant::now() + d) } else { None };
        let mut st = self.shared.mu.lock().unwrap();
        st.cur = None;
        loop {
            // pickSource
            if st.sources.is_empty() {
                return self.next_from_any(st);
            }
            st.last = (st.last + 1) % st.sources.len();
            let sid = st.sources[st.last].id;
            // wait for this source
            loop {
                let idx = match st.sources.iter().position(|s| s.id == sid) {
                    Some(i) => i,
                    None => break,
                };
                if let Some(n) = st.sources[idx].slot.take() {
                    st.cur = Some(n);
                    st.sources[idx].timeout = self.timeout;
                    self.shared.cv.notify_all();
                    return true;
                }
                if st.sources[idx].done || st.closed {
                    // source ended: deleteSource
                    st.sources.remove(idx);
                    break;
                }
                match deadline {
                    None => st = self.shared.cv.wait(st).unwrap(),
                    Some(dl) => {
                        let now = Instant::now();
                        if now >= dl {
                            st.sources[idx].timeout = Duration(st.sources[idx].timeout.0 / 2);
                            return self.next_from_any(st);
                        }
                        let (g, res) = self.shared.cv.wait_timeout(st, dl - now).unwrap();
                        st = g;
                        if res.timed_out() {
                            if let Some(idx) = st.sources.iter().position(|s| s.id == sid) {
                                if let Some(n) = st.sources[idx].slot.take() {
                                    st.cur = Some(n);
                                    self.shared.cv.notify_all();
                                    return true;
                                }
                                st.sources[idx].timeout = Duration(st.sources[idx].timeout.0 / 2);
                            }
                            return self.next_from_any(st);
                        }
                    }
                }
            }
        }
    }

    fn node(&self) -> Option<Node> {
        self.shared.mu.lock().unwrap().cur.clone()
    }

    /// Go `FairMix.Close`: shuts down the mixer and all current sources. Calling this is
    /// required to release resources associated with the mixer.
    fn close(&self) {
        let sources: Vec<Arc<dyn NodeIterator>>;
        {
            let mut st = self.shared.mu.lock().unwrap();
            if st.closed {
                return;
            }
            st.closed = true;
            sources = st.sources.iter().map(|s| s.it.clone()).collect();
            self.shared.cv.notify_all();
        }
        for s in &sources {
            s.close();
        }
        let handles: Vec<_> = self.threads.lock().unwrap().drain(..).collect();
        for h in handles {
            let _ = h.join();
        }
        let mut st = self.shared.mu.lock().unwrap();
        st.sources.clear();
        self.shared.cv.notify_all();
    }
}
