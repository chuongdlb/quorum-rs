//! Port of `ibft/core/roundstate.go`.
//!
//! Go guards the fields with `mu` (an `RWMutex`). A round state is owned by the core state
//! (behind the core's state mutex) and mutated through `&mut`, which gives the same exclusion.
//! Go's `IsHashLocked` takes the read lock and then calls `GetLockedHash`, which takes it again;
//! here it simply reads the field.

use std::sync::Arc;

use quorum_common::{empty_hash, Hash, U256};
use quorum_rlp::{encode_list, Encodable, ListDecoder};

use super::message_set::MessageSet;
use crate::types::{Preprepare, Proposal, Request, Subject, View};
use crate::validator::ValidatorSet;
use crate::Typed;

/// Go `func(hash common.Hash) bool` (the backend's `HasBadProposal`).
pub type HasBadProposalFn = Arc<dyn Fn(&Hash) -> bool + Send + Sync>;

/// Go `roundState`: the consensus state of one round.
pub struct RoundState {
    pub(crate) round: U256,
    pub(crate) sequence: U256,
    /// Go `Preprepare` (nil = `None`).
    pub(crate) preprepare: Option<Preprepare>,
    /// Go `Prepares`.
    pub(crate) prepares: MessageSet,
    /// Go `Commits`.
    pub(crate) commits: MessageSet,
    pub(crate) locked_hash: Hash,
    pub(crate) pending_request: Option<Request>,
    /// Go `hasBadProposal` (a nil func is `None`; calling it panics like Go).
    pub(crate) has_bad_proposal: Option<HasBadProposalFn>,
}

/// Go `newRoundState`: creates a new roundState instance with the given view and
/// validatorSet. lockedHash and preprepare are for round change when lock exists, we need to
/// keep a reference of preprepare in order to propose locked proposal when there is a lock and
/// itself is the proposer.
pub fn new_round_state(
    view: &View,
    validator_set: &ValidatorSet,
    locked_hash: Hash,
    preprepare: Option<Preprepare>,
    pending_request: Option<Request>,
    has_bad_proposal: Option<HasBadProposalFn>,
) -> RoundState {
    RoundState {
        round: view.round,
        sequence: view.sequence,
        preprepare,
        prepares: MessageSet::new(validator_set.clone()),
        commits: MessageSet::new(validator_set.clone()),
        locked_hash,
        pending_request,
        has_bad_proposal,
    }
}

impl RoundState {
    /// Go `GetPrepareOrCommitSize`: the number of distinct validators that sent a PREPARE or a
    /// COMMIT.
    pub fn get_prepare_or_commit_size(&self) -> usize {
        let mut result = self.prepares.size() + self.commits.size();
        // find duplicate one
        for m in self.prepares.values() {
            if self.commits.get(&m.address).is_some() {
                result -= 1;
            }
        }
        result
    }

    /// Go `Subject`: `None` (Go nil) without a PRE-PREPARE.
    pub fn subject(&self) -> Option<Subject> {
        let pp = self.preprepare.as_ref()?;
        Some(Subject { view: View { round: self.round, sequence: self.sequence }, digest: pp.proposal.hash() })
    }

    /// Go `SetPreprepare`.
    pub fn set_preprepare(&mut self, preprepare: Preprepare) {
        self.preprepare = Some(preprepare);
    }

    /// Go `Proposal`.
    pub fn proposal(&self) -> Option<Proposal> {
        self.preprepare.as_ref().map(|p| p.proposal.clone())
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

    /// Go `LockHash`: locks the hash of the current PRE-PREPARE proposal (no-op without one).
    pub fn lock_hash(&mut self) {
        if let Some(pp) = &self.preprepare {
            self.locked_hash = pp.proposal.hash();
        }
    }

    /// Go `UnlockHash`.
    pub fn unlock_hash(&mut self) {
        self.locked_hash = Hash::ZERO;
    }

    /// Go `IsHashLocked`: a non-empty locked hash that is not a known bad proposal.
    pub fn is_hash_locked(&self) -> bool {
        if empty_hash(&self.locked_hash) {
            return false;
        }
        let f = self.has_bad_proposal.as_ref().expect("invalid memory address or nil pointer dereference: nil hasBadProposal");
        !f(&self.locked_hash)
    }

    /// Go `GetLockedHash`.
    pub fn get_locked_hash(&self) -> Hash {
        self.locked_hash
    }

    /// Go `DecodeRLP`. Go decodes into a struct whose `lockedHash` and `pendingRequest` fields
    /// are unexported, so the RLP decoder sees only `[Round, Sequence, Preprepare, Prepares,
    /// Commits]`: `Preprepare` is a non-nil-able pointer (an empty list fails to decode), the
    /// message sets have no exported fields (they must be empty lists) and a list with more
    /// elements (such as every `EncodeRLP` output, which has seven) is rejected as "input list
    /// has too many elements". On success the locked hash and pending request are cleared and
    /// the message sets are Go's zero `messageSet`.
    pub fn decode_rlp(&mut self, buf: &mut &[u8]) -> quorum_rlp::Result<()> {
        const NAME: &str = "struct { Round *big.Int; Sequence *big.Int; Preprepare *istanbul.Preprepare; Prepares *core.messageSet; Commits *core.messageSet; lockedHash common.Hash; pendingRequest *istanbul.Request }";
        let mut l = ListDecoder::new(buf).typed(NAME)?;
        let round: U256 = l.next().typed(NAME)?;
        let sequence: U256 = l.next().typed(NAME)?;
        let preprepare: Preprepare = l.next().typed(NAME)?;
        let _prepares: NoExportedFields = l.next().typed(NAME)?;
        let _commits: NoExportedFields = l.next().typed(NAME)?;
        l.finish().map_err(|e| e.wrap_for(|| NAME.to_string()))?;
        self.round = round;
        self.sequence = sequence;
        self.preprepare = Some(preprepare);
        self.prepares = MessageSet::decoded();
        self.commits = MessageSet::decoded();
        self.locked_hash = Hash::ZERO;
        self.pending_request = None;
        Ok(())
    }
}

/// A Go struct without exported fields (`messageSet`): RLP-decodes from an empty list only.
struct NoExportedFields;

impl quorum_rlp::Decodable for NoExportedFields {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let l = ListDecoder::new(buf).typed("core.messageSet")?;
        l.finish()?;
        Ok(NoExportedFields)
    }
}

/// RLP of a nil pointer to a struct in Go: the empty list.
const NIL_STRUCT: u8 = 0xc0;

impl Encodable for RoundState {
    /// Go `EncodeRLP`: `[round, sequence, Preprepare, Prepares, Commits, lockedHash,
    /// pendingRequest]`. A nil `Preprepare`/`pendingRequest` is the empty list; a `messageSet`
    /// has no exported fields and is always the empty list; a `Request` is the list of its one
    /// field, the proposal block.
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.round.rlp_append(o);
            self.sequence.rlp_append(o);
            match &self.preprepare {
                Some(pp) => pp.rlp_append(o),
                None => o.push(NIL_STRUCT),
            }
            o.push(NIL_STRUCT); // Prepares
            o.push(NIL_STRUCT); // Commits
            self.locked_hash.rlp_append(o);
            match &self.pending_request {
                Some(r) => encode_list(o, |o| r.proposal.rlp_append(o)),
                None => o.push(NIL_STRUCT),
            }
        });
    }
}
