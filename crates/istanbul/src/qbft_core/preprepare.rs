//! Port of `qbft/core/preprepare.go`: sending and handling PRE-PREPARE messages.

use std::time::Instant;

use quorum_consensus::{Error, ERR_FUTURE_BLOCK};

use super::core::{low64, Core, CoreState};
use super::errors::*;
use super::events::BacklogEvent;
use super::handler::hex_bytes;
use super::justification::is_justified;
use super::timer::Timer;
use super::types::{Request, STATE_ACCEPT_REQUEST, STATE_PREPREPARED};
use crate::qbft_types::{Msg, Preprepare, QbftMessage};

impl Core {
    /// Go `sendPreprepareMsg`: called when we are the proposer, either after `miner.Seal()`
    /// or after a round change. Creates and signs the PRE-PREPARE message for the request's
    /// proposal, extends it with the ROUND-CHANGE and PREPARE justifications of the request and
    /// broadcasts it. (Go takes `currentMutex` here; the caller holds the state lock.)
    pub(crate) fn send_preprepare_msg(&self, st: &mut CoreState, request: &Request) {
        let logger = self.current_logger(st, true, None);

        // If I'm the proposer and I have the same sequence with the proposal
        if st.cur().sequence == request.proposal.number() && self.is_proposer() {
            // Creates PRE-PREPARE message
            let cur_view = self.current_view(st);
            let mut preprepare = Preprepare::new(cur_view.sequence, cur_view.round, request.proposal.clone());
            preprepare.set_source(self.address);

            // Sign payload
            let encoded_payload = preprepare.encode_payload_for_signing();
            let signature = match self.backend.sign(&encoded_payload) {
                Ok(s) => s,
                Err(err) => {
                    log::error!("QBFT: failed to sign PRE-PREPARE message {} err={}", logger.with_msg(&preprepare), err);
                    return;
                }
            };
            preprepare.set_signature(signature);

            // Extend PRE-PREPARE message with ROUND-CHANGE justification
            if let Some(rc_messages) = &request.rc_messages {
                preprepare.justification_round_changes = Vec::new();
                for m in rc_messages.values() {
                    if let Msg::RoundChange(rc) = m {
                        preprepare.justification_round_changes.push(rc.signed.clone());
                        log::trace!("QBFT: add ROUND-CHANGE justification rc={}", rc.signed);
                    }
                }
                log::trace!(
                    "QBFT: extended PRE-PREPARE message with ROUND-CHANGE justifications justifications={}",
                    preprepare.justification_round_changes.len()
                );
            }

            // Extend PRE-PREPARE message with PREPARE justification
            if let Some(prepares) = &request.prepare_messages {
                preprepare.justification_prepares = prepares.clone();
                log::trace!(
                    "QBFT: extended PRE-PREPARE message with PREPARE justification justification={}",
                    preprepare.justification_prepares.len()
                );
            }

            // RLP-encode message
            let payload = quorum_rlp::encode(&preprepare);

            let logger = logger.with_msg(&preprepare);
            let block_number = low64(&preprepare.proposal.number());
            let block_hash = preprepare.proposal.hash();

            log::info!(
                "QBFT: broadcast PRE-PREPARE message {} block.number={} block.hash={} payload={}",
                logger,
                block_number,
                block_hash,
                hex_bytes(&payload)
            );

            // Broadcast RLP-encoded message
            if let Err(err) = self.backend.broadcast(&self.val_set(), preprepare.code(), &payload) {
                log::error!("QBFT: failed to broadcast PRE-PREPARE message {} err={}", logger, err);
                return;
            }

            // Set the preprepareSent to the current round
            st.cur_mut().preprepare_sent = cur_view.round;
        }
    }

    /// Go `handlePreprepareMsg`: validates that the PRE-PREPARE comes from the proposer, its
    /// justification (round > 0) and its block proposal, then accepts it.
    pub(crate) fn handle_preprepare_msg(&self, st: &mut CoreState, preprepare: Preprepare) -> Result<(), Error> {
        let logger = format!(
            "{} proposal.number={} proposal.hash={}",
            self.current_logger(st, true, Some(&preprepare)),
            low64(&preprepare.proposal.number()),
            preprepare.proposal.hash()
        );

        log::info!("QBFT: handle PRE-PREPARE message address={}", self.address);

        // Validates PRE-PREPARE message comes from current proposer
        let val_set = self.val_set();
        if !val_set.is_proposer(&preprepare.source()) {
            log::warn!(
                "QBFT: ignore PRE-PREPARE message from non proposer {} proposer={}",
                logger,
                val_set.get_proposer().map(|v| v.address().to_string()).unwrap_or_else(|| "<nil>".into())
            );
            return Err(ERR_NOT_FROM_PROPOSER());
        }

        // Validates PRE-PREPARE message justification
        if low64(&preprepare.round) > 0 {
            if let Err(err) = is_justified(
                &preprepare.proposal,
                &preprepare.justification_round_changes,
                &preprepare.justification_prepares,
                self.quorum_size(st),
            ) {
                log::warn!("QBFT: invalid PRE-PREPARE message justification {} err={}", logger, err);
                return Err(ERR_INVALID_PREPARED_BLOCK());
            }
        }

        // Validates PRE-PREPARE block proposal we received
        let (duration, res) = self.backend.verify(&preprepare.proposal);
        if let Err(err) = res {
            // if it's a future block, we will handle it again after the duration
            if err == ERR_FUTURE_BLOCK {
                log::info!(
                    "QBFT: PRE-PREPARE block proposal is in the future (will be treated again later) {} duration={:?}",
                    logger,
                    duration
                );

                // start a timer to re-input PRE-PREPARE message as a backlog event
                self.stop_future_preprepare_timer(st);
                let weak = self.self_ref.clone();
                let msg = preprepare.clone();
                st.future_preprepare_timer = Some(Timer::after_func(duration, move || {
                    if let Some(core) = weak.upgrade() {
                        let validator = core.val_set.read().unwrap().as_ref().and_then(|vs| vs.get_by_address(&msg.source()).1);
                        core.send_event(BacklogEvent { src: validator, msg: Msg::Preprepare(msg) });
                    }
                }));
            } else {
                log::warn!("QBFT: invalid PRE-PREPARE block proposal {} err={}", logger, err);
            }

            return Err(err);
        }

        // Here is about to accept the PRE-PREPARE
        if st.state == STATE_ACCEPT_REQUEST {
            log::info!("QBFT: accepted PRE-PREPARE message address={}", self.address);

            // Re-initialize ROUND-CHANGE timer
            self.new_round_change_timer(st);
            st.consensus_timestamp = Some(Instant::now());

            // Update current state
            st.cur_mut().set_preprepare(preprepare);
            self.set_state(st, STATE_PREPREPARED);

            // Broadcast prepare message to other validators
            self.broadcast_prepare(st);
        }

        Ok(())
    }
}
