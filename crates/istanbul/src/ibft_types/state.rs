//! Port of `ibft/types/state.go`.

use std::cmp::Ordering;
use std::fmt;

/// Go `State`: the core's position in the IBFT round.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct State(pub u64);

pub const STATE_ACCEPT_REQUEST: State = State(0);
pub const STATE_PREPREPARED: State = State(1);
pub const STATE_PREPARED: State = State(2);
pub const STATE_COMMITTED: State = State(3);

impl fmt::Display for State {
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
    /// Go `State.Cmp`.
    pub fn cmp_state(&self, y: State) -> Ordering {
        self.0.cmp(&y.0)
    }
}
