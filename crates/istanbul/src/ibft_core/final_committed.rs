//! Port of `ibft/core/final_committed.go`.

use quorum_common::U256;
use quorum_consensus::Error;

use super::core::{Core, CoreState};

impl Core {
    /// Go `handleFinalCommitted`.
    pub(crate) fn handle_final_committed(&self, s: &mut CoreState) -> Result<(), Error> {
        log::trace!("Received a final committed proposal state={}", s.state);

        // startNewRound() needs to be called asynchronously when the transition to qbft happens
        // This is required so that the stop() on core can successfully unsubscribe from events
        let next_seq = s.current_view().sequence.wrapping_add(U256::from(1u64));
        if self.backend.is_qbft_consensus_at(&next_seq) {
            // Go: go c.startNewRound(common.Big0)
            if let Some(core) = self.me.upgrade() {
                let spawned = std::thread::Builder::new()
                    .name("ibft-start-new-round".into())
                    .spawn(move || core.with_state(|s| core.start_new_round(s, &U256::ZERO)));
                if let Err(e) = spawned {
                    log::error!("Failed to start new round thread err={e}");
                }
            }
        } else {
            self.start_new_round(s, &U256::ZERO);
        }
        Ok(())
    }
}
