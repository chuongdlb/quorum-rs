//! Port of `qbft/core/roundstate.go`: the consensus state of the current round.
//!
//! Go's `roundState.mu` is not needed: the round state lives inside the core state, which is
//! only reached through `currentMutex` (see [`super::core`]).

use std::sync::Arc;

use quorum_common::{Hash, U256};

use super::qbft_msg_set::QbftMsgSet;
use super::types::{Request, Subject};
use crate::qbft_types::Preprepare;
use crate::types::{Proposal, View};
use crate::validator::ValidatorSet;

/// Go `hasBadProposal func(hash common.Hash) bool`.
pub type HasBadProposalFn = Arc<dyn Fn(&Hash) -> bool + Send + Sync>;

/// Go `roundState`.
pub struct RoundState {
    pub(crate) round: U256,
    pub(crate) sequence: U256,
    /// Go `Preprepare` (nil -> `None`).
    pub(crate) preprepare: Option<Preprepare>,

    /// Go `QBFTPrepares`.
    pub(crate) qbft_prepares: QbftMsgSet,
    /// Go `QBFTCommits`.
    pub(crate) qbft_commits: QbftMsgSet,

    pub(crate) pending_request: Option<Request>,
    pub(crate) prepared_round: Option<U256>,
    pub(crate) prepared_block: Option<Proposal>,

    /// Kept as in Go (the QBFT core never calls it).
    pub(crate) has_bad_proposal: Option<HasBadProposalFn>,

    /// Keeps track of the round of the PRE-PREPARE sent (Go `preprepareSent`).
    pub(crate) preprepare_sent: U256,
}

impl RoundState {
    /// Go `newRoundState`.
    pub fn new(
        view: &View,
        validator_set: &ValidatorSet,
        preprepare: Option<Preprepare>,
        prepared_round: Option<U256>,
        prepared_block: Option<Proposal>,
        pending_request: Option<Request>,
        has_bad_proposal: Option<HasBadProposalFn>,
    ) -> RoundState {
        RoundState {
            round: view.round,
            sequence: view.sequence,
            preprepare,
            qbft_prepares: QbftMsgSet::new(validator_set.clone()),
            qbft_commits: QbftMsgSet::new(validator_set.clone()),
            pending_request,
            prepared_round,
            prepared_block,
            has_bad_proposal,
            preprepare_sent: U256::ZERO,
        }
    }

    /// Go `Subject`: nil until a PRE-PREPARE is set.
    pub fn subject(&self) -> Option<Subject> {
        let p = self.preprepare.as_ref()?;
        Some(Subject { view: View { round: self.round, sequence: self.sequence }, digest: p.proposal.hash() })
    }

    /// Go `SetPreprepare`.
    pub fn set_preprepare(&mut self, preprepare: Preprepare) {
        self.preprepare = Some(preprepare);
    }

    /// Go `Proposal`.
    pub fn proposal(&self) -> Option<&Proposal> {
        self.preprepare.as_ref().map(|p| &p.proposal)
    }

    /// Go `SetRound`.
    pub fn set_round(&mut self, r: U256) {
        self.round = r;
    }

    /// Go `Round`.
    pub fn round(&self) -> U256 {
        self.round
    }

    /// Go `SetSequence`.
    pub fn set_sequence(&mut self, seq: U256) {
        self.sequence = seq;
    }

    /// Go `Sequence`.
    pub fn sequence(&self) -> U256 {
        self.sequence
    }

    pub fn pending_request(&self) -> Option<&Request> {
        self.pending_request.as_ref()
    }

    pub fn prepared_round(&self) -> Option<U256> {
        self.prepared_round
    }

    pub fn prepared_block(&self) -> Option<&Proposal> {
        self.prepared_block.as_ref()
    }

    pub fn preprepare_sent(&self) -> U256 {
        self.preprepare_sent
    }

    pub fn qbft_prepares(&self) -> &QbftMsgSet {
        &self.qbft_prepares
    }

    pub fn qbft_commits(&self) -> &QbftMsgSet {
        &self.qbft_commits
    }
}
