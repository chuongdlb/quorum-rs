//! Port of `ibft/core/roundchange.go`.

use std::collections::HashMap;

use quorum_common::{Hash, U256};
use quorum_consensus::Error;

use super::core::{low_u64, Core, CoreState};
use super::message_set::MessageSet;
use crate::errors::{ERR_IGNORED, ERR_INVALID_MESSAGE};
use crate::ibft_types::{encode, Message, MSG_ROUND_CHANGE};
use crate::types::{Subject, View};
use crate::validator::{Validator, ValidatorSet};

impl Core {
    /// Go `sendNextRoundChange`: sends the ROUND CHANGE message with current round + 1.
    pub(crate) fn send_next_round_change(&self, s: &mut CoreState) {
        let cv = s.current_view();
        self.send_round_change(s, cv.round.wrapping_add(U256::from(1u64)));
    }

    /// Go `sendRoundChange`: sends the ROUND CHANGE message with the given round.
    pub(crate) fn send_round_change(&self, s: &mut CoreState, round: U256) {
        let cv = s.current_view();
        if cv.round >= round {
            log::error!("Cannot send out the round change state={} current round={} target round={}", s.state, cv.round, round);
            return;
        }

        self.catch_up_round(
            s,
            &View {
                // The round number we'd like to transfer to.
                round,
                sequence: cv.sequence,
            },
        );

        // Now we have the new round number and sequence number
        let cv = s.current_view();
        let rc = Subject { view: cv, digest: Hash::ZERO };

        let payload = encode(&rc);

        self.broadcast(s, Message { code: MSG_ROUND_CHANGE, msg: payload, ..Default::default() });
    }

    /// Go `handleRoundChange`.
    pub(crate) fn handle_round_change(&self, s: &mut CoreState, msg: &Message, src: &Validator) -> Result<(), Error> {
        // Decode ROUND CHANGE message
        let rc: Subject = match msg.decode() {
            Ok(rc) => rc,
            Err(err) => {
                log::error!("Failed to decode ROUND CHANGE state={} from={} err={}", s.state, src.address().hex(), err);
                return Err(ERR_INVALID_MESSAGE());
            }
        };

        self.check_message(s, MSG_ROUND_CHANGE, Some(&rc.view))?;

        let cv = s.current_view();
        let round_view = &rc.view;

        // Add the ROUND CHANGE message to its message set and return how many
        // messages we've got with the same round number and sequence number.
        let num = match s.rcs_mut().add(&round_view.round, msg.clone()) {
            Ok(n) => n as i64,
            Err(err) => {
                log::warn!(
                    "Failed to add round change message state={} from={} msg={} err={}",
                    s.state,
                    src.address().hex(),
                    msg,
                    err
                );
                return Err(err);
            }
        };

        // Once we received f+1 ROUND CHANGE messages, those messages form a weak certificate.
        // If our round number is smaller than the certificate's round number, we would
        // try to catch up the round number.
        if s.waiting_for_round_change && num == s.vs().f() + 1 {
            if cv.round < round_view.round {
                self.send_round_change(s, round_view.round);
            }
            return Ok(());
        } else if num == self.quorum_size(s) && (s.waiting_for_round_change || cv.round < round_view.round) {
            // We've received 2f+1/Ceil(2N/3) ROUND CHANGE messages, start a new round immediately.
            self.start_new_round(s, &round_view.round);
            return Ok(());
        } else if cv.round < round_view.round {
            // Only gossip the message with current round to other validators.
            return Err(ERR_IGNORED());
        }
        Ok(())
    }
}

/// Go `roundChangeSet`: the ROUND-CHANGE messages per round (Go guards it with `mu`; it is owned
/// by the core state here).
pub struct RoundChangeSet {
    pub(crate) validator_set: ValidatorSet,
    pub(crate) round_changes: HashMap<u64, MessageSet>,
}

impl RoundChangeSet {
    /// Go `newRoundChangeSet`.
    pub fn new(val_set: ValidatorSet) -> RoundChangeSet {
        RoundChangeSet { validator_set: val_set, round_changes: HashMap::new() }
    }

    /// Go `Add`: adds the round and message into round change set; returns the number of
    /// messages of that round.
    pub fn add(&mut self, r: &U256, msg: Message) -> Result<usize, Error> {
        let round = low_u64(r);
        let vs = &self.validator_set;
        let set = self.round_changes.entry(round).or_insert_with(|| MessageSet::new(vs.clone()));
        set.add(msg)?;
        Ok(set.size())
    }

    /// Go `Clear`: deletes the messages with smaller round (and empty sets).
    pub fn clear(&mut self, round: &U256) {
        let round = low_u64(round);
        self.round_changes.retain(|k, rms| !(rms.values().is_empty() || *k < round));
    }

    /// Go `MaxRound`: returns the max round which the number of messages is equal or larger
    /// than num. The value is Go's `big.NewInt(int64(k))`, an `int64` (a round of 2^63 or more
    /// is negative, as in Go).
    pub fn max_round(&self, num: i64) -> Option<i64> {
        let mut max_round: Option<i64> = None;
        for (k, rms) in &self.round_changes {
            if (rms.size() as i64) < num {
                continue;
            }
            let r = *k as i64;
            if max_round.map_or(true, |m| m < r) {
                max_round = Some(r);
            }
        }
        max_round
    }
}
