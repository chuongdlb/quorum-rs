//! Port of `qbft/core/final_committed.go`.

use quorum_common::U256;
use quorum_consensus::Error;

use super::core::{BigRound, Core, CoreState};

impl Core {
    /// Go `handleFinalCommitted`: our block got committed; stops the timers (so that round
    /// changes do not happen) and starts the next sequence.
    pub(crate) fn handle_final_committed(&self, st: &mut CoreState) -> Result<(), Error> {
        log::info!("QBFT: handle final committed {}", self.current_logger(st, true, None));

        // Stopping the timer, so that round changes do not happen
        self.stop_timer(st);
        self.start_new_round(st, &BigRound::new(U256::ZERO));

        Ok(())
    }
}
