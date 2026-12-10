//! Port of GoQuorum `consensus/istanbul/qbft/core`: the QBFT core state machine.
//!
//! Go file -> module:
//!
//! * `core.go` -> [`core`] ([`Core`], [`new`], [`prepare_committed_seal`], the ROUND-CHANGE
//!   timer arithmetic [`round_change_timeout`]); its metrics -> [`metrics`]
//! * `handler.go` -> [`handler`] (`Start`/`Stop`, the event loop, signature checks)
//! * `backlog.go` -> [`backlog`], `request.go` -> [`request`],
//!   `preprepare.go` -> [`preprepare`], `prepare.go` -> [`prepare`], `commit.go` -> [`commit`],
//!   `roundchange.go` -> [`roundchange`], `final_committed.go` -> [`final_committed`],
//!   `justification.go` -> [`justification`]
//! * `roundstate.go` -> [`roundstate`], `qbft_msg_set.go` -> [`qbft_msg_set`],
//!   `types.go` -> [`types`], `events.go` -> [`events`], `errors.go` -> [`errors`]
//! * Go's `time.AfterFunc` timers -> [`timer`]
//!
//! The concurrency mapping (goroutines, `select`, the Go mutexes) is described in [`core`]
//! and [`handler`].

pub mod backlog;
pub mod commit;
pub mod core;
pub mod errors;
pub mod events;
pub mod final_committed;
pub mod handler;
pub mod justification;
pub mod metrics;
pub mod prepare;
pub mod preprepare;
pub mod qbft_msg_set;
pub mod request;
pub mod roundchange;
pub mod roundstate;
pub mod timer;
pub mod types;

#[cfg(test)]
mod tests;

pub use self::core::{new, prepare_committed_seal, round_change_timeout, BigRound, Core, CoreState, RoundChangeTimeout};
pub use self::justification::is_justified;
pub use self::qbft_msg_set::QbftMsgSet;
pub use self::roundchange::RoundChangeSet;
pub use self::roundstate::RoundState;
pub use self::types::{Request, State, Subject, STATE_ACCEPT_REQUEST, STATE_COMMITTED, STATE_PREPARED, STATE_PREPREPARED};

use quorum_common::Hash;
use quorum_consensus::Error;

/// Go: `core` implements `istanbul.Core`.
impl crate::backend::Core for Core {
    fn start(&self) -> Result<(), Error> {
        Core::start(self)
    }

    fn stop(&self) -> Result<(), Error> {
        Core::stop(self)
    }

    fn is_proposer(&self) -> bool {
        Core::is_proposer(self)
    }

    fn is_current_proposal(&self, block_hash: &Hash) -> bool {
        Core::is_current_proposal(self, block_hash)
    }
}
