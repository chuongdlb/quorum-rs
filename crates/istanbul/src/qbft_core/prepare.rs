//! Port of `qbft/core/prepare.go`: broadcasting and handling PREPARE messages.

use quorum_consensus::Error;

use super::core::{Core, CoreState};
use super::errors::*;
use super::handler::hex_bytes;
use super::types::STATE_PREPARED;
use crate::qbft_types::{Msg, Prepare, QbftMessage};

impl Core {
    /// Go `broadcastPrepare`: called after receiving the PRE-PREPARE from the proposer;
    /// creates and broadcasts the PREPARE message for the current proposal.
    pub(crate) fn broadcast_prepare(&self, st: &mut CoreState) {
        let logger = self.current_logger(st, true, None);

        // Create PREPARE message from the current proposal
        let sub = st.cur().subject().expect("QBFT: nil subject");
        let mut prepare = Prepare::new(sub.view.sequence, sub.view.round, sub.digest);
        prepare.set_source(self.address);

        // Sign Message
        let encoded_payload = prepare.encode_payload_for_signing();
        let signature = match self.backend.sign(&encoded_payload) {
            Ok(s) => s,
            Err(err) => {
                log::error!("QBFT: failed to sign PREPARE message {} err={}", logger.with_msg(&prepare), err);
                return;
            }
        };
        prepare.set_signature(signature);

        // RLP-encode message
        let payload = quorum_rlp::encode(&prepare);

        let logger = logger.with_msg(&prepare);
        log::info!("QBFT: broadcast PREPARE message {} payload={}", logger, hex_bytes(&payload));

        // Broadcast RLP-encoded message
        if let Err(err) = self.backend.broadcast(&self.val_set(), prepare.code(), &payload) {
            log::error!("QBFT: failed to broadcast PREPARE message {} err={}", logger, err);
        }
    }

    /// Go `handlePrepare`: checks that the PREPARE's digest is the current proposal's,
    /// accumulates PREPAREs and, on a quorum, moves to "Prepared" and broadcasts a COMMIT.
    pub(crate) fn handle_prepare(&self, st: &mut CoreState, prepare: Prepare) -> Result<(), Error> {
        let logger = self.current_logger(st, true, Some(&prepare));

        log::info!(
            "QBFT: handle PREPARE message {} prepares.count={} quorum={}",
            logger,
            st.cur().qbft_prepares.size(),
            self.quorum_size(st)
        );

        // Check digest
        let proposal_hash = st.cur().proposal().expect("QBFT: nil proposal").hash();
        if prepare.digest != proposal_hash {
            log::error!("QBFT: invalid PREPARE message digest {}", logger);
            return Err(ERR_INVALID_MESSAGE());
        }

        // Save PREPARE messages
        let digest = prepare.digest;
        if let Err(err) = st.cur_mut().qbft_prepares.add(Msg::Prepare(prepare)) {
            log::error!("QBFT: failed to save PREPARE message {} err={}", logger, err);
            return Err(err);
        }

        let quorum = self.quorum_size(st);
        let count = st.cur().qbft_prepares.size();

        // Change to "Prepared" state if we've received quorum of PREPARE messages
        // and we are in earlier state than "Prepared"
        if (count as i64) >= quorum && st.state.cmp(STATE_PREPARED) < 0 {
            log::info!("QBFT: received quorum of PREPARE messages {} prepares.count={} quorum={}", logger, count, quorum);

            // Accumulates PREPARE messages
            let round = self.current_view(st).round;
            let cur = st.cur_mut();
            cur.prepared_round = Some(round);
            let prepared: Vec<Prepare> = cur
                .qbft_prepares
                .values()
                .into_iter()
                .filter_map(|m| match m {
                    Msg::Prepare(p) => Some(Prepare::new_with_sig_and_source(
                        p.sequence,
                        p.round,
                        p.digest,
                        p.signature().to_vec(),
                        p.source(),
                    )),
                    _ => None,
                })
                .collect();

            if let Some(p) = cur.proposal() {
                if p.hash() == digest {
                    log::debug!("QBFT: PREPARE message matches proposal {} proposal={} prepare={}", logger, p.hash(), digest);
                    cur.prepared_block = Some(p.clone());
                }
            }
            st.qbft_prepared_prepares = Some(prepared);

            self.set_state(st, STATE_PREPARED);
            self.broadcast_commit(st);
        } else {
            log::debug!("QBFT: accepted PREPARE messages {} prepares.count={} quorum={}", logger, count, quorum);
        }

        Ok(())
    }
}
