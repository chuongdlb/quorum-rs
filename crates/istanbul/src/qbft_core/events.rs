//! Port of `qbft/core/events.go`: the core's internal mux events.

use crate::qbft_types::Msg;
use crate::validator::Validator;

/// Go `backlogEvent`: a backlogged message that is ready to be handled.
#[derive(Clone, Debug)]
pub struct BacklogEvent {
    /// Go `src istanbul.Validator` (nil when the source is no longer a validator).
    pub src: Option<Validator>,
    pub msg: Msg,
}

/// Go `timeoutEvent`: the ROUND-CHANGE timer expired.
///
/// Explicit timeouts (differential tests and Go's injected `timeoutEvent`) are always handled.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimeoutEvent;

/// Rust only: the ROUND-CHANGE timer callback carrying the identity of the timer that fired.
/// A timer that was stopped or replaced after its callback already started (Go's
/// `time.Timer.Stop` returns false then) can still deliver this event; the handler ignores it
/// when it no longer belongs to the current round-change timer, instead of advancing the round
/// a second time (a stale timeout queued behind the F+1 ROUND-CHANGE messages that already
/// started the next round).
#[derive(Clone, Copy, Debug)]
pub(crate) struct RoundTimeoutEvent {
    pub(crate) timer_id: u64,
}

/// Rust only: wakes the handler thread of a stopping core. Go's `Stop` closes the handler's
/// subscriptions, which the Rust `Subscription` (owned by the handler thread) cannot do from
/// another thread; `Stop` sets the handler's quit flag and posts this event instead.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StopEvent;
