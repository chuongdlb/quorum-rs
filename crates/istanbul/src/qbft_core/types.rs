//! Port of `qbft/core/types.go`: `State`, `Request` and `Subject`.

use std::fmt;

use quorum_common::Hash;

use super::qbft_msg_set::QbftMsgSet;
use crate::qbft_types::Prepare;
use crate::types::{Proposal, View};

/// Go `State` (a `uint64`; values other than the four constants print as "Unknown").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State(pub u64);

/// Go `StateAcceptRequest`.
pub const STATE_ACCEPT_REQUEST: State = State(0);
/// Go `StatePreprepared`.
pub const STATE_PREPREPARED: State = State(1);
/// Go `StatePrepared`.
pub const STATE_PREPARED: State = State(2);
/// Go `StateCommitted`.
pub const STATE_COMMITTED: State = State(3);

impl fmt::Display for State {
    /// Go `State.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            STATE_ACCEPT_REQUEST => "Accept request",
            STATE_PREPREPARED => "Preprepared",
            STATE_PREPARED => "Prepared",
            STATE_COMMITTED => "Committed",
            _ => "Unknown",
        })
    }
}

impl State {
    /// Go `State.Cmp`: -1 if `self` is the previous state of `y`, 0 if equal, +1 otherwise.
    pub fn cmp(&self, y: State) -> i32 {
        if self.0 < y.0 {
            return -1;
        }
        if self.0 > y.0 {
            return 1;
        }
        0
    }
}

/// Go `Request`: used to construct a PRE-PREPARE message. (Go's `Proposal` may be nil; a
/// Rust request always carries one, so the nil checks of `checkRequestMsg` have no input.)
#[derive(Clone, Debug)]
pub struct Request {
    pub proposal: Proposal,
    /// Go `RCMessages *qbftMsgSet` (nil -> `None`).
    pub rc_messages: Option<QbftMsgSet>,
    /// Go `PrepareMessages []*qbfttypes.Prepare` (nil -> `None`).
    pub prepare_messages: Option<Vec<Prepare>>,
}

impl Request {
    /// A request for a proposal without justifications (what the handler builds from a
    /// `RequestEvent`).
    pub fn new(proposal: Proposal) -> Request {
        Request { proposal, rc_messages: None, prepare_messages: None }
    }
}

/// Go `Subject` of the QBFT core: the message sent when PREPARE and COMMIT are broadcast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subject {
    pub view: View,
    pub digest: Hash,
}

impl fmt::Display for Subject {
    /// Go `Subject.String`: `{View: %v, Proposal: %v}`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{View: {}, Proposal: {}}}", self.view, self.digest)
    }
}
