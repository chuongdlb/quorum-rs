//! Port of `consensus/istanbul/events.go` and the part of go-ethereum's `event.TypeMux` the
//! istanbul engines use.
//!
//! Go's `TypeMux` delivers an event value to every subscription registered for its dynamic
//! type. Here the type is the `TypeId` of the posted value. Go's `Post` blocks until each
//! subscriber has received the event; the channels here are unbounded, so `post` never blocks
//! (events are delivered in the same per-subscriber order).

use std::any::{Any, TypeId};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::types::Proposal;

/// Go `RequestEvent`: posted when a proposal is requested for consensus.
#[derive(Clone, Debug)]
pub struct RequestEvent {
    pub proposal: Proposal,
}

/// Go `MessageEvent`: posted when a consensus message arrives.
#[derive(Clone, Debug)]
pub struct MessageEvent {
    pub code: u64,
    pub payload: Vec<u8>,
}

/// Go `FinalCommittedEvent`: posted when a proposal was finally committed.
#[derive(Clone, Debug, Default)]
pub struct FinalCommittedEvent {}

/// The value type of a mux event.
pub type AnyEvent = Arc<dyn Any + Send + Sync>;

struct SubInner {
    id: u64,
    types: Vec<TypeId>,
    tx: Sender<AnyEvent>,
}

struct MuxState {
    subs: Vec<SubInner>,
    next_id: u64,
    stopped: bool,
}

/// Go `event.TypeMux`.
pub struct EventMux {
    state: Mutex<MuxState>,
}

/// Go `TypeMuxSubscription`.
pub struct Subscription {
    id: u64,
    mux: Arc<EventMux>,
    rx: Receiver<AnyEvent>,
}

/// Go `event.ErrMuxClosed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrMuxClosed;

impl std::fmt::Display for ErrMuxClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("event: mux closed")
    }
}

impl std::error::Error for ErrMuxClosed {}

impl EventMux {
    pub fn new() -> Arc<EventMux> {
        Arc::new(EventMux { state: Mutex::new(MuxState { subs: Vec::new(), next_id: 0, stopped: false }) })
    }

    /// Go `Subscribe`: the subscription receives the events of the given types. Subscribing to
    /// a stopped mux yields a subscription that is already closed.
    pub fn subscribe(self: &Arc<Self>, types: &[TypeId]) -> Subscription {
        let (tx, rx) = channel();
        let mut st = self.state.lock().unwrap();
        let id = st.next_id;
        st.next_id += 1;
        if !st.stopped {
            st.subs.push(SubInner { id, types: types.to_vec(), tx });
        }
        Subscription { id, mux: self.clone(), rx }
    }

    /// Go `Post`: delivers the event to every subscription of its type.
    pub fn post<T: Any + Send + Sync>(&self, ev: T) -> Result<(), ErrMuxClosed> {
        let st = self.state.lock().unwrap();
        if st.stopped {
            return Err(ErrMuxClosed);
        }
        let ev: AnyEvent = Arc::new(ev);
        let t = TypeId::of::<T>();
        for s in &st.subs {
            if s.types.contains(&t) {
                let _ = s.tx.send(ev.clone());
            }
        }
        Ok(())
    }

    /// Go `Stop`: closes every subscription and refuses further posts.
    pub fn stop(&self) {
        let mut st = self.state.lock().unwrap();
        st.subs.clear();
        st.stopped = true;
    }

    fn del(&self, id: u64) {
        self.state.lock().unwrap().subs.retain(|s| s.id != id);
    }
}

impl Subscription {
    /// Go `Chan`.
    pub fn chan(&self) -> &Receiver<AnyEvent> {
        &self.rx
    }

    /// Go `Unsubscribe`.
    pub fn unsubscribe(&self) {
        self.mux.del(self.id);
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.mux.del(self.id);
    }
}

/// Downcasts a received event.
pub fn downcast<T: Any + Send + Sync>(ev: &AnyEvent) -> Option<&T> {
    ev.downcast_ref::<T>()
}
