//! Port of `ibft/core/backlog.go`: the message view check and the per-validator backlog of
//! future messages.

use quorum_consensus::Error;

use super::core::{low_u64, Core, CoreState};
use super::events::BacklogEvent;
use crate::errors::{ERR_FUTURE_MESSAGE, ERR_INVALID_MESSAGE, ERR_OLD_MESSAGE};
use crate::ibft_types::{Message, MSG_COMMIT, MSG_PREPARE, MSG_PREPREPARE, MSG_ROUND_CHANGE, STATE_ACCEPT_REQUEST};
use crate::prque::Prque;
use crate::types::{Preprepare, Subject, View};
use crate::validator::Validator;

/// Go `msgPriority`: the processing priority to speedup consensus,
/// msgPreprepare > msgCommit > msgPrepare (a code missing from the map is 0).
fn msg_priority(code: u64) -> u64 {
    match code {
        MSG_PREPREPARE => 1,
        MSG_COMMIT => 2,
        MSG_PREPARE => 3,
        _ => 0,
    }
}

/// The view of a backlogged message (`None` = Go's nil view: the payload does not decode).
fn message_view(msg: &Message) -> Option<View> {
    match msg.code {
        MSG_PREPREPARE => msg.decode::<Preprepare>().ok().map(|p| p.view),
        // for msgRoundChange, msgPrepare and msgCommit cases
        _ => msg.decode::<Subject>().ok().map(|s| s.view),
    }
}

impl Core {
    /// Go `checkMessage`: checks the message state.
    /// return errInvalidMessage if the message is invalid
    /// return errFutureMessage if the message view is larger than current view
    /// return errOldMessage if the message view is smaller than current view
    pub(crate) fn check_message(&self, s: &CoreState, msg_code: u64, view: Option<&View>) -> Result<(), Error> {
        // Go also rejects a nil Sequence or Round, which a `View` cannot hold.
        let Some(view) = view else {
            return Err(ERR_INVALID_MESSAGE());
        };

        let current_view = s.current_view();
        if msg_code == MSG_ROUND_CHANGE {
            if view.sequence > current_view.sequence {
                return Err(ERR_FUTURE_MESSAGE());
            } else if view.cmp(&current_view).is_lt() {
                return Err(ERR_OLD_MESSAGE());
            }
            return Ok(());
        }

        if view.cmp(&current_view).is_gt() {
            return Err(ERR_FUTURE_MESSAGE());
        }

        if view.cmp(&current_view).is_lt() {
            return Err(ERR_OLD_MESSAGE());
        }

        if s.waiting_for_round_change {
            return Err(ERR_FUTURE_MESSAGE());
        }

        // StateAcceptRequest only accepts msgPreprepare
        // other messages are future messages
        if s.state == STATE_ACCEPT_REQUEST {
            if msg_code > MSG_PREPREPARE {
                return Err(ERR_FUTURE_MESSAGE());
            }
            return Ok(());
        }

        // For states(StatePreprepared, StatePrepared, StateCommitted),
        // can accept all message types if processing with same view
        Ok(())
    }

    /// Go `storeBacklog`.
    pub(crate) fn store_backlog(&self, s: &CoreState, msg: Message, src: &Validator) {
        if src.address() == self.address {
            log::warn!("Backlog from self from={} state={}", src, s.state);
            return;
        }

        log::trace!("Store future message from={} state={}", src, s.state);

        let mut backlogs = self.backlogs.lock().unwrap();

        log::debug!("Retrieving backlog queue from={} state={} for={} backlogs_size={}", src, s.state, src.address(), backlogs.len());
        let backlog = backlogs.entry(src.address()).or_insert_with(Prque::new);
        // for msgRoundChange, msgPrepare and msgCommit cases the payload is a Subject
        if let Some(view) = message_view(&msg) {
            let prio = to_priority(msg.code, &view);
            backlog.push(msg, prio);
        }
    }

    /// Go `processBacklog`: posts every backlogged message that is no longer a future message
    /// as a `backlogEvent` (Go posts each from a new goroutine; the mux's `post` does not
    /// block).
    pub(crate) fn process_backlog(&self, s: &CoreState) {
        let mut backlogs = self.backlogs.lock().unwrap();

        let addresses: Vec<_> = backlogs.keys().copied().collect();
        for src_address in addresses {
            let (_, src) = s.vs().get_by_address(&src_address);
            let Some(src) = src else {
                // validator is not available
                backlogs.remove(&src_address);
                continue;
            };
            let backlog = backlogs.get_mut(&src_address).expect("present");

            // We stop processing if
            //   1. backlog is empty
            //   2. The first message in queue is a future message (Go sets isFuture and
            //      breaks; the break alone ends the loop)
            while !backlog.empty() {
                let (msg, prio) = backlog.pop();
                let Some(view) = message_view(&msg) else {
                    log::debug!("Nil view from={} state={} msg={}", src, s.state, msg);
                    continue;
                };
                // Push back if it's a future message
                if let Err(err) = self.check_message(s, msg.code, Some(&view)) {
                    if err == ERR_FUTURE_MESSAGE() {
                        log::trace!("Stop processing backlog from={} state={} msg={}", src, s.state, msg);
                        backlog.push(msg, prio);
                        break;
                    }
                    log::trace!("Skip the backlog event from={} state={} msg={} err={}", src, s.state, msg, err);
                    continue;
                }
                log::trace!("Post backlog event from={} state={} msg={}", src, s.state, msg);

                self.send_event(BacklogEvent { src, msg });
            }
        }
    }
}

/// Go `toPriority` (uint64 arithmetic wraps as in Go).
pub(crate) fn to_priority(msg_code: u64, view: &View) -> f32 {
    if msg_code == MSG_ROUND_CHANGE {
        // For msgRoundChange, set the message priority based on its sequence
        return -(low_u64(&view.sequence).wrapping_mul(1000) as f32);
    }
    // FIXME (Go): round will be reset as 0 while new sequence
    // 10 * Round limits the range of message code is from 0 to 9
    // 1000 * Sequence limits the range of round is from 0 to 99
    -(low_u64(&view.sequence).wrapping_mul(1000).wrapping_add(low_u64(&view.round).wrapping_mul(10)).wrapping_add(msg_priority(msg_code))
        as f32)
}
