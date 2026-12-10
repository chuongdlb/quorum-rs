//! `raft/status.go`

use super::core::{Raft, SoftState};
use super::progress::Progress;
use crate::pb::HardState;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct Status {
    pub id: u64,
    pub hard_state: HardState,
    pub soft_state: SoftState,
    pub applied: u64,
    pub progress: BTreeMap<u64, Progress>,
    pub lead_transferee: u64,
}

pub fn get_status(r: &Raft) -> Status {
    let mut s = Status {
        id: r.id,
        hard_state: r.hard_state(),
        soft_state: r.soft_state(),
        applied: r.raft_log.applied,
        progress: BTreeMap::new(),
        lead_transferee: r.lead_transferee,
    };
    if s.soft_state.raft_state == super::core::StateType::Leader {
        for (id, p) in &r.prs {
            s.progress.insert(*id, p.clone());
        }
        for (id, p) in &r.learner_prs {
            s.progress.insert(*id, p.clone());
        }
    }
    s
}

impl Status {
    /// `MarshalJSON` text of the Go status.
    pub fn to_json(&self) -> String {
        let mut j = format!(
            "{{\"id\":\"{:x}\",\"term\":{},\"vote\":\"{:x}\",\"commit\":{},\"lead\":\"{:x}\",\"raftState\":\"{}\",\"applied\":{},\"progress\":{{",
            self.id, self.hard_state.term, self.hard_state.vote, self.hard_state.commit, self.soft_state.lead,
            self.soft_state.raft_state, self.applied
        );
        if self.progress.is_empty() {
            j.push_str("},");
        } else {
            for (k, v) in &self.progress {
                j.push_str(&format!("\"{:x}\":{{\"match\":{},\"next\":{},\"state\":\"{}\"}},", k, v.matched, v.next, v.state));
            }
            j.pop();
            j.push_str("},");
        }
        j.push_str(&format!("\"leadtransferee\":\"{:x}\"}}", self.lead_transferee));
        j
    }
}
