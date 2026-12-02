//! Port of `p2p/discover/lookup.go`: iterative node lookups and the lookup iterator.

use super::node::{unwrap_nodes, DNode};
use super::table::{NodesByDistance, Table, ALPHA, BUCKET_SIZE};
use super::DiscError;
use crate::enode::{Node, NodeIterator, ID};
use crate::util::{BoxFuture, Signal};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub(crate) const MAX_FINDNODE_FAILURES: i32 = 5; // nodes exceeding this limit are dropped

/// Go `queryFunc`.
pub(crate) type QueryFunc = Arc<dyn Fn(DNode) -> BoxFuture<'static, Result<Vec<DNode>, DiscError>> + Send + Sync>;

/// Go `lookup`: performs a network search for nodes close to the given target. It approaches
/// the target by querying nodes that are closer to it on each iteration. The given target does
/// not need to be an actual node identifier.
pub(crate) struct Lookup {
    tab: Table,
    queryfunc: Option<QueryFunc>,
    reply_tx: mpsc::UnboundedSender<Vec<DNode>>,
    reply_rx: mpsc::UnboundedReceiver<Vec<DNode>>,
    cancel: Signal,
    asked: HashSet<ID>,
    seen: HashSet<ID>,
    result: NodesByDistance,
    pub(crate) reply_buffer: Vec<DNode>,
    queries: i32,
}

impl Lookup {
    /// Go `newLookup`. `cancel` is the context's done signal.
    pub(crate) fn new(cancel: Signal, tab: Table, target: ID, q: QueryFunc) -> Lookup {
        let (reply_tx, reply_rx) = mpsc::unbounded_channel();
        let mut asked = HashSet::new();
        asked.insert(tab.self_node().id());
        Lookup {
            tab,
            queryfunc: Some(q),
            reply_tx,
            reply_rx,
            cancel,
            asked,
            seen: HashSet::new(),
            result: NodesByDistance::new(target),
            reply_buffer: vec![],
            queries: -1,
        }
    }

    /// Go `run`: runs the lookup to completion and returns the closest nodes found.
    pub(crate) async fn run(&mut self) -> Vec<Node> {
        while self.advance().await {}
        unwrap_nodes(&self.result.entries)
    }

    /// Go `advance`: advances the lookup until any new nodes have been found. It returns false
    /// when the lookup has ended.
    pub(crate) async fn advance(&mut self) -> bool {
        while self.start_queries().await {
            tokio::select! {
                nodes = self.reply_rx.recv() => {
                    let nodes = nodes.unwrap_or_default();
                    self.reply_buffer.clear();
                    for n in nodes {
                        if !self.seen.contains(&n.id()) {
                            self.seen.insert(n.id());
                            self.result.push(n.clone(), BUCKET_SIZE);
                            self.reply_buffer.push(n);
                        }
                    }
                    self.queries -= 1;
                    if !self.reply_buffer.is_empty() {
                        return true;
                    }
                }
                _ = self.cancel.wait() => {
                    self.shutdown().await;
                }
            }
        }
        false
    }

    async fn shutdown(&mut self) {
        while self.queries > 0 {
            let _ = self.reply_rx.recv().await;
            self.queries -= 1;
        }
        self.queryfunc = None;
        self.reply_buffer.clear();
    }

    async fn start_queries(&mut self) -> bool {
        if self.queryfunc.is_none() {
            return false;
        }

        // The first query returns nodes from the local table.
        if self.queries == -1 {
            let closest = self.tab.findnode_by_id(self.result.target, BUCKET_SIZE, false);
            // Avoid finishing the lookup too quickly if table is empty. It'd be better to wait
            // for the table to fill in this case, but there is no good mechanism for that
            // yet.
            if closest.entries.is_empty() {
                self.slowdown().await;
            }
            self.queries = 1;
            let _ = self.reply_tx.send(closest.entries);
            return true;
        }

        // Ask the closest nodes that we haven't asked yet.
        let mut i = 0;
        while i < self.result.entries.len() && (self.queries as usize) < ALPHA {
            let n = self.result.entries[i].clone();
            if !self.asked.contains(&n.id()) {
                self.asked.insert(n.id());
                self.queries += 1;
                let tab = self.tab.clone();
                let q = self.queryfunc.clone().unwrap();
                let reply = self.reply_tx.clone();
                tokio::spawn(async move { query(tab, q, n, reply).await });
            }
            i += 1;
        }
        // The lookup ends when no more nodes can be asked.
        self.queries > 0
    }

    async fn slowdown(&self) {
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
            _ = self.tab.inner.close_req.wait() => {}
        }
    }
}

/// Go `lookup.query`.
async fn query(tab: Table, q: QueryFunc, n: DNode, reply: mpsc::UnboundedSender<Vec<DNode>>) {
    let mut fails = tab.db().find_fails(&n.id(), n.ip());
    let r = q(n.clone()).await;
    let nodes: Vec<DNode>;
    match r {
        Err(DiscError::Closed) => {
            // Avoid recording failures on shutdown.
            let _ = reply.send(vec![]);
            return;
        }
        Err(e) => {
            nodes = vec![];
            handle_failure(&tab, &n, &mut fails, &e.to_string());
        }
        Ok(r) if r.is_empty() => {
            nodes = r;
            handle_failure(&tab, &n, &mut fails, "");
        }
        Ok(r) => {
            nodes = r;
            if fails > 0 {
                // Reset failure counter because it counts _consecutive_ failures.
                let _ = tab.db().update_find_fails(&n.id(), n.ip(), 0);
            }
        }
    }

    // Grab as many nodes as possible. Some of them might not be alive anymore, but we'll add
    // them to the replacements table to also give them a chance to become live.
    for n in &nodes {
        tab.add_seen_node(n.clone());
    }
    let _ = reply.send(nodes);
}

fn handle_failure(tab: &Table, n: &DNode, fails: &mut i32, err: &str) {
    // Remove the node from the local table if it fails to return anything useful too many
    // times, but only if there are enough other nodes in the bucket.
    *fails += 1;
    let _ = tab.db().update_find_fails(&n.id(), n.ip(), *fails);
    let mut dropped = false;
    if *fails >= MAX_FINDNODE_FAILURES && tab.bucket_len(&n.id()) >= BUCKET_SIZE / 2 {
        dropped = true;
        tab.delete(n);
    }
    crate::log::trace(
        "FINDNODE failed",
        &[("id", n.id().to_string()), ("failcount", fails.to_string()), ("dropped", dropped.to_string()), ("err", err.to_string())],
    );
}

/// Go `lookupFunc`.
pub(crate) type LookupFunc = Arc<dyn Fn(Signal) -> Lookup + Send + Sync>;

struct LookupIterState {
    buffer: VecDeque<DNode>,
    lookup: Option<Lookup>,
}

/// Go `lookupIterator`: performs lookup operations and iterates over all seen nodes. When a
/// lookup finishes, a new one is created through `next_lookup`.
///
/// `next` blocks the calling thread: it must be called from a thread outside the tokio
/// runtime (the dial scheduler and `FairMix` use dedicated threads).
pub(crate) struct LookupIterator {
    handle: tokio::runtime::Handle,
    next_lookup: LookupFunc,
    cancel: Signal,
    state: Mutex<LookupIterState>,
    current: Mutex<Option<Node>>,
}

impl LookupIterator {
    /// Go `newLookupIterator`: `parent` is the parent context's done signal.
    pub(crate) fn new(handle: tokio::runtime::Handle, parent: Signal, next: LookupFunc) -> LookupIterator {
        let cancel = Signal::new();
        let (c, p) = (cancel.clone(), parent);
        handle.spawn(async move {
            tokio::select! {
                _ = p.wait() => c.fire(),
                _ = c.wait() => {}
            }
        });
        LookupIterator { handle, next_lookup: next, cancel, state: Mutex::new(LookupIterState { buffer: VecDeque::new(), lookup: None }), current: Mutex::new(None) }
    }
}

impl NodeIterator for LookupIterator {
    fn next(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        // Consume next node in buffer.
        if !st.buffer.is_empty() {
            st.buffer.pop_front();
        }
        // Advance the lookup to refill the buffer.
        while st.buffer.is_empty() {
            if self.cancel.is_fired() {
                st.lookup = None;
                st.buffer.clear();
                *self.current.lock().unwrap() = None;
                return false;
            }
            if st.lookup.is_none() {
                st.lookup = Some((self.next_lookup)(self.cancel.clone()));
                continue;
            }
            let lk = st.lookup.as_mut().unwrap();
            let more = self.handle.block_on(lk.advance());
            if !more {
                st.lookup = None;
                continue;
            }
            st.buffer = lk.reply_buffer.clone().into();
        }
        *self.current.lock().unwrap() = st.buffer.front().map(|n| n.node.clone());
        true
    }

    fn node(&self) -> Option<Node> {
        self.current.lock().unwrap().clone()
    }

    fn close(&self) {
        self.cancel.fire();
    }
}

#[allow(dead_code)]
fn _unused(_: HashMap<u8, u8>) {}
