//! Port of `ibft/core/request.go`.

use quorum_consensus::Error;

use super::core::{low_i64, Core, CoreState};
use crate::errors::{ERR_FUTURE_MESSAGE, ERR_INVALID_MESSAGE, ERR_OLD_MESSAGE};
use crate::events::RequestEvent;
use crate::ibft_types::STATE_ACCEPT_REQUEST;
use crate::types::Request;

impl Core {
    /// Go `handleRequest`.
    pub(crate) fn handle_request(&self, s: &mut CoreState, request: &Request) -> Result<(), Error> {
        let seq = s.cur().sequence();
        if let Err(err) = self.check_request_msg(s, Some(request)) {
            if err == ERR_INVALID_MESSAGE() {
                log::warn!("invalid request state={} seq={}", s.state, seq);
                return Err(err);
            }
            log::warn!(
                "unexpected request state={} seq={} err={} number={} hash={}",
                s.state,
                seq,
                err,
                request.proposal.number(),
                request.proposal.hash()
            );
            return Err(err);
        }
        log::trace!("handleRequest state={} seq={} number={} hash={}", s.state, seq, request.proposal.number(), request.proposal.hash());

        s.cur_mut().pending_request = Some(request.clone());
        if s.state == STATE_ACCEPT_REQUEST {
            self.send_preprepare(s, request);
        }
        Ok(())
    }

    /// Go `checkRequestMsg`: check request state
    /// return errInvalidMessage if the message is invalid
    /// return errFutureMessage if the sequence of proposal is larger than current sequence
    /// return errOldMessage if the sequence of proposal is smaller than current sequence
    ///
    /// `None` is Go's nil request (a `Request` always holds a proposal).
    pub(crate) fn check_request_msg(&self, s: &CoreState, request: Option<&Request>) -> Result<(), Error> {
        let Some(request) = request else {
            return Err(ERR_INVALID_MESSAGE());
        };

        match s.cur().sequence().cmp(&request.proposal.number()) {
            std::cmp::Ordering::Greater => Err(ERR_OLD_MESSAGE()),
            std::cmp::Ordering::Less => Err(ERR_FUTURE_MESSAGE()),
            std::cmp::Ordering::Equal => Ok(()),
        }
    }

    /// Go `storeRequestMsg`.
    pub(crate) fn store_request_msg(&self, s: &CoreState, request: Request) {
        log::trace!("Store future request state={} number={} hash={}", s.state, request.proposal.number(), request.proposal.hash());

        let mut pending = self.pending_requests.lock().unwrap();
        // Go: float32(-request.Proposal.Number().Int64())
        let prio = low_i64(&request.proposal.number()).wrapping_neg() as f32;
        pending.push(request, prio);
    }

    /// Go `processPendingRequests`: posts every pending request of the current sequence as a
    /// `RequestEvent` (Go posts from a new goroutine; the mux's `post` does not block). The
    /// queue holds `Request`s only, so Go's "Malformed request, skip" branch cannot occur.
    pub(crate) fn process_pending_requests(&self, s: &CoreState) {
        let mut pending = self.pending_requests.lock().unwrap();

        while !pending.empty() {
            let (r, prio) = pending.pop();
            // Push back if it's a future message
            if let Err(err) = self.check_request_msg(s, Some(&r)) {
                if err == ERR_FUTURE_MESSAGE() {
                    log::trace!("Stop processing request number={} hash={}", r.proposal.number(), r.proposal.hash());
                    pending.push(r, prio);
                    break;
                }
                log::trace!("Skip the pending request number={} hash={} err={}", r.proposal.number(), r.proposal.hash(), err);
                continue;
            }
            log::trace!("Post pending request number={} hash={}", r.proposal.number(), r.proposal.hash());

            self.send_event(RequestEvent { proposal: r.proposal });
        }
    }
}
