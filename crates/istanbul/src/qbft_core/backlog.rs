//! Port of `qbft/core/backlog.go`: message/state checks and the backlog of future messages.

use quorum_consensus::Error;

use super::core::{low64, Core, CoreState};
use super::errors::*;
use super::events::BacklogEvent;
use super::types::{STATE_ACCEPT_REQUEST, STATE_COMMITTED, STATE_PREPARED, STATE_PREPREPARED};
use crate::prque::Prque;
use crate::qbft_types::{Msg, QbftMessage, COMMIT_CODE, PREPARE_CODE, PREPREPARE_CODE, ROUND_CHANGE_CODE};
use crate::types::View;

/// Go `msgPriority`: the processing priority to speed up consensus, msgPreprepare >
/// msgCommit > msgPrepare (other codes are absent from the map and read as 0).
pub(crate) fn msg_priority(code: u64) -> u64 {
    match code {
        PREPREPARE_CODE => 1,
        COMMIT_CODE => 2,
        PREPARE_CODE => 3,
        _ => 0,
    }
}

impl Core {
    /// Go `checkMessage`: checks that a message matches our current QBFT state, i.e. it has
    /// the expected round and sequence and its type is expected in our current state.
    ///
    /// Returns `errInvalidMessage` if the message is invalid, `errFutureMessage` if the
    /// message view is larger than the current view, `errOldMessage` if it is smaller. (Go's
    /// nil-view check has no input here: a `View` always has a round and a sequence.)
    pub(crate) fn check_message(&self, st: &CoreState, msg_code: u64, view: &View) -> Result<(), Error> {
        let cv = self.current_view(st);

        if msg_code == ROUND_CHANGE_CODE {
            // if ROUND-CHANGE message
            // check that
            // - sequence matches our current sequence
            // - round is in the future
            if view.sequence > cv.sequence {
                return Err(ERR_FUTURE_MESSAGE());
            } else if view.cmp(&cv) == std::cmp::Ordering::Less {
                return Err(ERR_OLD_MESSAGE());
            }
            return Ok(());
        }

        // If not ROUND-CHANGE
        // check that round and sequence equals our current round and sequence
        if view.cmp(&cv) == std::cmp::Ordering::Greater {
            return Err(ERR_FUTURE_MESSAGE());
        }

        if view.cmp(&cv) == std::cmp::Ordering::Less {
            return Err(ERR_OLD_MESSAGE());
        }

        match st.state {
            STATE_ACCEPT_REQUEST => {
                // StateAcceptRequest only accepts msgPreprepare and msgRoundChange
                // other messages are future messages
                if msg_code > PREPREPARE_CODE {
                    return Err(ERR_FUTURE_MESSAGE());
                }
                Ok(())
            }
            STATE_PREPREPARED => {
                // StatePreprepared only accepts msgPrepare and msgRoundChange
                // message less than msgPrepare are invalid and greater are future messages
                if msg_code < PREPARE_CODE {
                    return Err(ERR_INVALID_MESSAGE());
                } else if msg_code > PREPARE_CODE {
                    return Err(ERR_FUTURE_MESSAGE());
                }
                Ok(())
            }
            STATE_PREPARED => {
                // StatePrepared only accepts msgCommit and msgRoundChange
                // other messages are invalid messages
                if msg_code < COMMIT_CODE {
                    return Err(ERR_INVALID_MESSAGE());
                }
                Ok(())
            }
            STATE_COMMITTED => {
                // StateCommit rejects all messages other than msgRoundChange
                Err(ERR_INVALID_MESSAGE())
            }
            _ => Ok(()),
        }
    }

    /// Go `addToBacklog`: postpones the processing of a future message; the backlog is read
    /// on every state change.
    pub(crate) fn add_to_backlog(&self, st: &CoreState, msg: Msg) {
        let logger = self.current_logger(st, true, Some(&msg));

        let src = msg.source();
        if src == self.address {
            log::warn!("QBFT: backlog from self {}", logger);
            return;
        }

        let mut backlogs = self.backlogs_mu.lock().unwrap();
        log::trace!("QBFT: new backlog message {} backlogs_size={}", logger, backlogs.len());

        let backlog = backlogs.entry(src).or_insert_with(Prque::new);
        let view = msg.view();
        let prio = to_priority(msg.code(), &view);
        backlog.push(msg, prio);
    }

    /// Go `processBacklog`: posts the backlogged messages that are no longer future messages
    /// as `backlogEvent`s for the handler loop. Called on every state change. (Go posts each
    /// event from a new goroutine because its `Post` blocks; the Rust mux never blocks.)
    pub(crate) fn process_backlog(&self, st: &CoreState) {
        let mut backlogs = self.backlogs_mu.lock().unwrap();
        let val_set = self.val_set();

        let sources: Vec<_> = backlogs.keys().copied().collect();
        for src_address in sources {
            let (_, src) = val_set.get_by_address(&src_address);
            let src = match src {
                Some(v) => v,
                None => {
                    // validator is not available
                    backlogs.remove(&src_address);
                    continue;
                }
            };
            let backlog = backlogs.get_mut(&src_address).unwrap();
            log::trace!("QBFT: process backlog address={} from={} state=\"{}\"", self.address, src, st.state);

            // We stop processing if
            //   1. backlog is empty
            //   2. The first message in queue is a future message
            while !backlog.empty() {
                let (msg, prio) = backlog.pop();
                let code = msg.code();
                let view = msg.view();

                // Push back if it's a future message
                if let Err(err) = self.check_message(st, code, &view) {
                    if err == ERR_FUTURE_MESSAGE() {
                        // this is still a future message
                        log::trace!("QBFT: stop processing backlog address={} from={} msg={:?}", self.address, src, msg.code());
                        backlog.push(msg, prio);
                        break;
                    }
                    log::trace!("QBFT: skip backlog message address={} from={} msg={} err={}", self.address, src, code, err);
                    continue;
                }
                log::trace!("QBFT: post backlog event address={} from={} msg={}", self.address, src, code);

                self.send_event(BacklogEvent { src: Some(src), msg });
            }
        }
    }
}

/// Go `toPriority` (Go's `uint64` arithmetic wraps; the result is negated after the
/// conversion to `float32`).
pub(crate) fn to_priority(msg_code: u64, view: &View) -> f32 {
    if msg_code == ROUND_CHANGE_CODE {
        // For msgRoundChange, set the message priority based on its sequence
        return -(low64(&view.sequence).wrapping_mul(1000) as f32);
    }
    // FIXME: round will be reset as 0 while new sequence
    // 10 * Round limits the range of message code is from 0 to 9
    // 1000 * Sequence limits the range of round is from 0 to 99
    -(low64(&view.sequence)
        .wrapping_mul(1000)
        .wrapping_add(low64(&view.round).wrapping_mul(10))
        .wrapping_add(msg_priority(msg_code)) as f32)
}
