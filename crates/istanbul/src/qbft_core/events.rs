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
#[derive(Clone, Copy, Debug, Default)]
pub struct TimeoutEvent;

/// Rust only: wakes the handler thread of a stopping core. Go's `Stop` closes the handler's
/// subscriptions, which the Rust `Subscription` (owned by the handler thread) cannot do from
/// another thread; `Stop` sets the handler's quit flag and posts this event instead.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StopEvent;
