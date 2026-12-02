//! Port of `ibft/core/handler.go`: `Start`/`Stop`, the event loop and message dispatch.
//!
//! # How Go's `select` maps to one thread
//!
//! Go's `handleEvents` goroutine selects over three `TypeMux` subscriptions: `events`
//! (`RequestEvent`, `MessageEvent`, `backlogEvent`), `timeoutSub` (`timeoutEvent`) and
//! `finalCommittedSub` (`FinalCommittedEvent`). std channels have no `select`, so the core
//! subscribes once to all five types (plus its private `StopEvent`); the mux delivers them to
//! one FIFO channel in post order. Every order this produces is one Go's `select` can also
//! produce (each Go channel is FIFO and `select` may pick any ready case), and the same events
//! reach the loop. The loop runs each event's handler under the state lock, like Go's
//! goroutine runs it to completion.
//!
//! Go's `Stop` unsubscribes, which closes the channels, and the loop returns at its next
//! `select`. A `Subscription` cannot be unsubscribed by a thread that does not own it (its
//! receiver is not `Sync` and `unsubscribe` needs the subscription itself), so `Stop` sets
//! `stopped` and posts a `StopEvent` to wake the loop, which then drops (unsubscribes) the
//! subscription and returns. Events not yet handled are dropped, as with Go's closed channels.

use std::any::TypeId;
use std::sync::atomic::Ordering;

use quorum_common::U256;
use quorum_consensus::Error;

use super::core::{Core, CoreState};
use super::events::{BacklogEvent, StopEvent, TimeoutEvent};
use crate::errors::{ERR_FUTURE_MESSAGE, ERR_INVALID_MESSAGE, ERR_UNAUTHORIZED_ADDRESS};
use crate::events::{downcast, AnyEvent, FinalCommittedEvent, MessageEvent, RequestEvent, Subscription};
use crate::ibft_types::{Message, MSG_COMMIT, MSG_PREPARE, MSG_PREPREPARE, MSG_ROUND_CHANGE};
use crate::types::Request;
use crate::validator::Validator;

impl Core {
    /// Go `Start` (implements `core.Engine.Start`).
    pub fn start(&self) -> Result<(), Error> {
        // Tests will handle events itself, so we have to make subscribeEvents()
        // be able to call in test.
        self.stopped.store(false, Ordering::SeqCst);
        self.subscribe_events();
        let sub = self.events.lock().unwrap().take().expect("subscribed above");
        let core = self.me.upgrade().expect("core is alive while a method runs on it");
        let handle = std::thread::Builder::new().name("ibft-core".into()).spawn(move || core.handle_events(sub)).map_err(Error::other)?;
        *self.handler.lock().unwrap() = Some(handle);

        // Start a new round from last sequence + 1
        self.with_state(|s| self.start_new_round(s, &U256::ZERO));

        Ok(())
    }

    /// Go `Stop` (implements `core.Engine.Stop`): stops the timers and the event loop and waits
    /// for the loop to end (`handlerWg.Wait`). Called from the event-loop thread itself (Go
    /// would wait for itself forever there) it does not wait.
    pub fn stop(&self) -> Result<(), Error> {
        self.stop_timer();
        self.unsubscribe_events();

        let handle = self.handler.lock().unwrap().take();
        if let Some(handle) = handle {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
        Ok(())
    }

    /// Go `subscribeEvents`: subscribe both internal and external events.
    pub(crate) fn subscribe_events(&self) {
        let sub = self.backend.event_mux().subscribe(&[
            // external events
            TypeId::of::<RequestEvent>(),
            TypeId::of::<MessageEvent>(),
            // internal events
            TypeId::of::<BacklogEvent>(),
            // Go timeoutSub
            TypeId::of::<TimeoutEvent>(),
            // Go finalCommittedSub
            TypeId::of::<FinalCommittedEvent>(),
            // wakes the loop for Stop
            TypeId::of::<StopEvent>(),
        ]);
        *self.events.lock().unwrap() = Some(sub);
    }

    /// Go `unsubscribeEvents`: unsubscribe all events.
    pub(crate) fn unsubscribe_events(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // A subscription not handed to the event loop (tests subscribe without starting).
        drop(self.events.lock().unwrap().take());
        // Wake the event loop, which owns its subscription.
        let _ = self.backend.event_mux().post(StopEvent { token: self.token });
    }

    /// Go `handleEvents`: the event loop.
    pub(crate) fn handle_events(&self, sub: Subscription) {
        while let Ok(ev) = sub.chan().recv() {
            if let Some(stop) = downcast::<StopEvent>(&ev) {
                if stop.token == self.token {
                    break;
                }
                // Another core's wake-up on the same mux.
                continue;
            }
            if self.stopped.load(Ordering::SeqCst) {
                break;
            }
            let go_on = self.with_state(|s| {
                // Stop may have run while this event waited for the lock.
                if self.stopped.load(Ordering::SeqCst) {
                    return false;
                }
                self.dispatch(s, &ev);
                true
            });
            if !go_on {
                break;
            }
        }
        // Unsubscribe, then clear state (Go: defer c.current = nil; handlerWg.Done).
        drop(sub);
        self.lock().current = None;
    }

    /// The body of Go's `select` cases: a real event arrived, process interesting content.
    pub(crate) fn dispatch(&self, s: &mut CoreState, event: &AnyEvent) {
        if let Some(ev) = downcast::<RequestEvent>(event) {
            let r = Request { proposal: ev.proposal.clone() };
            if let Err(err) = self.handle_request(s, &r) {
                if err == ERR_FUTURE_MESSAGE() {
                    self.store_request_msg(s, r);
                }
            }
        } else if let Some(ev) = downcast::<MessageEvent>(event) {
            if self.handle_msg(s, &ev.payload).is_ok() {
                let _ = self.backend.gossip(s.vs(), ev.code, &ev.payload);
            }
        } else if let Some(ev) = downcast::<BacklogEvent>(event) {
            // No need to check signature for internal messages
            if self.handle_checked_msg(s, &ev.msg, &ev.src).is_ok() {
                // Go's "Get message payload failed" cannot happen: encoding is infallible.
                let p = ev.msg.payload();
                let _ = self.backend.gossip(s.vs(), ev.msg.code, &p);
            }
        } else if downcast::<TimeoutEvent>(event).is_some() {
            self.handle_timeout_msg(s);
        } else if downcast::<FinalCommittedEvent>(event).is_some() {
            let _ = self.handle_final_committed(s);
        }
    }

    /// Go `handleMsg`: decodes the payload, checks the signature and the sender.
    pub(crate) fn handle_msg(&self, s: &mut CoreState, payload: &[u8]) -> Result<(), Error> {
        // Decode message and check its signature
        let decoded = match &s.validate_fn {
            Some(f) => Message::from_payload(payload, Some(&**f)),
            None => {
                let vs = s.val_set.as_ref();
                Message::from_payload(payload, Some(&|data: &[u8], sig: &[u8]| self.check_validator_signature(vs, data, sig)))
            }
        };
        let msg = match decoded {
            Ok(m) => m,
            Err(err) => {
                log::error!("Failed to decode message from payload address={} err={}", self.address, err);
                return Err(err);
            }
        };

        // Only accept message if the address is valid
        let (_, src) = s.vs().get_by_address(&msg.address);
        let Some(src) = src else {
            log::error!("Invalid address in message address={} msg={}", self.address, msg);
            return Err(ERR_UNAUTHORIZED_ADDRESS());
        };

        self.handle_checked_msg(s, &msg, &src)
    }

    /// Go `handleCheckedMsg`: dispatches by message code; a future message is backlogged.
    pub(crate) fn handle_checked_msg(&self, s: &mut CoreState, msg: &Message, src: &Validator) -> Result<(), Error> {
        // Store the message if it's a future message
        let test_backlog = |s: &mut CoreState, res: Result<(), Error>| -> Result<(), Error> {
            if let Err(err) = &res {
                if *err == ERR_FUTURE_MESSAGE() {
                    self.store_backlog(s, msg.clone(), src);
                }
            }
            res
        };

        match msg.code {
            MSG_PREPREPARE => {
                let r = self.handle_preprepare(s, msg, src);
                test_backlog(s, r)
            }
            MSG_PREPARE => {
                let r = self.handle_prepare(s, msg, src);
                test_backlog(s, r)
            }
            MSG_COMMIT => {
                let r = self.handle_commit(s, msg, src);
                test_backlog(s, r)
            }
            MSG_ROUND_CHANGE => {
                let r = self.handle_round_change(s, msg, src);
                test_backlog(s, r)
            }
            _ => {
                log::error!("Invalid message address={} from={} msg={}", self.address, src, msg);
                Err(ERR_INVALID_MESSAGE())
            }
        }
    }

    /// Go `handleTimeoutMsg`.
    pub(crate) fn handle_timeout_msg(&self, s: &mut CoreState) {
        // If we're not waiting for round change yet, we can try to catch up
        // the max round with F+1 round change message. We only need to catch up
        // if the max round is larger than current round.
        if !s.waiting_for_round_change {
            let f = s.vs().f();
            let max_round = s.round_change_set.as_ref().unwrap_or_else(|| panic!("invalid memory address or nil pointer dereference: nil round change set")).max_round(f + 1);
            if let Some(max_round) = max_round {
                if max_round > 0 && U256::from(max_round as u64) > s.cur().round() {
                    self.send_round_change(s, U256::from(max_round as u64));
                    return;
                }
            }
        }

        let (last_proposal, _) = self.backend.last_proposal();
        match last_proposal {
            Some(lp) if lp.number() >= s.cur().sequence() => {
                log::trace!("round change timeout, catch up latest sequence number={}", lp.number_u64());
                self.start_new_round(s, &U256::ZERO);
            }
            _ => self.send_next_round_change(s),
        }
    }
}
