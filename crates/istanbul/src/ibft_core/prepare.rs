//! Port of `ibft/core/prepare.go`.

use quorum_consensus::Error;

use super::commit::encode_subject;
use super::core::{Core, CoreState};
use crate::errors::{ERR_FAILED_DECODE_PREPARE, ERR_INCONSISTENT_SUBJECT};
use crate::ibft_types::{Message, MSG_PREPARE, STATE_PREPARED};
use crate::types::Subject;
use crate::validator::Validator;

impl Core {
    /// Go `sendPrepare`.
    pub(crate) fn send_prepare(&self, s: &CoreState) {
        let sub = s.cur().subject();
        let encoded_subject = encode_subject(sub.as_ref());
        self.broadcast(s, Message { code: MSG_PREPARE, msg: encoded_subject, ..Default::default() });
    }

    /// Go `handlePrepare`.
    pub(crate) fn handle_prepare(&self, s: &mut CoreState, msg: &Message, src: &Validator) -> Result<(), Error> {
        // Decode PREPARE message
        let prepare: Subject = msg.decode().map_err(|_| ERR_FAILED_DECODE_PREPARE())?;

        self.check_message(s, MSG_PREPARE, Some(&prepare.view))?;

        // If it is locked, it can only process on the locked block.
        // Passing verifyPrepare and checkMessage implies it is processing on the locked block since it was verified in the Preprepared state.
        self.verify_prepare(s, &prepare, src)?;

        let _ = self.accept_prepare(s, msg, src);

        // Change to Prepared state if we've received enough PREPARE messages or it is locked
        // and we are in earlier state before Prepared state.
        let cur = s.cur();
        if ((cur.is_hash_locked() && prepare.digest == cur.get_locked_hash())
            || cur.get_prepare_or_commit_size() as i64 >= self.quorum_size(s))
            && s.state.cmp_state(STATE_PREPARED).is_lt()
        {
            s.cur_mut().lock_hash();
            self.set_state(s, STATE_PREPARED);
            self.send_commit(s);
        }

        Ok(())
    }

    /// Go `verifyPrepare`: verifies if the received PREPARE message is equivalent to our
    /// subject.
    pub(crate) fn verify_prepare(&self, s: &CoreState, prepare: &Subject, src: &Validator) -> Result<(), Error> {
        let sub = s.cur().subject();
        if sub.as_ref() != Some(prepare) {
            log::warn!(
                "Inconsistent subjects between PREPARE and proposal from={} state={} expected={} got={}",
                src,
                s.state,
                sub.map(|s| s.to_string()).unwrap_or_else(|| "<nil>".into()),
                prepare
            );
            return Err(ERR_INCONSISTENT_SUBJECT());
        }
        Ok(())
    }

    /// Go `acceptPrepare`.
    pub(crate) fn accept_prepare(&self, s: &mut CoreState, msg: &Message, src: &Validator) -> Result<(), Error> {
        // Add the PREPARE message to current round state
        if let Err(err) = s.cur_mut().prepares.add(msg.clone()) {
            log::error!("Failed to add PREPARE message to round state from={} state={} msg={} err={}", src, s.state, msg, err);
            return Err(err);
        }
        Ok(())
    }
}
