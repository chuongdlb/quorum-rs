//! Port of `qbft/core/request.go`: block proposal requests (from `miner.Seal()`), pending
//! requests and the empty-block-period delay.

use std::sync::Arc;
use std::time::Duration;

use quorum_consensus::Error;

use super::core::{int64, Core, CoreState};
use super::errors::*;
use super::timer::{go_duration, Timer};
use super::types::{Request, STATE_ACCEPT_REQUEST};
use crate::events::RequestEvent;

impl Core {
    /// Go `handleRequest`: called by the proposer in reaction to `miner.Seal()` (the start of
    /// the QBFT validation process). Validates that the proposal's number is the current
    /// sequence, then creates and sends the PRE-PREPARE message.
    pub(crate) fn handle_request(&self, st: &mut CoreState, mut request: Request) -> Result<(), Error> {
        let logger = self.current_logger(st, true, None);

        log::info!("QBFT: handle block proposal request {}", logger);

        if let Err(err) = self.check_request_msg(st, &request) {
            if err == ERR_INVALID_MESSAGE() {
                log::error!("QBFT: invalid request {}", logger);
                return Err(err);
            }
            log::error!(
                "QBFT: unexpected request {} err={} number={} hash={}",
                logger,
                err,
                request.proposal.number(),
                request.proposal.hash()
            );
            return Err(err);
        }

        st.cur_mut().pending_request = Some(request.clone());
        self.sync_pending_hash(st);
        if st.state == STATE_ACCEPT_REQUEST {
            let config = self.config.get_config(&st.cur().sequence);
            if config.empty_block_period == 0 {
                // emptyBlockPeriod is not set
                // Start ROUND-CHANGE timer
                self.new_round_change_timer(st);

                // Send PRE-PREPARE message to other validators
                self.send_preprepare_msg(st, &request);
            } else {
                // emptyBlockPeriod is set
                let mut new_round_timer = self.new_round_mutex.lock().unwrap();

                if let Some(t) = new_round_timer.take() {
                    t.stop();
                }

                let mut delay: i64 = 0;

                let block = request.proposal.clone();
                if block.transactions().is_empty() {
                    // if empty block
                    let config = self.config.get_config(&st.cur().sequence);

                    if config.empty_block_period > config.block_period {
                        log::info!(
                            "EmptyBlockPeriod detected adding delay to request EmptyBlockPeriod={} BlockTime={}",
                            config.empty_block_period,
                            block.time()
                        );
                        // Because the seal has an additional delay on the block period you
                        // need to subtract it from the delay
                        delay = ((config.empty_block_period - config.block_period) as i64).wrapping_mul(1_000_000_000);
                        let mut header = block.header();
                        // Because the block period has already been added to the time we
                        // subtract it here
                        header.time = header
                            .time
                            .wrapping_add(config.empty_block_period)
                            .wrapping_sub(config.block_period);
                        request.proposal = Arc::new(block.with_seal(&header));
                        // Go's `request` is the pointer the round state keeps as its
                        // pending request: the new proposal is seen there too.
                        st.cur_mut().pending_request = Some(request.clone());
                        self.sync_pending_hash(st);
                    }
                }
                if delay > 0 {
                    let weak = self.self_ref.clone();
                    let id = Timer::next_id();
                    *new_round_timer = Some(Timer::after_func_with_id(id, go_duration(delay), move || {
                        new_round_timer_fired(weak, id, request);
                    }));
                } else {
                    // Start ROUND-CHANGE timer
                    self.new_round_change_timer(st);

                    // Send PRE-PREPARE message to other validators
                    self.send_preprepare_msg(st, &request);
                }
            }
        }

        Ok(())
    }

    /// Go `checkRequestMsg`: `errOldMessage` if the proposal's number is below the current
    /// sequence, `errFutureMessage` if above. (Go's nil request / nil proposal case,
    /// `errInvalidMessage`, cannot be expressed: a `Request` always carries a proposal.)
    pub(crate) fn check_request_msg(&self, st: &CoreState, request: &Request) -> Result<(), Error> {
        match st.cur().sequence.cmp(&request.proposal.number()) {
            std::cmp::Ordering::Greater => Err(ERR_OLD_MESSAGE()),
            std::cmp::Ordering::Less => Err(ERR_FUTURE_MESSAGE()),
            std::cmp::Ordering::Equal => Ok(()),
        }
    }

    /// Go `storeRequestMsg`: keeps a future request (priority: minus its block number).
    pub(crate) fn store_request_msg(&self, st: &CoreState, request: Request) {
        log::trace!(
            "QBFT: store block proposal request for future treatment {} proposal.number={} proposal.hash={}",
            self.current_logger(st, true, None),
            request.proposal.number(),
            request.proposal.hash()
        );

        let mut pending = self.pending_requests_mu.lock().unwrap();
        let prio = int64(&request.proposal.number()).wrapping_neg() as f32;
        pending.push(request, prio);
    }

    /// Go `processPendingRequests`: called each time the QBFT state is re-initialised; posts
    /// the pending requests of the current sequence again (old ones are dropped, future ones
    /// stay). Go posts from a new goroutine because its `Post` blocks.
    pub(crate) fn process_pending_requests(&self, st: &CoreState) {
        let mut pending = self.pending_requests_mu.lock().unwrap();

        let logger = self.current_logger(st, true, None);
        log::debug!("QBFT: lookup for pending block proposal requests {}", logger);

        while !pending.empty() {
            let (r, prio) = pending.pop();
            // Push back if it's a future message
            if let Err(err) = self.check_request_msg(st, &r) {
                if err == ERR_FUTURE_MESSAGE() {
                    log::trace!("QBFT: stop looking up for pending block proposal request {}", logger);
                    pending.push(r, prio);
                    break;
                }
                log::trace!(
                    "QBFT: skip pending invalid block proposal request {} number={} hash={} err={}",
                    logger,
                    r.proposal.number(),
                    r.proposal.hash(),
                    err
                );
                continue;
            }
            log::debug!(
                "QBFT: found pending block proposal request {} proposal.number={} proposal.hash={}",
                logger,
                r.proposal.number(),
                r.proposal.hash()
            );

            self.send_event(RequestEvent { proposal: r.proposal });
        }
    }
}

/// The `time.AfterFunc` callback of Go's `newRoundTimer` (empty block period): clears the
/// timer reference, restarts the ROUND-CHANGE timer and sends the PRE-PREPARE. It runs on the
/// timer thread, so it takes the state lock itself; Go's `newRoundChangeTimer` busy-waits for
/// `c.current` to be set, which is done here with the lock released between the checks.
fn new_round_timer_fired(weak: std::sync::Weak<Core>, id: u64, request: Request) {
    let core = match weak.upgrade() {
        Some(c) => c,
        None => return,
    };
    {
        // Go: c.newRoundTimer = nil (only this timer's own reference is cleared here; a
        // timer that replaced it in the meantime is kept)
        let mut t = core.new_round_mutex.lock().unwrap();
        if t.as_ref().map(|t| t.id()) == Some(id) {
            *t = None;
        }
    }
    let mut st = loop {
        let st = core.current_mutex.lock().unwrap();
        if st.current.is_some() {
            break st;
        }
        drop(st);
        // wait because it is asynchronous in handleRequest
        std::thread::sleep(Duration::from_millis(10));
        if Arc::strong_count(&core) == 1 {
            // nobody else holds the core any more
            return;
        }
    };
    // Start ROUND-CHANGE timer
    core.new_round_change_timer(&mut st);

    // Send PRE-PREPARE message to other validators
    core.send_preprepare_msg(&mut st, &request);
}
