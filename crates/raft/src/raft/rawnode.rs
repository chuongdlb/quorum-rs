//! `raft/rawnode.go`: a thread-unsafe `Node`.

use super::core::{Config, Raft, SoftState, NONE};
use super::node::{is_empty_hard_state, new_ready, Peer, Ready};
use super::status::{get_status, Status};
use super::util::{is_local_msg, is_response_msg};
use super::{RaftError, SnapshotStatus};
use crate::pb::{ConfChange, ConfChangeType, ConfState, Entry, EntryType, HardState, Message, MessageType};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawError {
    Raft(RaftError),
    StepLocalMsg,
    StepPeerNotFound,
}

impl std::fmt::Display for RawError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RawError::Raft(e) => write!(f, "{}", e),
            RawError::StepLocalMsg => write!(f, "raft: cannot step raft local message"),
            RawError::StepPeerNotFound => write!(f, "raft: cannot step as peer not found"),
        }
    }
}

impl From<RaftError> for RawError {
    fn from(e: RaftError) -> RawError {
        RawError::Raft(e)
    }
}

pub struct RawNode {
    pub raft: Raft,
    prev_soft_st: SoftState,
    prev_hard_st: HardState,
}

impl RawNode {
    /// `NewRawNode`
    pub fn new(config: &Config, peers: &[Peer]) -> RawNode {
        if config.id == 0 {
            panic!("config.ID must not be zero");
        }
        let mut r = Raft::new(config);
        let last_index = config.storage.last_index().expect("last_index");
        // If the log is empty, this is a new RawNode (like StartNode); otherwise it's restoring
        // an existing RawNode (like RestartNode).
        if last_index == 0 {
            r.become_follower(1, NONE);
            let mut ents = Vec::with_capacity(peers.len());
            for (i, peer) in peers.iter().enumerate() {
                let cc = ConfChange {
                    typ: ConfChangeType::ConfChangeAddNode,
                    node_id: peer.id,
                    context: peer.context.clone(),
                    ..Default::default()
                };
                ents.push(Entry {
                    typ: EntryType::EntryConfChange,
                    term: 1,
                    index: i as u64 + 1,
                    data: Some(cc.marshal()),
                    ..Default::default()
                });
            }
            r.raft_log.append(&ents);
            r.raft_log.committed = ents.len() as u64;
            for peer in peers {
                r.add_node(peer.id);
            }
        }
        let prev_soft_st = r.soft_state();
        let prev_hard_st = if last_index == 0 { HardState::default() } else { r.hard_state() };
        RawNode { raft: r, prev_soft_st, prev_hard_st }
    }

    fn commit_ready(&mut self, rd: &Ready) {
        if let Some(s) = rd.soft_state {
            self.prev_soft_st = s;
        }
        if !is_empty_hard_state(&rd.hard_state) {
            self.prev_hard_st = rd.hard_state;
        }
        if self.prev_hard_st.commit != 0 {
            let c = self.prev_hard_st.commit;
            self.raft.raft_log.applied_to(c);
        }
        if let Some(e) = rd.entries.last() {
            self.raft.raft_log.stable_to(e.index, e.term);
        }
        if rd.snapshot.metadata.index != 0 {
            self.raft.raft_log.stable_snap_to(rd.snapshot.metadata.index);
        }
        if !rd.read_states.is_empty() {
            self.raft.read_states = Vec::new();
        }
    }

    pub fn tick(&mut self) {
        self.raft.do_tick();
    }

    pub fn tick_quiesced(&mut self) {
        self.raft.election_elapsed += 1;
    }

    pub fn campaign(&mut self) -> Result<(), RaftError> {
        self.raft.step(Message { typ: MessageType::MsgHup, ..Default::default() })
    }

    pub fn propose(&mut self, data: Vec<u8>) -> Result<(), RaftError> {
        let id = self.raft.id;
        self.raft.step(Message {
            typ: MessageType::MsgProp,
            from: id,
            entries: vec![Entry { data: Some(data), ..Default::default() }],
            ..Default::default()
        })
    }

    pub fn propose_conf_change(&mut self, cc: &ConfChange) -> Result<(), RaftError> {
        let data = cc.marshal();
        self.raft.step(Message {
            typ: MessageType::MsgProp,
            entries: vec![Entry { typ: EntryType::EntryConfChange, data: Some(data), ..Default::default() }],
            ..Default::default()
        })
    }

    pub fn apply_conf_change(&mut self, cc: &ConfChange) -> ConfState {
        if cc.node_id == NONE {
            self.raft.reset_pending_conf();
            return self.raft.conf_state();
        }
        match cc.typ {
            ConfChangeType::ConfChangeAddNode => self.raft.add_node(cc.node_id),
            ConfChangeType::ConfChangeAddLearnerNode => self.raft.add_learner(cc.node_id),
            ConfChangeType::ConfChangeRemoveNode => self.raft.remove_node(cc.node_id),
            ConfChangeType::ConfChangeUpdateNode => self.raft.reset_pending_conf(),
            _ => panic!("unexpected conf type"),
        }
        self.raft.conf_state()
    }

    pub fn step(&mut self, m: Message) -> Result<(), RawError> {
        if is_local_msg(m.typ) {
            return Err(RawError::StepLocalMsg);
        }
        if self.raft.get_progress(m.from).is_some() || !is_response_msg(m.typ) {
            return Ok(self.raft.step(m)?);
        }
        Err(RawError::StepPeerNotFound)
    }

    pub fn ready(&mut self) -> Ready {
        let rd = new_ready(&self.raft, &self.prev_soft_st, &self.prev_hard_st);
        self.raft.msgs = Vec::new();
        rd
    }

    pub fn has_ready(&self) -> bool {
        let r = &self.raft;
        if r.soft_state() != self.prev_soft_st {
            return true;
        }
        let hs = r.hard_state();
        if !is_empty_hard_state(&hs) && hs != self.prev_hard_st {
            return true;
        }
        if r.raft_log.unstable.snapshot.as_ref().map_or(false, |s| s.metadata.index != 0) {
            return true;
        }
        if !r.msgs.is_empty() || !r.raft_log.unstable_entries().is_empty() || r.raft_log.has_next_ents() {
            return true;
        }
        !r.read_states.is_empty()
    }

    pub fn advance(&mut self, rd: &Ready) {
        self.commit_ready(rd);
    }

    pub fn status(&self) -> Status {
        get_status(&self.raft)
    }

    pub fn report_unreachable(&mut self, id: u64) {
        let _ = self.raft.step(Message { typ: MessageType::MsgUnreachable, from: id, ..Default::default() });
    }

    pub fn report_snapshot(&mut self, id: u64, status: SnapshotStatus) {
        let rej = status == SnapshotStatus::Failure;
        let _ = self.raft.step(Message { typ: MessageType::MsgSnapStatus, from: id, reject: rej, ..Default::default() });
    }

    pub fn transfer_leader(&mut self, transferee: u64) {
        let _ = self.raft.step(Message { typ: MessageType::MsgTransferLeader, from: transferee, ..Default::default() });
    }

    pub fn read_index(&mut self, rctx: Vec<u8>) {
        let _ = self.raft.step(Message {
            typ: MessageType::MsgReadIndex,
            entries: vec![Entry { data: Some(rctx), ..Default::default() }],
            ..Default::default()
        });
    }
}
