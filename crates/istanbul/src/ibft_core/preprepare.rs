//! Port of `ibft/core/preprepare.go`.

use std::time::Instant;

use quorum_consensus::{Error, ERR_FUTURE_BLOCK};

use super::core::{low_u64, Core, CoreState};
use super::events::BacklogEvent;
use super::timer::Timer;
use crate::errors::{ERR_FAILED_DECODE_PREPREPARE, ERR_NOT_FROM_PROPOSER, ERR_OLD_MESSAGE};
use crate::ibft_types::{encode, Message, MSG_PREPREPARE, STATE_ACCEPT_REQUEST, STATE_PREPARED, STATE_PREPREPARED};
use crate::types::{Preprepare, Request};
use crate::validator::Validator;

impl Core {
    /// Go `sendPreprepare`.
    pub(crate) fn send_preprepare(&self, s: &CoreState, request: &Request) {
        // If I'm the proposer and I have the same sequence with the proposal
        if s.cur().sequence() == request.proposal.number() && self.is_proposer_in(s) {
            let cur_view = s.current_view();
            let preprepare = encode(&Preprepare { view: cur_view, proposal: request.proposal.clone() });
            self.broadcast(s, Message { code: MSG_PREPREPARE, msg: preprepare, ..Default::default() });
        }
    }

    /// Go `handlePreprepare`.
    pub(crate) fn handle_preprepare(&self, s: &mut CoreState, msg: &Message, src: &Validator) -> Result<(), Error> {
        // Decode PRE-PREPARE
        let preprepare: Preprepare = msg.decode().map_err(|_| ERR_FAILED_DECODE_PREPREPARE())?;

        // Ensure we have the same view with the PRE-PREPARE message
        // If it is old message, see if we need to broadcast COMMIT
        if let Err(err) = self.check_message(s, MSG_PREPREPARE, Some(&preprepare.view)) {
            if err == ERR_OLD_MESSAGE() {
                // Get validator set for the given proposal
                let val_set = self.backend.parent_validators(&preprepare.proposal).copy();
                let previous_proposer = self.backend.get_proposer(preprepare.proposal.number_u64().wrapping_sub(1));
                val_set.calc_proposer(&previous_proposer, low_u64(&preprepare.view.round));
                // Broadcast COMMIT if it is an existing block
                // 1. The proposer needs to be a proposer matches the given (Sequence + Round)
                // 2. The given block must exist
                if val_set.is_proposer(&src.address())
                    && self.backend.has_propsal(&preprepare.proposal.hash(), &preprepare.proposal.number())
                {
                    self.send_commit_for_old_block(s, &preprepare.view, preprepare.proposal.hash());
                    return Ok(());
                }
            }
            return Err(err);
        }

        // Check if the message comes from current proposer
        if !s.vs().is_proposer(&src.address()) {
            log::warn!("Ignore preprepare messages from non-proposer from={} state={}", src, s.state);
            return Err(ERR_NOT_FROM_PROPOSER());
        }

        // Verify the proposal we received
        let (duration, verified) = self.backend.verify(&preprepare.proposal);
        if let Err(err) = verified {
            // if it's a future block, we will handle it again after the duration
            if err == ERR_FUTURE_BLOCK {
                log::info!("Proposed block will be handled in the future from={} state={} err={} duration={:?}", src, s.state, err, duration);
                self.stop_future_preprepare_timer();
                let mux = self.backend.event_mux();
                let ev = BacklogEvent { src: *src, msg: msg.clone() };
                let timer = Timer::after_func(duration, move || {
                    let _ = mux.post(ev);
                });
                self.timers.lock().unwrap().future_preprepare_timer = Some(timer);
            } else {
                log::warn!("Failed to verify proposal from={} state={} err={} duration={:?}", src, s.state, err, duration);
                self.send_next_round_change(s);
            }
            return Err(err);
        }

        // Here is about to accept the PRE-PREPARE
        if s.state == STATE_ACCEPT_REQUEST {
            // Send ROUND CHANGE if the locked proposal and the received proposal are different
            if s.cur().is_hash_locked() {
                if preprepare.proposal.hash() == s.cur().get_locked_hash() {
                    // Broadcast COMMIT and enters Prepared state directly
                    self.accept_preprepare(s, preprepare);
                    self.set_state(s, STATE_PREPARED);
                    self.send_commit(s);
                } else {
                    // Send round change
                    self.send_next_round_change(s);
                }
            } else {
                // Either
                //   1. the locked proposal and the received proposal match
                //   2. we have no locked proposal
                self.accept_preprepare(s, preprepare);
                self.set_state(s, STATE_PREPREPARED);
                self.send_prepare(s);
            }
        }

        Ok(())
    }

    /// Go `acceptPreprepare`.
    pub(crate) fn accept_preprepare(&self, s: &mut CoreState, preprepare: Preprepare) {
        s.consensus_timestamp = Some(Instant::now());
        s.cur_mut().set_preprepare(preprepare);
    }
}
