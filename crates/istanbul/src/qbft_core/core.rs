//! Port of `qbft/core/core.go`: the core struct, round initialisation, state changes, the
//! ROUND-CHANGE timer, `QuorumSize` and `PrepareCommittedSeal`.
//!
//! # Concurrency
//!
//! Go's core is driven by one handler goroutine (`handleEvents`) plus `time.AfterFunc`
//! callbacks; most fields are read and written by those goroutines without a lock, and
//! `currentMutex` is only taken by `startNewRound` and `sendPreprepareMsg`. Here every field
//! the Go goroutines mutate lives in [`CoreState`] behind `current_mutex`; each entry point
//! (one handled event, `start`, `stop`, the empty-block-period timer callback) locks it once
//! and passes `&mut CoreState` down, so Go's `currentMutex` sections are nested inside a
//! (larger) Rust critical section and no Go interleaving that the lock would forbid becomes
//! possible. The other Go locks are kept at Go's sites with the same order
//! (`current_mutex` -> `backlogs_mu` / `pending_requests_mu` / `new_round_mutex`).
//!
//! `IsProposer` and `IsCurrentProposal` are called by the backend from its own goroutines;
//! they must not wait for the handler (the handler calls into the backend while holding
//! `current_mutex`), so they read `val_set` (an `RwLock` written only by `start_new_round`)
//! and a copy of the pending request hash kept next to the state.
//!
//! The inner locks of Go's `roundState`, `roundChangeSet` and `qbftMsgSet` are subsumed by
//! `current_mutex` (those objects are only reachable through the core state).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Instant;

use quorum_common::{Address, Hash, U256};
use quorum_consensus::Error;
use quorum_types::Header;

use super::handler::HandlerHandle;
use super::metrics::{CONSENSUS_TIMER, ROUND_METER, SEQUENCE_METER};
use super::roundchange::RoundChangeSet;
use super::roundstate::{HasBadProposalFn, RoundState};
use super::timer::{go_duration, Timer};
use super::types::{Request, State, STATE_ACCEPT_REQUEST};
use crate::backend::Backend;
use crate::config::Config;
use crate::events::EventMux;
use crate::prque::Prque;
use crate::qbft_types::{Msg, Prepare, QbftMessage};
use crate::types::View;
use crate::validator::ValidatorSet;

/// Go `validateFn func([]byte, []byte) (common.Address, error)`.
pub type ValidateFn = Arc<dyn Fn(&[u8], &[u8]) -> Result<Address, Error> + Send + Sync>;

/// The low 64 bits (Go `big.Int.Uint64` of a non-negative value).
pub(crate) fn low64(u: &U256) -> u64 {
    u.as_limbs()[0]
}

/// Go `big.Int.Int64` of a non-negative value: the low 64 bits as two's complement.
pub(crate) fn int64(u: &U256) -> i64 {
    low64(u) as i64
}

/// A Go `*big.Int` round as the core can see it: non-negative, except for the value
/// `getMinRoundChange` / `MaxRound` derive from a map key of 2^63 or more through `int`, which
/// is negative in Go. Only the operations Go applies to such a value are provided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BigRound {
    neg: bool,
    abs: U256,
}

impl BigRound {
    pub fn new(r: U256) -> BigRound {
        BigRound { neg: false, abs: r }
    }

    /// Go `big.NewInt(v)`.
    pub fn from_i64(v: i64) -> BigRound {
        BigRound { neg: v < 0, abs: U256::from(v.unsigned_abs()) }
    }

    /// Go `Uint64`: the low 64 bits of the absolute value.
    pub fn uint64(&self) -> u64 {
        low64(&self.abs)
    }

    pub fn is_zero(&self) -> bool {
        self.abs.is_zero()
    }

    pub fn is_negative(&self) -> bool {
        self.neg
    }

    /// Go `Cmp(y)` against a non-negative value.
    pub fn cmp_u256(&self, y: &U256) -> Ordering {
        if self.neg {
            Ordering::Less
        } else {
            self.abs.cmp(y)
        }
    }

    /// The value of a non-negative round.
    pub fn value(&self) -> U256 {
        debug_assert!(!self.neg);
        self.abs
    }
}

impl fmt::Display for BigRound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.neg {
            write!(f, "-{}", self.abs)
        } else {
            write!(f, "{}", self.abs)
        }
    }
}

/// The fields of Go's `core` that its goroutines mutate (guarded by `Core::current_mutex`).
pub struct CoreState {
    pub(crate) state: State,
    /// Go `current *roundState` (nil before the first round and after the handler exits).
    pub(crate) current: Option<RoundState>,
    /// Go `roundChangeSet` (nil before the first round).
    pub(crate) round_change_set: Option<RoundChangeSet>,
    /// Go `QBFTPreparedPrepares` (nil -> `None`).
    pub(crate) qbft_prepared_prepares: Option<Vec<Prepare>>,
    /// Go `consensusTimestamp` (the zero time -> `None`).
    pub(crate) consensus_timestamp: Option<Instant>,
    pub(crate) future_preprepare_timer: Option<Timer>,
    pub(crate) round_change_timer: Option<Timer>,
    /// Go `validateFn`; `None` is Go's default `c.checkValidatorSignature`.
    pub(crate) validate_fn: Option<ValidateFn>,
}

impl CoreState {
    /// Go `c.current` where Go dereferences it.
    pub(crate) fn cur(&self) -> &RoundState {
        self.current.as_ref().expect("QBFT: nil current round state")
    }

    pub(crate) fn cur_mut(&mut self) -> &mut RoundState {
        self.current.as_mut().expect("QBFT: nil current round state")
    }

    pub fn current(&self) -> Option<&RoundState> {
        self.current.as_ref()
    }

    pub fn state(&self) -> State {
        self.state
    }
}

/// Go `core`: the QBFT consensus core.
pub struct Core {
    pub(crate) config: Arc<Config>,
    pub(crate) address: Address,
    pub(crate) backend: Arc<dyn Backend>,

    /// Go `currentMutex` (see the module documentation).
    pub(crate) current_mutex: Mutex<CoreState>,
    /// Go `valSet`.
    pub(crate) val_set: RwLock<Option<ValidatorSet>>,
    /// The hash of `current.pendingRequest.Proposal` (`None`: no current round state or no
    /// pending request), for `IsCurrentProposal`.
    pub(crate) current_pending_hash: Mutex<Option<Hash>>,

    /// Go `backlogs` + `backlogsMu`.
    pub(crate) backlogs_mu: Mutex<HashMap<Address, Prque<Msg>>>,
    /// Go `pendingRequests` + `pendingRequestsMu`.
    pub(crate) pending_requests_mu: Mutex<Prque<Request>>,
    /// Go `newRoundTimer` + `newRoundMutex`.
    pub(crate) new_round_mutex: Mutex<Option<Timer>>,

    /// Go `handlerWg` (and the subscriptions, owned by the handler threads).
    pub(crate) handlers: Mutex<Vec<HandlerHandle>>,
    pub(crate) self_ref: Weak<Core>,
}

/// Go `New`: creates a QBFT consensus core.
pub fn new(backend: Arc<dyn Backend>, config: Arc<Config>) -> Arc<Core> {
    Core::new(backend, config)
}

impl Core {
    /// Go `New`.
    pub fn new(backend: Arc<dyn Backend>, config: Arc<Config>) -> Arc<Core> {
        let address = backend.address();
        Arc::new_cyclic(|w| Core {
            config,
            address,
            backend,
            current_mutex: Mutex::new(CoreState {
                state: STATE_ACCEPT_REQUEST,
                current: None,
                round_change_set: None,
                qbft_prepared_prepares: None,
                consensus_timestamp: None,
                future_preprepare_timer: None,
                round_change_timer: None,
                validate_fn: None,
            }),
            val_set: RwLock::new(None),
            current_pending_hash: Mutex::new(None),
            backlogs_mu: Mutex::new(HashMap::new()),
            pending_requests_mu: Mutex::new(Prque::new()),
            new_round_mutex: Mutex::new(None),
            handlers: Mutex::new(Vec::new()),
            self_ref: w.clone(),
        })
    }

    /// Go `Address`.
    pub fn address(&self) -> Address {
        self.address
    }

    /// Locks the core state (Go `currentMutex`).
    pub fn lock_state(&self) -> std::sync::MutexGuard<'_, CoreState> {
        self.current_mutex.lock().unwrap()
    }

    /// Go `c.valSet` where Go dereferences it.
    pub(crate) fn val_set(&self) -> ValidatorSet {
        self.val_set.read().unwrap().clone().expect("QBFT: nil validator set")
    }

    pub(crate) fn set_val_set(&self, vs: ValidatorSet) {
        *self.val_set.write().unwrap() = Some(vs);
    }

    /// Refreshes the pending request hash `IsCurrentProposal` reads.
    pub(crate) fn sync_pending_hash(&self, st: &CoreState) {
        let h = st.current.as_ref().and_then(|c| c.pending_request.as_ref()).map(|r| r.proposal.hash());
        *self.current_pending_hash.lock().unwrap() = h;
    }

    /// Go `sendEvent`: posts to the backend's mux (Go ignores the error of a stopped mux).
    pub(crate) fn send_event<T: std::any::Any + Send + Sync>(&self, ev: T) {
        let _ = self.backend.event_mux().post(ev);
    }

    pub(crate) fn event_mux(&self) -> Arc<EventMux> {
        self.backend.event_mux()
    }

    /// Go `currentView`.
    pub(crate) fn current_view(&self, st: &CoreState) -> View {
        let cur = st.cur();
        View { sequence: cur.sequence, round: cur.round }
    }

    /// Go `IsProposer`.
    pub fn is_proposer(&self) -> bool {
        match &*self.val_set.read().unwrap() {
            None => false,
            Some(v) => v.is_proposer(&self.backend.address()),
        }
    }

    /// Go `IsCurrentProposal`.
    pub fn is_current_proposal(&self, block_hash: &Hash) -> bool {
        *self.current_pending_hash.lock().unwrap() == Some(*block_hash)
    }

    /// Go `startNewRound`: starts a new round; round 0 means a new sequence.
    pub(crate) fn start_new_round(&self, st: &mut CoreState, round: &BigRound) {
        let old = match &st.current {
            None => "old.round=-1 old.seq=0".to_string(),
            Some(_) => format!("{}", self.current_logger(st, false, None)),
        };

        let mut round_change = false;

        // Try to get last proposal
        let (last_proposal, last_proposer) = self.backend.last_proposal();
        let last_proposal = match last_proposal {
            Some(p) => p,
            None => {
                // Go dereferences the nil proposal (and panics); a backend always has a head.
                log::error!("QBFT: no last proposal, cannot start a new round {} target.round={}", old, round);
                return;
            }
        };
        let logger = format!(
            "{} target.round={} lastProposal.number={} lastProposal.hash={}",
            old,
            round,
            low64(&last_proposal.number()),
            last_proposal.hash()
        );

        log::info!("QBFT: initialize new round {}", logger);

        if let Some(cur) = &st.current {
            let number = last_proposal.number();
            if number >= cur.sequence {
                let diff = number - cur.sequence;
                SEQUENCE_METER.mark(int64(&diff.wrapping_add(U256::from(1u64))));

                if let Some(ts) = st.consensus_timestamp.take() {
                    CONSENSUS_TIMER.update_since(ts);
                }
                log::debug!("QBFT: catch up last block proposal {}", logger);
            } else if cmp_u256_i64(&number, int64(&cur.sequence).wrapping_sub(1)) == Ordering::Equal {
                if round.is_zero() {
                    // same seq and round, don't need to start new round
                    log::debug!("QBFT: same round, no need to start new round {}", logger);
                    return;
                } else if round.cmp_u256(&cur.round) == Ordering::Less {
                    log::warn!("QBFT: next round is inferior to current round {}", logger);
                    return;
                }
                round_change = true;
            } else {
                log::warn!("QBFT: next sequence is before last block proposal {}", logger);
                return;
            }
        } else {
            log::debug!("QBFT: start at the initial round {}", logger);
        }

        let old_logger = match &st.current {
            None => format!("address={} old.round=-1 old.seq=0", self.address),
            Some(cur) => format!(
                "address={} old.round={} old.sequence={} old.state={} old.proposer={}",
                self.address,
                low64(&cur.round),
                low64(&cur.sequence),
                st.state,
                fmt_validator(self.val_set().get_proposer())
            ),
        };

        // Create next view
        let new_view = if round_change {
            View { sequence: st.cur().sequence, round: round.value() }
        } else {
            let vs = self.backend.validators(&last_proposal);
            self.set_val_set(vs);
            View { sequence: last_proposal.number().wrapping_add(U256::from(1u64)), round: U256::ZERO }
        };
        let val_set = self.val_set();

        // New snapshot for new round
        self.update_round_state(st, &new_view, &val_set, round_change);

        // Calculate new proposer
        val_set.calc_proposer(&last_proposer, low64(&new_view.round));
        self.set_state(st, STATE_ACCEPT_REQUEST);

        if let Some(cur) = &st.current {
            if round.cmp_u256(&cur.round) == Ordering::Greater {
                ROUND_METER.mark(int64(&round.value().wrapping_sub(cur.round)));
            }
        }

        // Update RoundChangeSet by deleting older round messages
        if round.uint64() == 0 {
            st.qbft_prepared_prepares = None;
            st.round_change_set = Some(RoundChangeSet::new(val_set.clone()));
        } else {
            // Clear earlier round messages
            st.round_change_set.as_mut().expect("QBFT: nil round change set").clear_lower_than(round.uint64());
        }
        st.round_change_set.as_mut().expect("QBFT: nil round change set").new_round(round.uint64());

        if round.uint64() > 0 {
            self.new_round_change_timer(st);
        }

        log::info!(
            "QBFT: start new round {} next.round={} next.seq={} next.proposer={} next.valSet={:?} next.size={} next.IsProposer={}",
            old_logger,
            new_view.round,
            new_view.sequence,
            fmt_validator(val_set.get_proposer()),
            val_set.list().iter().map(|v| v.address()).collect::<Vec<_>>(),
            val_set.size(),
            self.is_proposer()
        );
    }

    /// Go `updateRoundState`: a round change keeps the PRE-PREPARE, the prepared round/block
    /// and the pending request of the current round.
    pub(crate) fn update_round_state(&self, st: &mut CoreState, view: &View, validator_set: &ValidatorSet, round_change: bool) {
        let has_bad: HasBadProposalFn = {
            let backend = self.backend.clone();
            Arc::new(move |h: &Hash| backend.has_bad_proposal(h))
        };
        if round_change && st.current.is_some() {
            let old = st.current.take().unwrap();
            st.current = Some(RoundState::new(
                view,
                validator_set,
                old.preprepare,
                old.prepared_round,
                old.prepared_block,
                old.pending_request,
                Some(has_bad),
            ));
        } else {
            st.current = Some(RoundState::new(view, validator_set, None, None, None, None, Some(has_bad)));
        }
        self.sync_pending_hash(st);
    }

    /// Go `setState`: every state change re-checks the backlog (and, on entering
    /// `StateAcceptRequest`, the pending requests).
    pub(crate) fn set_state(&self, st: &mut CoreState, state: State) {
        if st.state != state {
            let old_state = st.state;
            st.state = state;
            log::info!("QBFT: changed state {} old.state={} new.state={}", self.current_logger(st, false, None), old_state, state);
        }
        if state == STATE_ACCEPT_REQUEST {
            self.process_pending_requests(st);
        }

        // each time we change state, we process backlog for possible message that are
        // now ready
        self.process_backlog(st);
    }

    /// Go `stopFuturePreprepareTimer`.
    pub(crate) fn stop_future_preprepare_timer(&self, st: &mut CoreState) {
        if let Some(t) = &st.future_preprepare_timer {
            t.stop();
        }
    }

    /// Go `stopTimer`.
    pub(crate) fn stop_timer(&self, st: &mut CoreState) {
        self.stop_future_preprepare_timer(st);
        if let Some(t) = st.round_change_timer.take() {
            t.stop();
        }
    }

    /// Go `newRoundChangeTimer`: (re)starts the ROUND-CHANGE timer for the current round. Go
    /// first busy-waits (10ms steps) for `c.current` to be set; only the empty-block-period
    /// timer callback can get here without a current round state, and it does that wait
    /// itself (it must release the state lock while waiting).
    pub(crate) fn new_round_change_timer(&self, st: &mut CoreState) {
        self.stop_timer(st);

        // set timeout based on the round number
        let (seq, round) = {
            let cur = st.cur();
            (cur.sequence, low64(&cur.round))
        };
        let config = self.config.get_config(&seq);
        let t = round_change_timeout(config.request_timeout, config.max_request_timeout_seconds, round);

        // prevent log storm when unexpected overflow happens
        if let Some(overflowed) = t.overflowed {
            log::error!(
                "QBFT: Possible request timeout overflow detected, setting timeout value to maxRequestTimeout {} timeout={} max_request_timeout={}",
                self.current_logger(st, true, None),
                go_seconds(overflowed),
                go_seconds((config.max_request_timeout_seconds as i64).wrapping_mul(1_000_000_000))
            );
        }

        log::trace!("QBFT: start new ROUND-CHANGE timer {} timeout={}", self.current_logger(st, true, None), go_seconds(t.timeout));
        let backend = self.backend.clone();
        let timer_id = Timer::next_id();
        st.round_change_timer = Some(Timer::after_func_with_id(timer_id, go_duration(t.timeout), move || {
            let _ = backend.event_mux().post(super::events::RoundTimeoutEvent { timer_id });
        }));
    }

    /// Go `checkValidatorSignature`.
    pub(crate) fn check_validator_signature(&self, data: &[u8], sig: &[u8]) -> Result<Address, Error> {
        crate::utils::check_validator_signature(&self.val_set(), data, sig)
    }

    /// Go `QuorumSize`: 2F+1 before `Ceil2Nby3Block` (or when the 2F+1 transition is enabled
    /// or no block is configured), ceil(2N/3) after.
    pub(crate) fn quorum_size(&self, st: &CoreState) -> i64 {
        let seq = st.cur().sequence;
        let vs = self.val_set();
        let before_ceil = match &self.config.ceil2_nby3_block {
            None => true,
            Some(b) => st.current.is_some() && seq < *b,
        };
        if self.config.get_2f_plus_1_enabled(&seq) || before_ceil {
            log::trace!("QBFT: confirmation Formula used 2F+ 1 {}", self.current_logger(st, true, None));
            return (2 * vs.f()) + 1;
        }
        log::trace!("QBFT: confirmation Formula used ceil(2N/3) {}", self.current_logger(st, true, None));
        ((2 * vs.size()) as f64 / 3.0).ceil() as i64
    }

    /// Go `currentLogger`: the logging context of the current round (and state, and message).
    pub(crate) fn current_logger(&self, st: &CoreState, state: bool, msg: Option<&dyn QbftMessage>) -> LogCtx {
        LogCtx {
            address: self.address,
            current: st.current.as_ref().map(|c| (low64(&c.round), low64(&c.sequence))),
            state: if state { Some(st.state) } else { None },
            msg: msg.map(msg_ctx),
        }
    }
}

/// The context fields Go's loggers carry (formatted only when the record is emitted).
pub(crate) struct LogCtx {
    address: Address,
    current: Option<(u64, u64)>,
    state: Option<State>,
    msg: Option<(u64, Address, u64, u64)>,
}

fn msg_ctx(m: &dyn QbftMessage) -> (u64, Address, u64, u64) {
    let v = m.view();
    (m.code(), m.source(), low64(&v.round), low64(&v.sequence))
}

impl LogCtx {
    /// Go `withMsg`.
    pub(crate) fn with_msg(mut self, m: &dyn QbftMessage) -> LogCtx {
        self.msg = Some(msg_ctx(m));
        self
    }
}

impl fmt::Display for LogCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "address={}", self.address)?;
        if let Some((r, s)) = self.current {
            write!(f, " current.round={} current.sequence={}", r, s)?;
        }
        if let Some(s) = self.state {
            write!(f, " state=\"{}\"", s)?;
        }
        if let Some((code, src, r, s)) = self.msg {
            write!(f, " msg.code={} msg.source={} msg.round={} msg.sequence={}", code, src, r, s)?;
        }
        Ok(())
    }
}

fn fmt_validator(v: Option<crate::validator::Validator>) -> String {
    match v {
        Some(v) => v.to_string(),
        None => "<nil>".to_string(),
    }
}

/// `x.Cmp(big.NewInt(y))` for a non-negative `x`.
pub(crate) fn cmp_u256_i64(x: &U256, y: i64) -> Ordering {
    if y < 0 {
        Ordering::Greater
    } else {
        x.cmp(&U256::from(y as u64))
    }
}

/// Go `time.Duration.Seconds()`.
pub(crate) fn go_seconds(ns: i64) -> f64 {
    let sec = ns / 1_000_000_000;
    let nsec = ns % 1_000_000_000;
    sec as f64 + nsec as f64 / 1e9
}

/// What `int64(f)` gives for an `f` (here `math.Pow(2, round)` for `round >= 63`) outside the
/// int64 range. The Go spec leaves it to the implementation: amd64 (`CVTTSD2SQ`) yields the
/// "integer indefinite" value MinInt64 (verified with the Go 1.20 toolchain of this project:
/// `int64(time.Duration(math.Pow(2, 63)))` = -9223372036854775808), arm64 (`FCVTZS`)
/// saturates.
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const GO_F64_TO_I64_OVERFLOW: i64 = i64::MIN;
#[cfg(target_arch = "aarch64")]
pub(crate) const GO_F64_TO_I64_OVERFLOW: i64 = i64::MAX;

/// The result of the timeout computation of Go's `newRoundChangeTimer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundChangeTimeout {
    /// The timeout in Go `time.Duration` nanoseconds (may be zero or negative: fires at once).
    pub timeout: i64,
    /// The value that was replaced by `maxRequestTimeout` in Go's "possible request timeout
    /// overflow" branch (the value the error log reports).
    pub overflowed: Option<i64>,
}

/// The timeout arithmetic of Go `newRoundChangeTimer`, in Go's wrapping `int64` nanoseconds:
/// `request_timeout_ms` (Go `uint64` milliseconds) doubled per round, capped by
/// `max_request_timeout_seconds` when that is set, or multiplied by `int64(math.Pow(2, round))`
/// when it is not.
pub fn round_change_timeout(request_timeout_ms: u64, max_request_timeout_seconds: u64, round: u64) -> RoundChangeTimeout {
    let base_timeout = (request_timeout_ms as i64).wrapping_mul(1_000_000);
    let max_request_timeout = (max_request_timeout_seconds as i64).wrapping_mul(1_000_000_000);

    // If the upper limit of the request timeout is capped by small maxRequestTimeout, round
    // can be a quite large number, which leads to float64 overflow, making its value negative
    // or zero forever after some point. In this case we cannot simply use math.Pow and have to
    // implement a safeguard on our own.
    if max_request_timeout > 0 {
        let mut timeout = base_timeout;
        let mut i: u64 = 0;
        while i < round {
            timeout = timeout.wrapping_mul(2);
            if timeout > max_request_timeout {
                timeout = max_request_timeout;
                break;
            }
            if timeout == 0 {
                // 0 doubles to 0 and is never above a positive maximum: Go's loop runs on to
                // `round` without changing anything, so stopping here gives the same value.
                break;
            }
            i += 1;
        }
        if timeout < base_timeout {
            return RoundChangeTimeout { timeout: max_request_timeout, overflowed: Some(timeout) };
        }
        RoundChangeTimeout { timeout, overflowed: None }
    } else {
        // effectively impossible to observe overflow happen when maxRequestTimeout is disabled
        // (`math.Pow(2, round)` is exact below 2^63; above, Go's float->int64 conversion is
        // architecture defined, see GO_F64_TO_I64_OVERFLOW)
        let factor = if round < 63 { 1i64 << round } else { GO_F64_TO_I64_OVERFLOW };
        RoundChangeTimeout { timeout: base_timeout.wrapping_mul(factor), overflowed: None }
    }
}

/// Go `PrepareCommittedSeal`: the committed seal digest of the header for the given round.
pub fn prepare_committed_seal(header: &Header, round: u32) -> Vec<u8> {
    let h = quorum_types::copy_header(header);
    h.qbft_hash_with_round_number(round).0.to_vec()
}
