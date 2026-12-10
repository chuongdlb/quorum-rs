//! Port of `consensus/istanbul/ibft/core` (package `core`): the legacy IBFT consensus state
//! machine (PRE-PREPARE, PREPARE, COMMIT and ROUND-CHANGE handling, the backlog of future
//! messages and the pending requests).
//!
//! Layout (Go file -> module):
//!
//! * `core.go` -> [`core`] ([`Core`], [`new`], [`prepare_committed_seal`]); the Go `select`
//!   and the lock structure are described there and in [`handler`]
//! * `handler.go` -> [`handler`] (`Start`, `Stop`, the event loop)
//! * `events.go` -> [`events`]
//! * `backlog.go` -> [`backlog`]
//! * `request.go` -> [`request`]
//! * `preprepare.go` -> [`preprepare`]
//! * `prepare.go` -> [`prepare`]
//! * `commit.go` -> [`commit`]
//! * `roundchange.go` -> [`roundchange`]
//! * `final_committed.go` -> [`final_committed`]
//! * `message_set.go` -> [`message_set`]
//! * `roundstate.go` -> [`roundstate`]
//! * `time.AfterFunc` -> [`timer`]

pub mod backlog;
pub mod commit;
pub mod core;
pub mod events;
pub mod final_committed;
pub mod handler;
pub mod message_set;
pub mod prepare;
pub mod preprepare;
pub mod request;
pub mod roundchange;
pub mod roundstate;
mod timer;

#[cfg(test)]
mod tests;

pub use self::core::{new, prepare_committed_seal, Core, CoreMetrics, CoreState, ValidateFn, COMMIT_ROUND_MINUS_ONE, METRICS};
pub use self::message_set::MessageSet;
pub use self::roundchange::RoundChangeSet;
pub use self::roundstate::{new_round_state, HasBadProposalFn, RoundState};
