//! Port of `qbft/core/justification.go`: the QBFT justification predicates.
//!
//! Every failure is a fresh `errors.New` in Go (no caller compares them), so they are fresh
//! [`Error::msg`] values with the Go texts. `quorum_size` is Go's signed `int`.

use quorum_common::{empty_hash, U256};
use quorum_consensus::Error;

use crate::qbft_types::{Prepare, RoundChange, SignedRoundChangePayload};
use crate::types::Proposal;

/// Go `isJustified`: whether `proposal` is justified by the ROUND-CHANGE messages
/// `round_change_messages` and the PREPARE messages `prepare_messages`. For this we must either
/// have:
///   - a quorum of ROUND-CHANGE messages with preparedRound and preparedBlockDigest equal to
///     nil; or
///   - a ROUND-CHANGE message (1) whose preparedRound is not nil and is equal or higher than
///     the preparedRound of `quorum_size` ROUND-CHANGE messages and (2) whose preparedRound and
///     preparedBlockDigest match the round and block of `quorum_size` PREPARE messages.
pub fn is_justified(
    proposal: &Proposal,
    round_change_messages: &[SignedRoundChangePayload],
    prepare_messages: &[Prepare],
    quorum_size: i64,
) -> Result<(), Error> {
    // Check the size of the set of ROUND-CHANGE messages
    if (round_change_messages.len() as i64) < quorum_size {
        return Err(Error::msg("number of roundchange messages is less than required quorum of messages"));
    }

    // Check the size of the set of PREPARE messages
    if !prepare_messages.is_empty() && (prepare_messages.len() as i64) < quorum_size {
        return Err(Error::msg("number of prepared messages is less than required quorum of messages"));
    }

    // If there are PREPARE messages, they all need to have the same round and match `proposal`
    let mut prepared_round: Option<U256> = None;
    if !prepare_messages.is_empty() {
        let pr = prepare_messages[0].round;
        prepared_round = Some(pr);
        let hash = proposal.hash();
        for spp in prepare_messages {
            if pr != spp.round || hash != spp.digest {
                return Err(Error::msg("prepared messages do not have same round or do not match proposal"));
            }
        }
    }

    match prepared_round {
        None => has_quorum_of_round_change_messages_for_nil(round_change_messages, quorum_size),
        Some(pr) => {
            has_quorum_of_round_change_messages_for_prepared_round_and_block(round_change_messages, &pr, proposal, quorum_size)
        }
    }
}

/// Go `hasQuorumOfRoundChangeMessagesForNil`: whether `quorum_size` of the ROUND-CHANGE
/// messages have a nil (or zero) prepared round and an empty prepared digest.
pub fn has_quorum_of_round_change_messages_for_nil(
    round_change_messages: &[SignedRoundChangePayload],
    quorum_size: i64,
) -> Result<(), Error> {
    let mut nil_count: i64 = 0;
    for m in round_change_messages {
        log::trace!("QBFT: hasQuorumOfRoundChangeMessagesForNil rc={}", m);
        if m.prepared_round.map_or(true, |r| r == U256::ZERO) && empty_hash(&m.prepared_digest) {
            nil_count += 1;
            if nil_count == quorum_size {
                return Ok(());
            }
        }
    }
    Err(Error::msg("quorum of roundchange messages with nil prepared round not found"))
}

/// Go `hasQuorumOfRoundChangeMessagesForPreparedRoundAndBlock`: whether some ROUND-CHANGE
/// message has `prepared_round` and the digest of `prepared_block`, and `quorum_size` messages
/// have a prepared round that is nil or at most `prepared_round`.
pub fn has_quorum_of_round_change_messages_for_prepared_round_and_block(
    round_change_messages: &[SignedRoundChangePayload],
    prepared_round: &U256,
    prepared_block: &Proposal,
    quorum_size: i64,
) -> Result<(), Error> {
    let mut lower_or_equal_round_count: i64 = 0;
    let mut has_matching_message = false;
    for m in round_change_messages {
        log::trace!("QBFT: hasQuorumOfRoundChangeMessagesForPreparedRoundAndBlock rc={}", m);
        if m.prepared_round.map_or(true, |r| r <= *prepared_round) {
            lower_or_equal_round_count += 1;
            if m.prepared_round == Some(*prepared_round) && m.prepared_digest == prepared_block.hash() {
                has_matching_message = true;
            }
            if lower_or_equal_round_count >= quorum_size && has_matching_message {
                return Ok(());
            }
        }
    }
    Err(Error::msg("quorum of roundchange messages with prepared round and proposal not found"))
}

/// Go `hasMatchingRoundChangeAndPrepares`: whether at least `quorum_size` PREPARE messages
/// match the prepared round and digest of the ROUND-CHANGE message. (Go only calls it for a
/// round change with a prepared round; a `None` prepared round matches no PREPARE here, where
/// Go would dereference nil.)
pub fn has_matching_round_change_and_prepares(
    round_change: &RoundChange,
    prepare_messages: &[Prepare],
    quorum_size: i64,
) -> Result<(), Error> {
    if (prepare_messages.len() as i64) < quorum_size {
        return Err(Error::msg("number of prepare messages is less than quorum of messages"));
    }

    for spp in prepare_messages {
        if spp.digest != round_change.prepared_digest {
            return Err(Error::msg("prepared message digest does not match roundchange prepared digest"));
        }
        if Some(spp.round) != round_change.prepared_round {
            return Err(Error::msg("round number in prepared message does not match prepared round in roundchange"));
        }
    }
    Ok(())
}
