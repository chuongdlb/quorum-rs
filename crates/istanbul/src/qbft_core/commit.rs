//! Port of `qbft/core/commit.go`: broadcasting and handling COMMIT messages, and committing.

use quorum_consensus::Error;
use quorum_types::ISTANBUL_EXTRA_SEAL;

use super::core::{low64, prepare_committed_seal, Core, CoreState};
use super::errors::*;
use super::handler::hex_bytes;
use super::types::STATE_COMMITTED;
use crate::qbft_types::{Commit, Msg, QbftMessage};

impl Core {
    /// Go `broadcastCommit`: called on a quorum of PREPAREs; creates the commit seal and
    /// broadcasts the COMMIT message for the current proposal.
    pub(crate) fn broadcast_commit(&self, st: &mut CoreState) {
        let logger = self.current_logger(st, true, None);

        let sub = st.cur().subject().expect("QBFT: nil subject");

        let header = st.cur().proposal().expect("QBFT: nil proposal").header();
        // Create Commit Seal (Go: uint32(round.Uint64()))
        let round = low64(&self.current_view(st).round) as u32;
        let commit_seal = match self.backend.sign_without_hashing(&prepare_committed_seal(&header, round)) {
            Ok(s) => s,
            Err(err) => {
                log::error!("QBFT: failed to create COMMIT seal {} sub={} err={}", logger, sub, err);
                return;
            }
        };

        let mut commit = Commit::new(sub.view.sequence, sub.view.round, sub.digest, commit_seal);
        commit.set_source(self.address);

        // Sign Message
        let encoded_payload = commit.encode_payload_for_signing();
        let signature = match self.backend.sign(&encoded_payload) {
            Ok(s) => s,
            Err(err) => {
                log::error!("QBFT: failed to sign COMMIT message {} err={}", logger.with_msg(&commit), err);
                return;
            }
        };
        commit.set_signature(signature);

        // RLP-encode message
        let payload = quorum_rlp::encode(&commit);

        let logger = logger.with_msg(&commit);
        log::info!("QBFT: broadcast COMMIT message {} payload={}", logger, hex_bytes(&payload));

        // Broadcast RLP-encoded message
        if let Err(err) = self.backend.broadcast(&self.val_set(), commit.code(), &payload) {
            log::error!("QBFT: failed to broadcast COMMIT message {} err={}", logger, err);
        }
    }

    /// Go `handleCommitMsg`: checks that the COMMIT's digest is the current proposal's,
    /// accumulates COMMITs and commits on a quorum.
    pub(crate) fn handle_commit_msg(&self, st: &mut CoreState, commit: Commit) -> Result<(), Error> {
        let logger = self.current_logger(st, true, Some(&commit));

        log::info!(
            "QBFT: handle COMMIT message {} commits.count={} quorum={}",
            logger,
            st.cur().qbft_commits.size(),
            self.quorum_size(st)
        );

        // Check digest
        let proposal_hash = st.cur().proposal().expect("QBFT: nil proposal").hash();
        if commit.digest != proposal_hash {
            log::error!("QBFT: invalid COMMIT message digest {} digest={} proposal={}", logger, commit.digest, proposal_hash);
            return Err(ERR_INVALID_MESSAGE());
        }

        // Add to received msgs
        if let Err(err) = st.cur_mut().qbft_commits.add(Msg::Commit(commit)) {
            log::error!("QBFT: failed to save COMMIT message address={} err={}", self.address, err);
            return Err(err);
        }

        let quorum = self.quorum_size(st);
        let count = st.cur().qbft_commits.size();

        // If we reached thresho
        if (count as i64) >= quorum {
            log::info!("QBFT: received quorum of COMMIT messages {} commits.count={} quorum={}", logger, count, quorum);
            self.commit_qbft(st);
        } else {
            log::debug!("QBFT: accepted new COMMIT messages {} commits.count={} quorum={}", logger, count, quorum);
        }

        Ok(())
    }

    /// Go `commitQBFT`: called once a quorum of COMMITs is reached; collects the committed
    /// seals (each exactly `IstanbulExtraSeal` bytes: truncated or zero-padded) and commits
    /// the proposal; a failed commit broadcasts a ROUND-CHANGE for the next round.
    pub(crate) fn commit_qbft(&self, st: &mut CoreState) {
        self.set_state(st, STATE_COMMITTED);

        let proposal = st.cur().proposal().cloned();
        if let Some(proposal) = proposal {
            // Compute committed seals
            let committed_seals: Vec<Vec<u8>> = st
                .cur()
                .qbft_commits
                .values()
                .into_iter()
                .map(|msg| {
                    let mut seal = vec![0u8; ISTANBUL_EXTRA_SEAL];
                    if let Msg::Commit(c) = msg {
                        let n = c.commit_seal.len().min(ISTANBUL_EXTRA_SEAL);
                        seal[..n].copy_from_slice(&c.commit_seal[..n]);
                    }
                    seal
                })
                .collect();

            // Commit proposal to database
            let round = self.current_view(st).round;
            if let Err(err) = self.backend.commit(&proposal, &committed_seals, &round) {
                log::error!("QBFT: error committing proposal {} err={}", self.current_logger(st, true, None), err);
                self.broadcast_next_round_change(st);
            }
        }
    }
}
