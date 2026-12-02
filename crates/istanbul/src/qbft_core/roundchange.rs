//! Port of `qbft/core/roundchange.go`: broadcasting and handling ROUND-CHANGE messages and
//! the round change set.

use std::collections::{HashMap, HashSet};

use quorum_common::{Address, U256};
use quorum_consensus::Error;

use super::core::{low64, BigRound, Core, CoreState};
use super::handler::hex_bytes;
use super::justification::{has_matching_round_change_and_prepares, is_justified};
use super::qbft_msg_set::QbftMsgSet;
use super::types::Request;
use crate::qbft_types::{Msg, Prepare, QbftMessage, RoundChange, SignedRoundChangePayload};
use crate::types::Proposal;
use crate::validator::ValidatorSet;

impl Core {
    /// Go `broadcastNextRoundChange`: broadcasts a ROUND-CHANGE for the current round + 1.
    pub(crate) fn broadcast_next_round_change(&self, st: &mut CoreState) {
        let cv = self.current_view(st);
        self.broadcast_round_change(st, &BigRound::new(cv.round.wrapping_add(U256::from(1u64))));
    }

    /// Go `broadcastRoundChange`: called when the ROUND-CHANGE timer expires (no PRE-PREPARE
    /// or no quorum of COMMITs) or on F+1 ROUND-CHANGEs for a higher round; creates, signs and
    /// broadcasts the ROUND-CHANGE message for `round`, with the prepared round/block of the
    /// current round and the PREPARE justification.
    pub(crate) fn broadcast_round_change(&self, st: &mut CoreState, round: &BigRound) {
        let logger = self.current_logger(st, true, None);

        // Validates new round corresponds to current view
        let cv = self.current_view(st);
        if round.cmp_u256(&cv.round) == std::cmp::Ordering::Less {
            log::error!("QBFT: invalid past target round {} target={}", logger, round);
            return;
        }

        let cur = st.cur();
        let mut round_change = RoundChange::new(cur.sequence, round.value(), cur.prepared_round, cur.prepared_block.as_ref());

        // Sign message
        let encoded_payload = round_change.encode_payload_for_signing();
        let signature = match self.backend.sign(&encoded_payload) {
            Ok(s) => s,
            Err(err) => {
                log::error!("QBFT: failed to sign ROUND-CHANGE message {} err={}", logger.with_msg(&round_change), err);
                return;
            }
        };
        round_change.set_signature(signature);

        // Extend ROUND-CHANGE message with PREPARE justification
        if let Some(prepares) = &st.qbft_prepared_prepares {
            round_change.justification = prepares.clone();
            log::debug!(
                "QBFT: extended ROUND-CHANGE message with PREPARE justification {} justification={}",
                self.current_logger(st, true, Some(&round_change)),
                round_change.justification.len()
            );
        }

        // RLP-encode message
        let data = quorum_rlp::encode(&round_change);

        let logger = logger.with_msg(&round_change);
        log::info!("QBFT: broadcast ROUND-CHANGE message {} payload={}", logger, hex_bytes(&data));

        // Broadcast RLP-encoded message
        if let Err(err) = self.backend.broadcast(&self.val_set(), round_change.code(), &data) {
            log::error!("QBFT: failed to broadcast ROUND-CHANGE message {} err={}", logger, err);
        }
    }

    /// Go `handleRoundChange`: accumulates ROUND-CHANGE messages; on F+1 messages for higher
    /// rounds it moves to the lowest of those rounds, and on a quorum for the current round the
    /// proposer sends a justified PRE-PREPARE (re-proposing the highest prepared block, if
    /// any).
    pub(crate) fn handle_round_change(&self, st: &mut CoreState, round_change: RoundChange) -> Result<(), Error> {
        let logger = self.current_logger(st, true, Some(&round_change));

        let view = round_change.view();
        let current_round = self.current_view(st).round;
        let cr = low64(&current_round);

        {
            let rcs = st.round_change_set.as_ref().expect("QBFT: nil round change set");
            // number of validators we received ROUND-CHANGE from for a round higher than the
            // current one
            let num = rcs.higher_round_messages(cr);
            // number of validators we received ROUND-CHANGE from for the current round
            let current_round_messages = rcs.get_rc_messages_for_given_round(cr);
            log::info!(
                "QBFT: handle ROUND-CHANGE message {} higherRoundChanges.count={} currentRoundChanges.count={}",
                logger,
                num,
                current_round_messages
            );
        }

        // Add ROUND-CHANGE message to message set
        if view.round >= current_round {
            let mut prepare_messages: Option<Vec<Prepare>> = None;
            let mut pr: Option<U256> = None;
            let mut pb: Option<Proposal> = None;
            if round_change.prepared_round.is_some()
                && round_change.prepared_block.is_some()
                && !round_change.justification.is_empty()
            {
                prepare_messages = Some(round_change.justification.clone());
                pr = round_change.prepared_round;
                pb = round_change.prepared_block.clone();
            }
            let quorum = self.quorum_size(st);
            let rcs = st.round_change_set.as_mut().expect("QBFT: nil round change set");
            if let Err(err) = rcs.add(low64(&view.round), round_change, pr, pb, prepare_messages, quorum) {
                log::warn!("QBFT: failed to add ROUND-CHANGE message {} err={}", logger, err);
                return Err(err);
            }
        }

        let (num, current_round_messages) = {
            let rcs = st.round_change_set.as_ref().expect("QBFT: nil round change set");
            (rcs.higher_round_messages(cr), rcs.get_rc_messages_for_given_round(cr))
        };
        let logger = format!("{} higherRoundChanges.count={} currentRoundChanges.count={}", logger, num, current_round_messages);

        let f = self.val_set().f();
        if num as i64 == f + 1 {
            // We received F+1 ROUND-CHANGE messages (this may happen before our timeout
            // exprired) we start new round and broadcast ROUND-CHANGE message
            let new_round = st.round_change_set.as_ref().unwrap().get_min_round_change(&current_round);

            log::info!("QBFT: received F+1 ROUND-CHANGE messages {} F={}", logger, f);

            self.start_new_round(st, &new_round);
            self.broadcast_round_change(st, &new_round);
        } else if (current_round_messages as i64) >= self.quorum_size(st)
            && self.is_proposer()
            && st.cur().preprepare_sent < current_round
        {
            log::info!("QBFT: received quorum of ROUND-CHANGE messages {}", logger);

            // We received quorum of ROUND-CHANGE for current round and we are proposer

            // If we have received a quorum of PREPARE message
            // then we propose the same block proposal again if not we
            // propose the block proposal that we generated
            let (_, mut proposal) = self.highest_prepared(st, cr);
            if proposal.is_none() {
                match st.current.as_ref().and_then(|c| c.pending_request.as_ref()) {
                    Some(r) => proposal = Some(r.proposal.clone()),
                    None => {
                        log::warn!("round change returns an error: no proposal as pending request is nil");
                        return Err(Error::msg("no proposal as pending request is nil"));
                    }
                }
            }
            let proposal = proposal.unwrap();

            // Prepare justification for ROUND-CHANGE messages
            let rcs = st.round_change_set.as_ref().unwrap();
            let round_change_messages = rcs.round_changes.get(&cr).cloned().expect("QBFT: nil ROUND-CHANGE message set");
            let rc_signed_payloads: Vec<SignedRoundChangePayload> = round_change_messages
                .values()
                .into_iter()
                .filter_map(|m| match m {
                    Msg::RoundChange(rc) => Some(rc.signed.clone()),
                    _ => None,
                })
                .collect();

            let prepare_messages = rcs.prepare_messages.get(&cr).cloned();
            let quorum = self.quorum_size(st);
            if let Err(err) =
                is_justified(&proposal, &rc_signed_payloads, prepare_messages.as_deref().unwrap_or(&[]), quorum)
            {
                log::error!("QBFT: invalid ROUND-CHANGE message justification {} err={}", logger, err);
                return Ok(());
            }

            let r = Request { proposal, rc_messages: Some(round_change_messages), prepare_messages };
            self.send_preprepare_msg(st, &r);
        } else {
            log::debug!("QBFT: accepted ROUND-CHANGE messages {}", logger);
        }
        Ok(())
    }

    /// Go `highestPrepared`: the highest prepared round and the corresponding prepared block
    /// of the ROUND-CHANGE messages for `round`.
    pub(crate) fn highest_prepared(&self, st: &CoreState, round: u64) -> (Option<U256>, Option<Proposal>) {
        let rcs = st.round_change_set.as_ref().expect("QBFT: nil round change set");
        (rcs.highest_prepared_round.get(&round).copied(), rcs.highest_prepared_block.get(&round).cloned())
    }
}

/// Go `roundChangeSet`: the ROUND-CHANGE messages per round (Go's `uint64` map keys) with the
/// highest prepared round/block and its PREPARE justification. (Go's `mu` is subsumed by the
/// core state lock.)
pub struct RoundChangeSet {
    pub(crate) validator_set: ValidatorSet,
    pub(crate) round_changes: HashMap<u64, QbftMsgSet>,
    pub(crate) prepare_messages: HashMap<u64, Vec<Prepare>>,
    pub(crate) highest_prepared_round: HashMap<u64, U256>,
    pub(crate) highest_prepared_block: HashMap<u64, Proposal>,
}

impl RoundChangeSet {
    /// Go `newRoundChangeSet`.
    pub fn new(val_set: ValidatorSet) -> RoundChangeSet {
        RoundChangeSet {
            validator_set: val_set,
            round_changes: HashMap::new(),
            prepare_messages: HashMap::new(),
            highest_prepared_round: HashMap::new(),
            highest_prepared_block: HashMap::new(),
        }
    }

    /// Go `NewRound`: makes sure the message set and the PREPARE list of the round exist.
    pub fn new_round(&mut self, round: u64) {
        let vs = &self.validator_set;
        self.round_changes.entry(round).or_insert_with(|| QbftMsgSet::new(vs.clone()));
        self.prepare_messages.entry(round).or_default();
    }

    /// Go `Add`: adds the message to the round's set and, if its prepared round is higher than
    /// the round's highest so far and `prepare_messages` justify it, records it as the highest
    /// prepared round/block.
    pub fn add(
        &mut self,
        round: u64,
        msg: RoundChange,
        prepared_round: Option<U256>,
        prepared_block: Option<Proposal>,
        prepare_messages: Option<Vec<Prepare>>,
        quorum_size: i64,
    ) -> Result<(), Error> {
        let vs = &self.validator_set;
        let set = self.round_changes.entry(round).or_insert_with(|| QbftMsgSet::new(vs.clone()));
        let rc_for_check = if prepared_round.is_some() { Some(msg.clone()) } else { None };
        set.add(Msg::RoundChange(msg))?;

        if let Some(pr) = prepared_round {
            if self.highest_prepared_round.get(&round).map_or(true, |h| pr > *h) {
                let round_change = rc_for_check.unwrap();
                let prepares = prepare_messages.unwrap_or_default();
                if has_matching_round_change_and_prepares(&round_change, &prepares, quorum_size).is_ok() {
                    self.highest_prepared_round.insert(round, pr);
                    match prepared_block {
                        Some(b) => {
                            self.highest_prepared_block.insert(round, b);
                        }
                        None => {
                            self.highest_prepared_block.remove(&round);
                        }
                    }
                    self.prepare_messages.insert(round, prepares);
                }
            }
        }

        Ok(())
    }

    /// Go `higherRoundMessages`: the number of validators we received a ROUND-CHANGE message
    /// from for any round greater than `round`.
    pub fn higher_round_messages(&self, round: u64) -> usize {
        let mut addresses: HashSet<Address> = HashSet::new();
        for (k, rms) in &self.round_changes {
            if *k > round {
                addresses.extend(rms.addresses().copied());
            }
        }
        addresses.len()
    }

    /// Go `getRCMessagesForGivenRound`: the number of ROUND-CHANGE messages received for
    /// `round`.
    pub fn get_rc_messages_for_given_round(&self, round: u64) -> usize {
        self.round_changes.get(&round).map_or(0, |rms| rms.size())
    }

    /// Go `getMinRoundChange`: the minimum round greater than `round` (or `round` itself).
    /// Go sorts the keys as `int`, so a key of 2^63 or more is a negative round that sorts
    /// first; that is reproduced.
    pub fn get_min_round_change(&self, round: &U256) -> BigRound {
        let r = low64(round);
        let mut keys: Vec<i64> = self.round_changes.keys().filter(|k| **k > r).map(|k| *k as i64).collect();
        keys.sort_unstable();
        match keys.first() {
            None => BigRound::new(*round),
            Some(k) => BigRound::from_i64(*k),
        }
    }

    /// Go `ClearLowerThan`: deletes the rounds below `round` and the rounds without messages.
    pub fn clear_lower_than(&mut self, round: u64) {
        let doomed: Vec<u64> =
            self.round_changes.iter().filter(|(k, rms)| rms.size() == 0 || **k < round).map(|(k, _)| *k).collect();
        for k in doomed {
            self.round_changes.remove(&k);
            self.highest_prepared_round.remove(&k);
            self.highest_prepared_block.remove(&k);
            self.prepare_messages.remove(&k);
        }
    }

    /// Go `MaxRound`: the max round whose number of messages is at least `num` (Go builds
    /// the round with `big.NewInt(int64(k))`).
    pub fn max_round(&self, num: i64) -> Option<BigRound> {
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
        max_round.map(BigRound::from_i64)
    }

    pub fn round_changes(&self, round: u64) -> Option<&QbftMsgSet> {
        self.round_changes.get(&round)
    }

    pub fn prepare_messages(&self, round: u64) -> Option<&Vec<Prepare>> {
        self.prepare_messages.get(&round)
    }

    pub fn highest_prepared_round(&self, round: u64) -> Option<U256> {
        self.highest_prepared_round.get(&round).copied()
    }

    pub fn highest_prepared_block(&self, round: u64) -> Option<&Proposal> {
        self.highest_prepared_block.get(&round)
    }

    pub fn rounds(&self) -> Vec<u64> {
        let mut r: Vec<u64> = self.round_changes.keys().copied().collect();
        r.sort_unstable();
        r
    }
}
