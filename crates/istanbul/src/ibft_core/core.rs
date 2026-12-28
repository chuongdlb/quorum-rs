//! Port of `ibft/core/core.go`: the core struct, message finalisation and broadcast, round
//! management and the quorum size.
//!
//! # Concurrency
//!
//! Go's `core` fields are owned by the event-loop goroutine (`handleEvents`) without a lock
//! (the Go tests and `Start` touch them from other goroutines). Here they live in
//! [`CoreState`] behind `Core::st`, a mutex every entry point (the event loop, `Start`, the
//! QBFT-transition thread of `handleFinalCommitted`, `IsProposer`, `IsCurrentProposal`) holds
//! while it runs a Go method. Go's own locks are kept as separate mutexes: `backlogsMu`
//! (`Core::backlogs`) and `pendingRequestsMu` (`Core::pending_requests`); the two timers have
//! their own mutex so that `Stop` never needs the state lock. (This Go package has no
//! `currentMutex`; the `roundState`, `messageSet` and `roundChangeSet` mutexes are subsumed
//! by the state mutex, their owners being reachable only through it.)
//!
//! Lock order: `st` -> `backlogs` / `pending_requests` / `timers`. A backend must not call
//! `is_proposer`/`is_current_proposal` from inside a callback the core makes (it would wait for
//! the state lock its own caller holds); Go's backend does not.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use quorum_common::{Address, Hash, U256};
use quorum_consensus::Error;
use quorum_types::ISTANBUL_EXTRA_SEAL;

use super::events::TimeoutEvent;
use super::roundchange::RoundChangeSet;
use super::roundstate::{new_round_state, HasBadProposalFn, RoundState};
use super::timer::Timer;
use crate::backend::Backend;
use crate::config::Config;
use crate::events::Subscription;
use crate::ibft_types::{Message, State, MSG_COMMIT, STATE_ACCEPT_REQUEST, STATE_COMMITTED};
use crate::prque::Prque;
use crate::types::{Request, View};
use crate::utils::check_validator_signature;
use crate::validator::ValidatorSet;

/// Go `func([]byte, []byte) (common.Address, error)`: the message signature check of
/// `handleMsg` (`validateFn`).
pub type ValidateFn = Arc<dyn Fn(&[u8], &[u8]) -> Result<Address, Error> + Send + Sync>;

/// The metrics of `core.go` (package-level in Go): `roundMeter`
/// (`consensus/istanbul/core/round`), `sequenceMeter` (`consensus/istanbul/core/sequence`) and
/// `consensusTimer` (`consensus/istanbul/core/consensus`). Plain counters: wiring them into
/// `quorum-metrics` needs a new dependency of this crate (see the crate's port notes).
pub struct CoreMetrics {
    /// `roundMeter.Mark` total.
    pub round_meter: AtomicI64,
    /// `sequenceMeter.Mark` total.
    pub sequence_meter: AtomicI64,
    /// `consensusTimer` sample count.
    pub consensus_timer_count: AtomicI64,
    /// `consensusTimer` sum of the samples in nanoseconds.
    pub consensus_timer_sum_ns: AtomicI64,
}

/// Go `roundMeter`, `sequenceMeter`, `consensusTimer`.
pub static METRICS: CoreMetrics = CoreMetrics {
    round_meter: AtomicI64::new(0),
    sequence_meter: AtomicI64::new(0),
    consensus_timer_count: AtomicI64::new(0),
    consensus_timer_sum_ns: AtomicI64::new(0),
};

/// Go's `big.NewInt(-1)` that `commit` passes as the round: `Backend::commit` takes a `U256`,
/// so it is the 256-bit two's complement of -1. The IBFT engine's `CommitHeader` ignores the
/// round.
pub const COMMIT_ROUND_MINUS_ONE: U256 = U256::MAX;

/// Go `core`: the legacy IBFT state machine.
pub struct Core {
    pub(crate) me: Weak<Core>,
    /// Identifies this core's `StopEvent`s.
    pub(crate) token: u64,
    pub(crate) config: Arc<Config>,
    pub(crate) address: Address,
    pub(crate) backend: Arc<dyn Backend>,
    /// The fields Go's event-loop goroutine owns.
    pub(crate) st: Mutex<CoreState>,
    /// Go `backlogs` guarded by `backlogsMu`.
    pub(crate) backlogs: Mutex<HashMap<Address, Prque<Message>>>,
    /// Go `pendingRequests` guarded by `pendingRequestsMu`.
    pub(crate) pending_requests: Mutex<Prque<Request>>,
    /// Go `futurePreprepareTimer` and `roundChangeTimer`.
    pub(crate) timers: Mutex<Timers>,
    /// Go `events`/`timeoutSub`/`finalCommittedSub` while not owned by the event loop (one
    /// subscription to all their event types, see `handler.rs`).
    pub(crate) events: Mutex<Option<Subscription>>,
    /// Go `handlerWg`: the event-loop thread.
    pub(crate) handler: Mutex<Option<JoinHandle<()>>>,
    /// Set by `unsubscribeEvents`; the event loop ends at its next event.
    pub(crate) stopped: AtomicBool,
}

/// Go `futurePreprepareTimer` and `roundChangeTimer`.
#[derive(Default)]
pub(crate) struct Timers {
    pub(crate) future_preprepare_timer: Option<Timer>,
    pub(crate) round_change_timer: Option<Timer>,
}

/// The fields of Go's `core` that the event loop owns.
pub struct CoreState {
    pub(crate) state: State,
    /// Go `valSet` (nil = `None`).
    pub(crate) val_set: Option<ValidatorSet>,
    pub(crate) waiting_for_round_change: bool,
    /// Go `validateFn`; `None` is Go's default `c.checkValidatorSignature`.
    pub(crate) validate_fn: Option<ValidateFn>,
    /// Go `current` (nil = `None`).
    pub(crate) current: Option<RoundState>,
    /// Go `roundChangeSet` (nil = `None`).
    pub(crate) round_change_set: Option<RoundChangeSet>,
    /// Go `consensusTimestamp` (the zero `time.Time` = `None`).
    pub(crate) consensus_timestamp: Option<Instant>,
    /// Set by `startNewRound` instead of calling `Backend.StartQBFTConsensus` under the state
    /// lock; the entry point that holds the lock makes the call once it has released it (see
    /// [`Core::with_state`]).
    pub(crate) start_qbft_requested: bool,
}

const NIL_DEREF: &str = "invalid memory address or nil pointer dereference";

impl CoreState {
    /// `c.current` (Go dereferences a nil `current` with a panic).
    pub(crate) fn cur(&self) -> &RoundState {
        self.current.as_ref().unwrap_or_else(|| panic!("{NIL_DEREF}: nil current round state"))
    }

    pub(crate) fn cur_mut(&mut self) -> &mut RoundState {
        self.current.as_mut().unwrap_or_else(|| panic!("{NIL_DEREF}: nil current round state"))
    }

    /// `c.valSet` (Go calls methods on a nil interface with a panic).
    pub(crate) fn vs(&self) -> &ValidatorSet {
        self.val_set.as_ref().unwrap_or_else(|| panic!("{NIL_DEREF}: nil validator set"))
    }

    pub(crate) fn rcs_mut(&mut self) -> &mut RoundChangeSet {
        self.round_change_set.as_mut().unwrap_or_else(|| panic!("{NIL_DEREF}: nil round change set"))
    }

    /// Go `currentView`.
    pub(crate) fn current_view(&self) -> View {
        let cur = self.cur();
        View { sequence: cur.sequence(), round: cur.round() }
    }
}

/// The low 64 bits (Go `big.Int.Uint64`).
pub(crate) fn low_u64(v: &U256) -> u64 {
    v.as_limbs()[0]
}

/// Go `big.Int.Int64` (the low 64 bits as a signed integer).
pub(crate) fn low_i64(v: &U256) -> i64 {
    v.as_limbs()[0] as i64
}

/// Go `New`: creates an Istanbul consensus core.
pub fn new(backend: Arc<dyn Backend>, config: Arc<Config>) -> Arc<Core> {
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    let address = backend.address();
    Arc::new_cyclic(|me| Core {
        me: me.clone(),
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        config,
        address,
        backend,
        st: Mutex::new(CoreState {
            state: STATE_ACCEPT_REQUEST,
            val_set: None,
            waiting_for_round_change: false,
            validate_fn: None,
            current: None,
            round_change_set: None,
            consensus_timestamp: None,
            start_qbft_requested: false,
        }),
        backlogs: Mutex::new(HashMap::new()),
        pending_requests: Mutex::new(Prque::new()),
        timers: Mutex::new(Timers::default()),
        events: Mutex::new(None),
        handler: Mutex::new(None),
        stopped: AtomicBool::new(false),
    })
}

fn old_round_str(s: &CoreState) -> String {
    match &s.current {
        None => "-1".to_string(),
        Some(cur) => cur.round().to_string(),
    }
}

fn old_seq_str(s: &CoreState) -> String {
    match &s.current {
        None => "0".to_string(),
        Some(cur) => cur.sequence().to_string(),
    }
}

/// Go `PrepareCommittedSeal`: returns a committed seal for the given hash (the hash followed by
/// the COMMIT message code).
pub fn prepare_committed_seal(hash: &Hash) -> Vec<u8> {
    let mut buf = Vec::with_capacity(Hash::LEN + 1);
    buf.extend_from_slice(hash.as_bytes());
    buf.push(MSG_COMMIT as u8);
    buf
}

impl Core {
    /// Locks the core state (the fields Go's event loop owns).
    pub fn lock(&self) -> MutexGuard<'_, CoreState> {
        self.st.lock().unwrap()
    }

    /// Runs `f` under the state lock, then makes the `Backend.StartQBFTConsensus` call that
    /// `startNewRound` requested, outside the lock. Go calls it inside `startNewRound`, which
    /// returns right after it (as do all callers that can reach it); the backend stops this core
    /// from that call (`Stop` waits for the event loop), which must not happen while the lock
    /// is held.
    pub(crate) fn with_state<R>(&self, f: impl FnOnce(&mut CoreState) -> R) -> R {
        let (r, start_qbft) = {
            let mut s = self.lock();
            let r = f(&mut s);
            let start_qbft = std::mem::take(&mut s.start_qbft_requested);
            (r, start_qbft)
        };
        if start_qbft {
            if let Err(err) = self.backend.start_qbft_consensus() {
                // If err is returned, then QBFT consensus is started for the next block
                log::error!("Unable to start QBFT Consensus, retrying for the next block address={} error={}", self.address, err);
            }
        }
        r
    }

    /// The backend's `HasBadProposal` as the round state's callback.
    pub(crate) fn has_bad_proposal_fn(&self) -> HasBadProposalFn {
        let backend = self.backend.clone();
        Arc::new(move |h: &Hash| backend.has_bad_proposal(h))
    }

    /// Go `finalizeMessage`: sets the sender, the committed seal of a COMMIT (when there is a
    /// proposal) and the signature, and returns the encoded message.
    pub(crate) fn finalize_message(&self, s: &CoreState, msg: &mut Message) -> Result<Vec<u8>, Error> {
        // Add sender address
        msg.address = self.address;

        // Assign the CommittedSeal if it's a COMMIT message and proposal is not nil
        if msg.code == MSG_COMMIT {
            if let Some(proposal) = s.cur().proposal() {
                msg.committed_seal = Vec::new();
                let seal = prepare_committed_seal(&proposal.hash());
                // Add proof of consensus
                match self.backend.sign(&seal) {
                    Ok(sig) => msg.committed_seal = sig,
                    Err(e) => {
                        msg.committed_seal = Vec::new();
                        return Err(e);
                    }
                }
            }
        }

        // Sign message
        let data = msg.payload_no_sig();
        match self.backend.sign(&data) {
            Ok(sig) => msg.signature = sig,
            Err(e) => {
                msg.signature = Vec::new();
                return Err(e);
            }
        }

        // Convert to payload
        Ok(msg.payload())
    }

    /// Go `broadcast`.
    pub(crate) fn broadcast(&self, s: &CoreState, mut msg: Message) {
        let payload = match self.finalize_message(s, &mut msg) {
            Ok(p) => p,
            Err(err) => {
                log::error!("Failed to finalize message address={} state={} msg={} err={}", self.address, s.state, msg, err);
                return;
            }
        };

        // Broadcast payload
        if let Err(err) = self.backend.broadcast(s.vs(), msg.code, &payload) {
            log::error!("Failed to broadcast message address={} state={} msg={} err={}", self.address, s.state, msg, err);
        }
    }

    /// Go `IsProposer` on the locked state.
    pub(crate) fn is_proposer_in(&self, s: &CoreState) -> bool {
        match &s.val_set {
            None => false,
            Some(v) => v.is_proposer(&self.backend.address()),
        }
    }

    /// Go `IsProposer`.
    pub fn is_proposer(&self) -> bool {
        let s = self.lock();
        self.is_proposer_in(&s)
    }

    /// Go `IsCurrentProposal`.
    pub fn is_current_proposal(&self, block_hash: &Hash) -> bool {
        let s = self.lock();
        match &s.current {
            Some(cur) => match &cur.pending_request {
                Some(r) => r.proposal.hash() == *block_hash,
                None => false,
            },
            None => false,
        }
    }

    /// Go `commit`: delivers the proposal with the committed seals of the COMMIT messages.
    pub(crate) fn commit(&self, s: &mut CoreState) {
        self.set_state(s, STATE_COMMITTED);

        let cur = s.cur();
        if let Some(proposal) = cur.proposal() {
            let committed_seals: Vec<Vec<u8>> = cur
                .commits
                .values()
                .into_iter()
                .map(|v| {
                    // Go: make([]byte, IstanbulExtraSeal) then copy (min of both lengths).
                    let mut seal = vec![0u8; ISTANBUL_EXTRA_SEAL];
                    let n = seal.len().min(v.committed_seal.len());
                    seal[..n].copy_from_slice(&v.committed_seal[..n]);
                    seal
                })
                .collect();

            if self.backend.commit(&proposal, &committed_seals, &COMMIT_ROUND_MINUS_ONE).is_err() {
                s.cur_mut().unlock_hash(); //Unlock block when insertion fails
                self.send_next_round_change(s);
            }
        }
    }

    /// Go `startNewRound`: starts a new round. if round equals to 0, it means to starts a new
    /// sequence.
    pub(crate) fn start_new_round(&self, s: &mut CoreState, round: &U256) {
        let addr = self.address;
        log::trace!("Start new ibft round address={addr} old_round={} old_seq={}", old_round_str(s), old_seq_str(s));

        let mut round_change = false;
        // Try to get last proposal
        let (last_proposal, last_proposer) = self.backend.last_proposal();
        let last = || last_proposal.as_ref().unwrap_or_else(|| panic!("{NIL_DEREF}: nil last proposal"));
        match &s.current {
            None => log::trace!("Start to the initial round address={addr} old_round={} old_seq={}", old_round_str(s), old_seq_str(s)),
            Some(cur) if last().number() >= cur.sequence() => {
                let diff = last().number().wrapping_sub(cur.sequence());
                METRICS.sequence_meter.fetch_add(low_i64(&diff.wrapping_add(U256::from(1u64))), Ordering::Relaxed);

                if let Some(ts) = s.consensus_timestamp.take() {
                    METRICS.consensus_timer_count.fetch_add(1, Ordering::Relaxed);
                    METRICS.consensus_timer_sum_ns.fetch_add(ts.elapsed().as_nanos() as i64, Ordering::Relaxed);
                }
                log::trace!(
                    "Catch up latest proposal address={addr} old_round={} old_seq={} number={} hash={}",
                    old_round_str(s),
                    old_seq_str(s),
                    last().number_u64(),
                    last().hash()
                );
            }
            Some(cur) => {
                // Go: lastProposal.Number().Cmp(big.NewInt(c.current.Sequence().Int64()-1)) == 0
                let prev = low_i64(&cur.sequence()).wrapping_sub(1);
                if prev >= 0 && last().number() == U256::from(prev as u64) {
                    if *round == U256::ZERO {
                        // same seq and round, don't need to start new round
                        return;
                    } else if *round < cur.round() {
                        log::warn!(
                            "New round should not be smaller than current round address={addr} old_round={} old_seq={} seq={} new_round={} old_round={}",
                            old_round_str(s),
                            old_seq_str(s),
                            low_i64(&last().number()),
                            round,
                            cur.round()
                        );
                        return;
                    }
                    round_change = true;
                } else {
                    log::warn!(
                        "New sequence should be larger than current sequence address={addr} old_round={} old_seq={} new_seq={}",
                        old_round_str(s),
                        old_seq_str(s),
                        low_i64(&last().number())
                    );
                    return;
                }
            }
        }

        let new_view = if round_change {
            View { sequence: s.cur().sequence(), round: *round }
        } else {
            let lp = last().clone();
            s.val_set = Some(self.backend.validators(&lp));
            View { sequence: lp.number().wrapping_add(U256::from(1u64)), round: U256::ZERO }
        };

        // If new round is 0, then check if qbftConsensus needs to be enabled
        if low_u64(round) == 0 && self.backend.is_qbft_consensus_at(&new_view.sequence) {
            log::trace!("Starting qbft consensus as qbftBlock has passed address={addr}");
            // Go calls c.backend.StartQBFTConsensus() here and returns; the call is made by
            // the lock holder once the state lock is released (Core::with_state).
            s.start_qbft_requested = true;
            return;
        }

        let val_set = s.vs().clone();
        // Clear invalid ROUND CHANGE messages
        s.round_change_set = Some(RoundChangeSet::new(val_set.clone()));
        // New snapshot for new round
        self.update_round_state(s, &new_view, &val_set, round_change);
        // Calculate new proposer
        val_set.calc_proposer(&last_proposer, low_u64(&new_view.round));
        s.waiting_for_round_change = false;
        self.set_state(s, STATE_ACCEPT_REQUEST);
        if round_change && self.is_proposer_in(s) && s.current.is_some() {
            // If it is locked, propose the old proposal
            // If we have pending request, propose pending request
            if s.cur().is_hash_locked() {
                let r = Request {
                    //c.current.Proposal would be the locked proposal by previous proposer, see updateRoundState
                    proposal: s.cur().proposal().unwrap_or_else(|| panic!("{NIL_DEREF}: nil locked proposal")),
                };
                self.send_preprepare(s, &r);
            } else if let Some(r) = s.cur().pending_request.clone() {
                self.send_preprepare(s, &r);
            }
        }
        self.new_round_change_timer(s);

        log::debug!(
            "New round address={addr} old_round={} old_seq={} old_proposer={} new_round={} new_seq={} new_proposer={} valSet={:?} size={} IsProposer={}",
            old_round_str(s),
            old_seq_str(s),
            val_set.get_proposer().map(|v| v.to_string()).unwrap_or_else(|| "<nil>".into()),
            new_view.round,
            new_view.sequence,
            val_set.get_proposer().map(|v| v.to_string()).unwrap_or_else(|| "<nil>".into()),
            val_set.list().iter().map(|v| v.address()).collect::<Vec<_>>(),
            val_set.size(),
            self.is_proposer_in(s)
        );
    }

    /// Go `catchUpRound`.
    pub(crate) fn catch_up_round(&self, s: &mut CoreState, view: &View) {
        let cur_round = s.cur().round();
        let old_seq = s.cur().sequence();
        if view.round > cur_round {
            METRICS.round_meter.fetch_add(low_i64(&view.round.wrapping_sub(cur_round)), Ordering::Relaxed);
        }
        s.waiting_for_round_change = true;

        // Need to keep block locked for round catching up
        let val_set = s.vs().clone();
        self.update_round_state(s, view, &val_set, true);
        s.rcs_mut().clear(&view.round);
        self.new_round_change_timer(s);

        log::trace!(
            "Catch up round address={} old_round={} old_seq={} new_round={} new_seq={} new_proposer={:?}",
            self.address,
            cur_round,
            old_seq,
            view.round,
            view.sequence,
            val_set
        );
    }

    /// Go `updateRoundState`: updates round state by checking if locking block is necessary.
    pub(crate) fn update_round_state(&self, s: &mut CoreState, view: &View, validator_set: &ValidatorSet, round_change: bool) {
        let hbp = Some(self.has_bad_proposal_fn());
        // Lock only if both roundChange is true and it is locked
        let next = match &s.current {
            Some(cur) if round_change => {
                if cur.is_hash_locked() {
                    new_round_state(view, validator_set, cur.get_locked_hash(), cur.preprepare.clone(), cur.pending_request.clone(), hbp)
                } else {
                    new_round_state(view, validator_set, Hash::ZERO, None, cur.pending_request.clone(), hbp)
                }
            }
            _ => new_round_state(view, validator_set, Hash::ZERO, None, None, hbp),
        };
        s.current = Some(next);
    }

    /// Go `setState`.
    pub(crate) fn set_state(&self, s: &mut CoreState, state: State) {
        if s.state != state {
            s.state = state;
        }
        if state == STATE_ACCEPT_REQUEST {
            self.process_pending_requests(s);
        }
        self.process_backlog(s);
    }

    /// Go `Address`.
    pub fn address(&self) -> Address {
        self.address
    }

    /// Go `stopFuturePreprepareTimer`.
    pub(crate) fn stop_future_preprepare_timer(&self) {
        if let Some(t) = &self.timers.lock().unwrap().future_preprepare_timer {
            t.stop();
        }
    }

    /// Go `stopTimer`.
    pub(crate) fn stop_timer(&self) {
        self.stop_future_preprepare_timer();
        if let Some(t) = &self.timers.lock().unwrap().round_change_timer {
            t.stop();
        }
    }

    /// The round change timeout of Go's `newRoundChangeTimer`: `RequestTimeout` milliseconds,
    /// plus `2^round` seconds for a round above 0, in Go's `time.Duration` (int64 nanoseconds,
    /// wrapping) arithmetic. A negative duration fires at once, as in Go.
    pub(crate) fn round_change_timeout(&self, s: &CoreState) -> Duration {
        let cur = s.cur();
        // set timeout based on the round number
        let mut timeout = (self.config.get_config(&cur.sequence()).request_timeout as i64).wrapping_mul(1_000_000);
        let round = low_u64(&cur.round());
        if round > 0 {
            // Go time.Duration(math.Pow(2, float64(round))): float64 -> int64 as compiled for
            // amd64 (CVTTSD2SQ): out of range (round >= 63) yields math.MinInt64, not a
            // saturated value.
            let p = 2f64.powf(round as f64);
            let pow = if p < 9.223372036854775807e18 { p as i64 } else { i64::MIN };
            timeout = timeout.wrapping_add(pow.wrapping_mul(1_000_000_000));
        }
        if timeout <= 0 {
            Duration::ZERO
        } else {
            Duration::from_nanos(timeout as u64)
        }
    }

    /// Go `newRoundChangeTimer`.
    pub(crate) fn new_round_change_timer(&self, s: &CoreState) {
        self.stop_timer();

        let timeout = self.round_change_timeout(s);
        let mux = self.backend.event_mux();
        let timer = Timer::after_func(timeout, move || {
            let _ = mux.post(TimeoutEvent);
        });
        self.timers.lock().unwrap().round_change_timer = Some(timer);
    }

    /// Go `checkValidatorSignature`.
    pub(crate) fn check_validator_signature(&self, val_set: Option<&ValidatorSet>, data: &[u8], sig: &[u8]) -> Result<Address, Error> {
        let val_set = val_set.unwrap_or_else(|| panic!("{NIL_DEREF}: nil validator set"));
        check_validator_signature(val_set, data, sig)
    }

    /// Go `QuorumSize`: 2F+1 before `Ceil2Nby3Block` (or with 2F+1 enabled by a transition),
    /// ceil(2N/3) from then on.
    pub(crate) fn quorum_size(&self, s: &CoreState) -> i64 {
        let seq = s.cur().sequence;
        let before_ceil_block = match &self.config.ceil2_nby3_block {
            None => true,
            Some(b) => s.current.is_some() && seq < *b,
        };
        if self.config.get_2f_plus_1_enabled(&seq) || before_ceil_block {
            log::trace!("Confirmation Formula used 2F+ 1");
            return 2 * s.vs().f() + 1;
        }
        log::trace!("Confirmation Formula used ceil(2N/3)");
        (2.0 * s.vs().size() as f64 / 3.0).ceil() as i64
    }

    /// Go `sendEvent`: sends events to mux (Go posts from a new goroutine in some places; the
    /// mux's `post` never blocks, so it is called directly).
    pub(crate) fn send_event<T: std::any::Any + Send + Sync>(&self, ev: T) {
        let _ = self.backend.event_mux().post(ev);
    }
}

impl crate::backend::Core for Core {
    fn start(&self) -> Result<(), Error> {
        Core::start(self)
    }

    fn stop(&self) -> Result<(), Error> {
        Core::stop(self)
    }

    fn is_proposer(&self) -> bool {
        Core::is_proposer(self)
    }

    fn is_current_proposal(&self, block_hash: &Hash) -> bool {
        Core::is_current_proposal(self, block_hash)
    }
}
