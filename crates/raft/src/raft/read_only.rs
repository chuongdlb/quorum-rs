//! `raft/read_only.go`: linearizable read bookkeeping (ReadIndex).

use crate::pb::Message;
use std::collections::{BTreeSet, HashMap};

/// `ReadState`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadState {
    pub index: u64,
    pub request_ctx: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnlyOption {
    /// Safe guarantees the linearizability of the read only request by communicating with the
    /// quorum. It is the default and suggested option.
    Safe,
    /// LeaseBased ensures linearizability by relying on the leader lease; requires CheckQuorum.
    LeaseBased,
}

#[derive(Debug)]
pub struct ReadIndexStatus {
    pub req: Message,
    pub index: u64,
    pub acks: BTreeSet<u64>,
}

#[derive(Debug)]
pub struct ReadOnly {
    pub option: ReadOnlyOption,
    pending_read_index: HashMap<Vec<u8>, ReadIndexStatus>,
    read_index_queue: Vec<Vec<u8>>,
}

impl ReadOnly {
    pub fn new(option: ReadOnlyOption) -> ReadOnly {
        ReadOnly { option, pending_read_index: HashMap::new(), read_index_queue: Vec::new() }
    }

    /// `addRequest` adds a read only request into readonly struct. `index` is the commit index
    /// of the raft state machine when it received the read only request.
    pub fn add_request(&mut self, index: u64, m: Message) {
        let ctx = m.entries[0].data.clone().unwrap_or_default();
        if self.pending_read_index.contains_key(&ctx) {
            return;
        }
        self.pending_read_index.insert(ctx.clone(), ReadIndexStatus { index, req: m, acks: BTreeSet::new() });
        self.read_index_queue.push(ctx);
    }

    /// `recvAck` notifies the readonly struct that the raft state machine received an
    /// acknowledgment of the heartbeat that attached the read only request context.
    pub fn recv_ack(&mut self, m: &Message) -> usize {
        let ctx = m.context.clone().unwrap_or_default();
        match self.pending_read_index.get_mut(&ctx) {
            None => 0,
            Some(rs) => {
                rs.acks.insert(m.from);
                // add one to include an ack from local node
                rs.acks.len() + 1
            }
        }
    }

    /// `advance` advances the read only request queue kept by the readonly struct. It dequeues
    /// the requests until it finds the read only request that has the same context as the
    /// given `m`.
    pub fn advance(&mut self, m: &Message) -> Vec<ReadIndexStatus> {
        let ctx = m.context.clone().unwrap_or_default();
        let mut i = 0;
        let mut found = false;
        for okctx in &self.read_index_queue {
            i += 1;
            if !self.pending_read_index.contains_key(okctx) {
                panic!("cannot find corresponding read state from pending map");
            }
            if *okctx == ctx {
                found = true;
                break;
            }
        }
        if found {
            let queue: Vec<Vec<u8>> = self.read_index_queue.drain(..i).collect();
            let mut rss = Vec::with_capacity(queue.len());
            for c in queue {
                rss.push(self.pending_read_index.remove(&c).unwrap());
            }
            return rss;
        }
        Vec::new()
    }

    /// `lastPendingRequestCtx` returns the context of the last pending read only request.
    pub fn last_pending_request_ctx(&self) -> Vec<u8> {
        self.read_index_queue.last().cloned().unwrap_or_default()
    }

    pub fn pending_len(&self) -> usize {
        self.read_index_queue.len()
    }
}
