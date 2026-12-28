//! Port of `qbft/core/handler.go`: `Start`/`Stop`, the event loop and message dispatch,
//! signature verification and the loggers.
//!
//! # The event loop
//!
//! Go's `handleEvents` goroutine `select`s over three mux subscriptions: (1) `RequestEvent`,
//! `MessageEvent` and `backlogEvent`; (2) `timeoutEvent`; (3) `FinalCommittedEvent`, and
//! returns when any of them is closed. Here one handler thread owns a single subscription to
//! all five types and handles its events in posting order; Go's `select` picks among ready
//! channels at random, so FIFO order is one of the schedules Go can run. Go's `Stop`
//! unsubscribes (closing the channels); the Rust subscription belongs to the handler thread,
//! so `stop` raises the handler's quit flag and posts a [`StopEvent`] to wake it, and the
//! handler drops (unsubscribes) its subscription when it exits. A closed mux (all
//! subscriptions dropped) also ends the loop, as a closed channel does in Go.

use std::any::TypeId;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use quorum_common::Address;
use quorum_consensus::Error;

use super::core::{BigRound, Core, CoreState};
use super::errors::*;
use super::events::{BacklogEvent, RoundTimeoutEvent, StopEvent, TimeoutEvent};
use super::types::Request;
use crate::events::{downcast, AnyEvent, FinalCommittedEvent, MessageEvent, RequestEvent, Subscription};
use crate::qbft_types::{self, Msg, QbftMessage};

/// A running handler thread (Go `handlerWg` entry).
pub(crate) struct HandlerHandle {
    quit: Arc<AtomicBool>,
    join: JoinHandle<()>,
}

impl Core {
    /// Go `Start`: subscribes to the events, starts the handler and starts a new round from
    /// the last sequence + 1.
    ///
    /// Go starts the handler goroutine before `startNewRound(0)`; here the round is started
    /// first (with the subscription already in place, so nothing posted meanwhile is lost).
    /// That is the Go schedule in which the handler goroutine runs after `startNewRound`, and
    /// it avoids Go's race of handling an event before `c.current` exists (a nil dereference).
    pub fn start(&self) -> Result<(), Error> {
        log::info!("QBFT: start address={}", self.address);
        // Tests will handle events itself, so we have to make subscribeEvents()
        // be able to call in test.
        let sub = self.subscribe_events();

        // Start a new round from last sequence + 1
        {
            let mut st = self.current_mutex.lock().unwrap();
            self.start_new_round(&mut st, &BigRound::new(quorum_common::U256::ZERO));
        }

        let quit = Arc::new(AtomicBool::new(false));
        let core = self.self_ref.upgrade().expect("QBFT: core is not shared");
        let q = quit.clone();
        let join = std::thread::Builder::new()
            .name("qbft-core".into())
            .spawn(move || core.handle_events(sub, q))
            .expect("spawning the qbft handler thread");
        self.handlers.lock().unwrap().push(HandlerHandle { quit, join });
        Ok(())
    }

    /// Go `Stop`: stops the timers, unsubscribes and waits for the handler to exit.
    pub fn stop(&self) -> Result<(), Error> {
        log::info!("QBFT: stopping... address={}", self.address);
        {
            let mut st = self.current_mutex.lock().unwrap();
            self.stop_timer(&mut st);
        }
        let handlers: Vec<HandlerHandle> = std::mem::take(&mut *self.handlers.lock().unwrap());
        for h in &handlers {
            h.quit.store(true, Ordering::SeqCst);
        }
        self.unsubscribe_events();

        // Make sure the handler goroutine exits
        for h in handlers {
            if h.join.thread().id() != std::thread::current().id() {
                let _ = h.join.join();
            }
        }
        log::info!("QBFT: stopped address={}", self.address);
        Ok(())
    }

    /// Go `subscribeEvents`: one subscription for the external events (`RequestEvent`,
    /// `MessageEvent`) and the internal ones (`backlogEvent`, `timeoutEvent`), plus
    /// `FinalCommittedEvent` (see the module documentation).
    pub(crate) fn subscribe_events(&self) -> Subscription {
        self.event_mux().subscribe(&[
            // external events
            TypeId::of::<RequestEvent>(),
            TypeId::of::<MessageEvent>(),
            // internal events
            TypeId::of::<BacklogEvent>(),
            TypeId::of::<TimeoutEvent>(),
            TypeId::of::<RoundTimeoutEvent>(),
            TypeId::of::<FinalCommittedEvent>(),
            TypeId::of::<StopEvent>(),
        ])
    }

    /// Go `unsubscribeEvents`: wakes the handler threads (whose quit flags are set) so that
    /// they drop their subscriptions.
    fn unsubscribe_events(&self) {
        self.send_event(StopEvent);
    }

    /// Go `handleEvents`: the main QBFT handler loop, processing all incoming messages
    /// sequentially. Each time a message is processed, the internal QBFT state is mutated.
    ///
    /// When processing a message it makes sure that the message matches the current state:
    /// - a past message (an older round, or a state that already got acknowledged, e.g. a
    ///   PREPARE while already Prepared) is discarded;
    /// - a future message (a future round, or a state yet to be reached, e.g. a COMMIT while
    ///   Preprepared) is added to the backlog for future processing;
    /// - otherwise the message is handled.
    ///
    /// Each time a message is successfully handled it is gossiped to the other validators.
    pub(crate) fn handle_events(&self, sub: Subscription, quit: Arc<AtomicBool>) {
        loop {
            let event = match sub.chan().recv() {
                Ok(e) => e,
                Err(_) => break,
            };
            if quit.load(Ordering::SeqCst) {
                break;
            }

            self.dispatch(&event);
            // StopEvent: only wakes the loop (the quit flag is checked above)
        }

        // Clear state
        let mut st = self.current_mutex.lock().unwrap();
        st.current = None;
        self.sync_pending_hash(&st);
        drop(st);
        drop(sub);
    }

    /// The body of Go's `select` cases: handles one event (a real event arrived, process the
    /// interesting content).
    pub(crate) fn dispatch(&self, event: &AnyEvent) {
        if let Some(ev) = downcast::<RequestEvent>(event) {
            // we are block proposer and look to get our block proposal validated by other
            // validators
            let r = Request::new(ev.proposal.clone());
            let mut st = self.current_mutex.lock().unwrap();
            if let Err(err) = self.handle_request(&mut st, r.clone()) {
                if err == ERR_FUTURE_MESSAGE() {
                    // store request for later treatment
                    self.store_request_msg(&st, r);
                }
            }
        } else if let Some(ev) = downcast::<MessageEvent>(event) {
            // we received a message from another validator
            let res = {
                let mut st = self.current_mutex.lock().unwrap();
                self.handle_encoded_msg(&mut st, ev.code, &ev.payload)
            };
            if res.is_err() {
                return;
            }

            // if successfully processed, we gossip message to other validators
            let _ = self.backend.gossip(&self.val_set(), ev.code, &ev.payload);
        } else if let Some(ev) = downcast::<BacklogEvent>(event) {
            // we process again a future message that was backlogged
            // no need to check signature as it was already node when we first received
            // message
            let res = {
                let mut st = self.current_mutex.lock().unwrap();
                self.handle_decoded_message(&mut st, ev.msg.clone())
            };
            if res.is_err() {
                return;
            }

            let data = quorum_rlp::encode(&ev.msg);

            // if successfully processed, we gossip message to other validators
            let _ = self.backend.gossip(&self.val_set(), ev.msg.code(), &data);
        } else if downcast::<TimeoutEvent>(event).is_some() {
            // we received a round change timeout
            let mut st = self.current_mutex.lock().unwrap();
            self.handle_timeout_msg(&mut st);
        } else if let Some(ev) = downcast::<RoundTimeoutEvent>(event) {
            // a round change timer fired: only handle it if it is still the current timer
            // (a stopped or replaced timer whose callback had already started is stale)
            let mut st = self.current_mutex.lock().unwrap();
            if st.round_change_timer.as_ref().map(|t| t.id()) == Some(ev.timer_id) {
                self.handle_timeout_msg(&mut st);
            }
        } else if downcast::<FinalCommittedEvent>(event).is_some() {
            // our block proposal got committed
            let mut st = self.current_mutex.lock().unwrap();
            let _ = self.handle_final_committed(&mut st);
        }
    }

    /// Go `handleEncodedMsg`: decodes, verifies the signatures of and handles a message.
    pub(crate) fn handle_encoded_msg(&self, st: &mut CoreState, code: u64, data: &[u8]) -> Result<(), Error> {
        if !qbft_types::message_codes().contains(&code) {
            log::error!("QBFT: invalid message event code address={} code={} data={}", self.address, code, hex_bytes(data));
            return Err(Error::msg(format!("invalid message event code {}", code)));
        }

        // Decode data into a QBFTMessage
        let mut m = match qbft_types::decode(code, data) {
            Ok(m) => m,
            Err(err) => {
                log::error!("QBFT: invalid message address={} code={} data={} err={}", self.address, code, hex_bytes(data), err);
                return Err(err);
            }
        };

        // Verify signatures and set source address
        self.verify_signatures(st, &mut m)?;

        self.handle_decoded_message(st, m)
    }

    /// Go `handleDecodedMessage`: future messages go to the backlog.
    pub(crate) fn handle_decoded_message(&self, st: &mut CoreState, m: Msg) -> Result<(), Error> {
        let view = m.view();
        if let Err(err) = self.check_message(st, m.code(), &view) {
            // Store in the backlog it it's a future message
            if err == ERR_FUTURE_MESSAGE() {
                self.add_to_backlog(st, m);
            }
            return Err(err);
        }

        self.deliver_message(st, m)
    }

    /// Go `deliverMessage`: delivers to the specific message handler.
    pub(crate) fn deliver_message(&self, st: &mut CoreState, m: Msg) -> Result<(), Error> {
        match m {
            Msg::Preprepare(p) => self.handle_preprepare_msg(st, p),
            Msg::Prepare(p) => self.handle_prepare(st, p),
            Msg::Commit(c) => self.handle_commit_msg(st, c),
            Msg::RoundChange(rc) => self.handle_round_change(st, rc),
        }
    }

    /// Go `handleTimeoutMsg`: moves to the next round and broadcasts a ROUND-CHANGE.
    pub(crate) fn handle_timeout_msg(&self, st: &mut CoreState) {
        let logger = self.current_logger(st, true, None);
        // Start the new round
        let round = st.cur().round;
        let next_round = BigRound::new(round.wrapping_add(quorum_common::U256::from(1u64)));

        log::warn!("QBFT: TIMER CHANGING ROUND {} pr={}", logger, fmt_opt(st.cur().prepared_round));
        self.start_new_round(st, &next_round);
        log::warn!("QBFT: TIMER CHANGED ROUND {} pr={}", logger, fmt_opt(st.cur().prepared_round));

        // Send Round Change
        self.broadcast_round_change(st, &next_round);
    }

    /// The signer of `payload` (Go `c.validateFn`).
    fn validate(&self, st: &CoreState, payload: &[u8], sig: &[u8]) -> Result<Address, Error> {
        match &st.validate_fn {
            Some(f) => f(payload, sig),
            None => self.check_validator_signature(payload, sig),
        }
    }

    /// Go `verifySignatures`: verifies the signature of the message and of the justification
    /// payloads piggybacked on it (the PREPAREs of a ROUND-CHANGE, the ROUND-CHANGE payloads
    /// of a PRE-PREPARE; as in Go, not the PREPAREs of a PRE-PREPARE), and sets their source
    /// addresses.
    pub(crate) fn verify_signatures(&self, st: &CoreState, m: &mut Msg) -> Result<(), Error> {
        let logger = self.current_logger(st, true, Some(&*m));

        // Verifies the signature of a single message or payload
        let verify = |payload: Vec<u8>, sig: &[u8]| -> Result<Address, Error> {
            match self.validate(st, &payload, sig) {
                Ok(source) => Ok(source),
                Err(err) => {
                    log::error!("QBFT: invalid message signature {} err={}", logger, err);
                    Err(ERR_INVALID_SIGNER())
                }
            }
        };

        // Verifies the signature of the message
        let source = verify(m.encode_payload_for_signing(), m.signature())?;
        m.set_source(source);

        // Verifies the signature of piggybacked justification payloads.
        match m {
            Msg::RoundChange(rc) => {
                for p in rc.justification.iter_mut() {
                    let source = verify(p.payload_for_signing(), p.signature())?;
                    p.set_source(source);
                }
            }
            Msg::Preprepare(pp) => {
                for p in pp.justification_round_changes.iter_mut() {
                    let source = verify(p.payload_for_signing(), p.signature())?;
                    p.set_source(source);
                }
            }
            _ => {}
        }

        Ok(())
    }
}

/// Go's `%v` of a `*big.Int` that may be nil.
pub(crate) fn fmt_opt(v: Option<quorum_common::U256>) -> String {
    match v {
        Some(v) => v.to_string(),
        None => "<nil>".to_string(),
    }
}

/// Go's log formatting of a `[]byte` context value (hex).
pub(crate) fn hex_bytes(b: &[u8]) -> String {
    quorum_common::hexutil::encode(b)
}
