//! Port of `ibft/core/events.go`: the core's internal event types (posted to and received from
//! the backend's `EventMux`, matched by type like Go's `TypeMux`).

use crate::ibft_types::Message;
use crate::validator::Validator;

/// Go `backlogEvent`: a backlogged (or delayed future-block) message that is ready to be
/// handled again. Its signature was checked when it was first received.
#[derive(Clone, Debug)]
pub struct BacklogEvent {
    pub src: Validator,
    pub msg: Message,
}

/// Go `timeoutEvent`: the round change timer fired.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimeoutEvent;

/// No Go counterpart: wakes the event loop so that `Stop` can end it. Go's `Stop` closes the
/// loop's subscription channels from another goroutine; the shared `Subscription` here cannot
/// be unsubscribed from a thread that does not own it (see `handler.rs`). `token` identifies
/// the core, so that another core on the same mux ignores it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StopEvent {
    pub(crate) token: u64,
}
