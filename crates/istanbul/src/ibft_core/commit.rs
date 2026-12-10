//! Port of `ibft/core/commit.go`.

use quorum_common::Hash;
use quorum_consensus::Error;

use super::core::{Core, CoreState};
use crate::errors::{ERR_FAILED_DECODE_COMMIT, ERR_INCONSISTENT_SUBJECT};
use crate::ibft_types::{encode, Message, MSG_COMMIT, STATE_COMMITTED};
use crate::types::{Subject, View};
use crate::validator::Validator;

/// Go `ibfttypes.Encode(sub)` of a `*istanbul.Subject` that may be nil (a nil pointer to a
/// struct encodes as the empty list).
pub(crate) fn encode_subject(sub: Option<&Subject>) -> Vec<u8> {
    match sub {
        Some(sub) => encode(sub),
        None => vec![0xc0],
    }
}

impl Core {
    /// Go `sendCommit`.
    pub(crate) fn send_commit(&self, s: &CoreState) {
        let sub = s.cur().subject();
        self.broadcast_commit(s, sub.as_ref());
    }

    /// Go `sendCommitForOldBlock`.
    pub(crate) fn send_commit_for_old_block(&self, s: &CoreState, view: &View, digest: Hash) {
        let sub = Subject { view: view.clone(), digest };
        self.broadcast_commit(s, Some(&sub));
    }

    /// Go `broadcastCommit`.
    pub(crate) fn broadcast_commit(&self, s: &CoreState, sub: Option<&Subject>) {
        let encoded_subject = encode_subject(sub);
        self.broadcast(s, Message { code: MSG_COMMIT, msg: encoded_subject, ..Default::default() });
    }

    /// Go `handleCommit`.
    pub(crate) fn handle_commit(&self, s: &mut CoreState, msg: &Message, src: &Validator) -> Result<(), Error> {
        // Decode COMMIT message
        let commit: Subject = msg.decode().map_err(|_| ERR_FAILED_DECODE_COMMIT())?;

        self.check_message(s, MSG_COMMIT, Some(&commit.view))?;

        self.verify_commit(s, &commit, src)?;

        let _ = self.accept_commit(s, msg, src);

        // Commit the proposal once we have enough COMMIT messages and we are not in the Committed state.
        //
        // If we already have a proposal, we may have chance to speed up the consensus process
        // by committing the proposal without PREPARE messages.
        if s.cur().commits.size() as i64 >= self.quorum_size(s) && s.state.cmp_state(STATE_COMMITTED).is_lt() {
            // Still need to call LockHash here since state can skip Prepared state and jump directly to the Committed state.
            s.cur_mut().lock_hash();
            self.commit(s);
        }

        Ok(())
    }

    /// Go `verifyCommit`: verifies if the received COMMIT message is equivalent to our subject.
    pub(crate) fn verify_commit(&self, s: &CoreState, commit: &Subject, src: &Validator) -> Result<(), Error> {
        let sub = s.cur().subject();
        if sub.as_ref() != Some(commit) {
            log::warn!(
                "Inconsistent subjects between commit and proposal from={} state={} expected={} got={}",
                src,
                s.state,
                sub.map(|s| s.to_string()).unwrap_or_else(|| "<nil>".into()),
                commit
            );
            return Err(ERR_INCONSISTENT_SUBJECT());
        }
        Ok(())
    }

    /// Go `acceptCommit`.
    pub(crate) fn accept_commit(&self, s: &mut CoreState, msg: &Message, src: &Validator) -> Result<(), Error> {
        // Add the COMMIT message to current round state
        if let Err(err) = s.cur_mut().commits.add(msg.clone()) {
            log::error!("Failed to record commit message from={} state={} msg={} err={}", src, s.state, msg, err);
            return Err(err);
        }
        Ok(())
    }
}
