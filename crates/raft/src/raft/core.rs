//! `raft/raft.go`: the raft state machine.

use super::log::RaftLog;
use super::progress::{Progress, ProgressState};
use super::read_only::{ReadOnly, ReadOnlyOption, ReadState};
use super::storage::Storage;
use super::util::vote_resp_msg_type;
use super::{RaftError, NO_LIMIT};
use crate::pb::{ConfChangeType, ConfState, Entry, EntryType, HardState, Message, MessageType, Snapshot};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// `None` is a placeholder node ID used when there is no leader.
pub const NONE: u64 = 0;

/// `StateType` represents the role of a node in a cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateType {
    Follower,
    Candidate,
    Leader,
    PreCandidate,
}

impl fmt::Display for StateType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            StateType::Follower => "StateFollower",
            StateType::Candidate => "StateCandidate",
            StateType::Leader => "StateLeader",
            StateType::PreCandidate => "StatePreCandidate",
        };
        write!(f, "{}", s)
    }
}

/// `CampaignType`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CampaignType {
    PreElection,
    Election,
    Transfer,
}

impl CampaignType {
    fn as_str(&self) -> &'static str {
        match self {
            CampaignType::PreElection => "CampaignPreElection",
            CampaignType::Election => "CampaignElection",
            CampaignType::Transfer => "CampaignTransfer",
        }
    }
}

/// `SoftState` provides state that is useful for logging and debugging; it is volatile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftState {
    pub lead: u64,
    pub raft_state: StateType,
}

/// `Config` contains the parameters to start a raft.
#[derive(Clone)]
pub struct Config {
    /// The identity of the local raft. It cannot be 0.
    pub id: u64,
    #[doc(hidden)]
    pub peers: Vec<u64>,
    #[doc(hidden)]
    pub learners: Vec<u64>,
    /// Number of `tick` invocations that must pass between elections.
    pub election_tick: usize,
    /// Number of `tick` invocations that must pass between heartbeats.
    pub heartbeat_tick: usize,
    pub storage: Arc<dyn Storage>,
    /// The last applied index; only set when restarting.
    pub applied: u64,
    /// Limits the max size of each append message (0: at most one entry per message).
    pub max_size_per_msg: u64,
    /// Limits the max number of in-flight append messages during optimistic replication.
    pub max_inflight_msgs: usize,
    /// Leader steps down when quorum is not active for an election timeout.
    pub check_quorum: bool,
    /// Enables the pre-vote algorithm.
    pub pre_vote: bool,
    pub read_only_option: ReadOnlyOption,
    /// Disables proposal forwarding from followers to the leader.
    pub disable_proposal_forwarding: bool,
    /// Test hook: when set, the randomized election timeout is drawn from a deterministic
    /// function of (seed, id, term, last log index) instead of the random source, so a timer
    /// driven scenario can be replayed against Go (see `tests/raft_sim.rs`).
    pub timeout_seed: Option<u64>,
}

impl Config {
    pub fn new(id: u64, election_tick: usize, heartbeat_tick: usize, storage: Arc<dyn Storage>) -> Config {
        Config {
            id,
            peers: Vec::new(),
            learners: Vec::new(),
            election_tick,
            heartbeat_tick,
            storage,
            applied: 0,
            max_size_per_msg: 0,
            max_inflight_msgs: 256,
            check_quorum: false,
            pre_vote: false,
            read_only_option: ReadOnlyOption::Safe,
            disable_proposal_forwarding: false,
            timeout_seed: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.id == NONE {
            return Err("cannot use none as id".into());
        }
        if self.heartbeat_tick == 0 {
            return Err("heartbeat tick must be greater than 0".into());
        }
        if self.election_tick <= self.heartbeat_tick {
            return Err("election tick must be greater than heartbeat tick".into());
        }
        if self.max_inflight_msgs == 0 {
            return Err("max inflight messages must be greater than 0".into());
        }
        if self.read_only_option == ReadOnlyOption::LeaseBased && !self.check_quorum {
            return Err("CheckQuorum must be enabled when ReadOnlyOption is ReadOnlyLeaseBased".into());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// randomness: `lockedRand` seeded from the clock; tests can reseed

static RAND_STATE: AtomicU64 = AtomicU64::new(0);

/// Seeds the election timeout randomisation (tests); 0 re-seeds from the clock.
pub fn seed_rand(seed: u64) {
    let s = if seed == 0 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15)
            ^ ((std::process::id() as u64) << 32)
    } else {
        seed
    };
    RAND_STATE.store(s | 1, Ordering::Relaxed);
}

fn rand_intn(n: usize) -> usize {
    if RAND_STATE.load(Ordering::Relaxed) == 0 {
        seed_rand(0);
    }
    // splitmix64 step on an atomic counter: safe from any thread
    let x = RAND_STATE.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed).wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z % n as u64) as usize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tick {
    Election,
    Heartbeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepFn {
    Follower,
    Candidate,
    Leader,
}

pub struct Raft {
    pub id: u64,
    pub term: u64,
    pub vote: u64,
    pub read_states: Vec<ReadState>,
    /// the log
    pub raft_log: RaftLog,
    max_inflight: usize,
    max_msg_size: u64,
    pub prs: BTreeMap<u64, Progress>,
    pub learner_prs: BTreeMap<u64, Progress>,
    pub state: StateType,
    /// is_learner is true if the local raft node is a learner.
    pub is_learner: bool,
    pub votes: BTreeMap<u64, bool>,
    pub msgs: Vec<Message>,
    /// the leader id
    pub lead: u64,
    /// leadTransferee is id of the leader transfer target when its value is not zero.
    pub lead_transferee: u64,
    /// New configuration is ignored if there exists unapplied configuration.
    pub pending_conf: bool,
    pub read_only: ReadOnly,
    /// number of ticks since it reached last electionTimeout when it is leader or candidate;
    /// number of ticks since it reached last electionTimeout or received a valid message from
    /// current leader when it is a follower.
    pub election_elapsed: usize,
    /// number of ticks since it reached last heartbeatTimeout (leader only)
    pub heartbeat_elapsed: usize,
    pub check_quorum: bool,
    pub pre_vote: bool,
    pub heartbeat_timeout: usize,
    pub election_timeout: usize,
    /// randomizedElectionTimeout is a random number between [electionTimeout, 2*electionTimeout-1]
    pub randomized_election_timeout: usize,
    pub disable_proposal_forwarding: bool,
    timeout_seed: Option<u64>,
    tick: Tick,
    step: StepFn,
}

fn num_of_pending_conf(ents: &[Entry]) -> usize {
    ents.iter().filter(|e| e.typ == EntryType::EntryConfChange).count()
}

impl Raft {
    /// `newRaft`
    pub fn new(c: &Config) -> Raft {
        if let Err(e) = c.validate() {
            panic!("{}", e);
        }
        let raft_log = RaftLog::new(c.storage.clone());
        let (hs, cs) = c.storage.initial_state().unwrap_or_else(|e| panic!("{}", e));
        log::info!("newRaft storage hardState {:?} confState {:?}", hs, cs);
        let mut peers = c.peers.clone();
        let mut learners = c.learners.clone();
        log::info!("newRaft config.peers {:?} config.learners {:?}", cs.nodes, cs.learners);
        if !cs.nodes.is_empty() || !cs.learners.is_empty() {
            if !peers.is_empty() || !learners.is_empty() {
                // TODO(bdarnell): the peers argument is always nil except in tests; the argument
                // should be removed and these tests should be updated to specify their nodes
                // through a snapshot.
                panic!("cannot specify both newRaft(peers, learners) and ConfState.(Nodes, Learners)");
            }
            peers = cs.nodes.clone();
            learners = cs.learners.clone();
        }
        let mut r = Raft {
            id: c.id,
            term: 0,
            vote: 0,
            read_states: Vec::new(),
            raft_log,
            max_inflight: c.max_inflight_msgs,
            max_msg_size: c.max_size_per_msg,
            prs: BTreeMap::new(),
            learner_prs: BTreeMap::new(),
            state: StateType::Follower,
            is_learner: false,
            votes: BTreeMap::new(),
            msgs: Vec::new(),
            lead: NONE,
            lead_transferee: NONE,
            pending_conf: false,
            read_only: ReadOnly::new(c.read_only_option),
            election_elapsed: 0,
            heartbeat_elapsed: 0,
            check_quorum: c.check_quorum,
            pre_vote: c.pre_vote,
            heartbeat_timeout: c.heartbeat_tick,
            election_timeout: c.election_tick,
            randomized_election_timeout: 0,
            disable_proposal_forwarding: c.disable_proposal_forwarding,
            timeout_seed: c.timeout_seed,
            tick: Tick::Election,
            step: StepFn::Follower,
        };
        for p in &peers {
            r.prs.insert(*p, Progress::new(1, 0, r.max_inflight, false));
        }
        for p in &learners {
            if r.prs.contains_key(p) {
                panic!("node {:x} is in both learner and peer list", p);
            }
            r.learner_prs.insert(*p, Progress::new(1, 0, r.max_inflight, true));
            if r.id == *p {
                r.is_learner = true;
                log::info!("raft {} is a learner", r.id);
            }
        }
        if hs != HardState::default() {
            r.load_state(hs);
        }
        if c.applied > 0 {
            r.raft_log.applied_to(c.applied);
        }
        r.become_follower(r.term, NONE);
        let nodes: Vec<String> = r.nodes().iter().map(|n| format!("{:x}", n)).collect();
        log::info!(
            "newRaft {:x} learner: {} [peers: [{}], term: {}, commit: {}, applied: {}, lastindex: {}, lastterm: {}]",
            r.id,
            r.is_learner,
            nodes.join(","),
            r.term,
            r.raft_log.committed,
            r.raft_log.applied,
            r.raft_log.last_index(),
            r.raft_log.last_term()
        );
        r
    }

    pub fn has_leader(&self) -> bool {
        self.lead != NONE
    }

    pub fn soft_state(&self) -> SoftState {
        SoftState { lead: self.lead, raft_state: self.state }
    }

    pub fn hard_state(&self) -> HardState {
        HardState { term: self.term, vote: self.vote, commit: self.raft_log.committed }
    }

    pub fn quorum(&self) -> usize {
        self.prs.len() / 2 + 1
    }

    pub fn nodes(&self) -> Vec<u64> {
        let mut nodes: Vec<u64> = self.prs.keys().chain(self.learner_prs.keys()).copied().collect();
        nodes.sort_unstable();
        nodes
    }

    pub fn voters(&self) -> Vec<u64> {
        self.prs.keys().copied().collect()
    }

    pub fn learners(&self) -> Vec<u64> {
        self.learner_prs.keys().copied().collect()
    }

    /// `send` schedules persisting state to a stable storage and AFTER that sending the message
    /// (as part of next Ready message processing).
    fn send(&mut self, mut m: Message) {
        m.from = self.id;
        if m.typ == MessageType::MsgVote
            || m.typ == MessageType::MsgVoteResp
            || m.typ == MessageType::MsgPreVote
            || m.typ == MessageType::MsgPreVoteResp
        {
            if m.term == 0 {
                // All {pre-,}campaign messages need to have the term set when sending.
                panic!("term should be set when sending {}", m.typ);
            }
        } else {
            if m.term != 0 {
                panic!("term should not be set when sending {} (was {})", m.typ, m.term);
            }
            // do not attach term to MsgProp, MsgReadIndex
            if m.typ != MessageType::MsgProp && m.typ != MessageType::MsgReadIndex {
                m.term = self.term;
            }
        }
        self.msgs.push(m);
    }

    pub fn get_progress(&self, id: u64) -> Option<&Progress> {
        self.prs.get(&id).or_else(|| self.learner_prs.get(&id))
    }

    fn get_progress_mut(&mut self, id: u64) -> Option<&mut Progress> {
        if self.prs.contains_key(&id) {
            self.prs.get_mut(&id)
        } else {
            self.learner_prs.get_mut(&id)
        }
    }

    /// `sendAppend` sends RPC, with entries to the given peer.
    fn send_append(&mut self, to: u64) {
        let (paused, next, recent_active) = {
            let pr = self.get_progress(to).expect("progress");
            (pr.is_paused(), pr.next, pr.recent_active)
        };
        if paused {
            return;
        }
        let mut m = Message { to, ..Default::default() };
        let term = self.raft_log.term(next - 1);
        let ents = self.raft_log.entries(next, self.max_msg_size);
        if term.is_err() || ents.is_err() {
            // send snapshot if we failed to get term or entries
            if !recent_active {
                log::debug!("ignore sending snapshot to {:x} since it is not recently active", to);
                return;
            }
            m.typ = MessageType::MsgSnap;
            let snapshot = match self.raft_log.snapshot() {
                Ok(s) => s,
                Err(RaftError::SnapshotTemporarilyUnavailable) => {
                    log::debug!(
                        "{:x} failed to send snapshot to {:x} because snapshot is temporarily unavailable",
                        self.id,
                        to
                    );
                    return;
                }
                Err(e) => panic!("{}", e),
            };
            if snapshot.metadata.index == 0 {
                panic!("need non-empty snapshot");
            }
            let (sindex, sterm) = (snapshot.metadata.index, snapshot.metadata.term);
            m.snapshot = snapshot;
            log::debug!(
                "{:x} [firstindex: {}, commit: {}] sent snapshot[index: {}, term: {}] to {:x}",
                self.id,
                self.raft_log.first_index(),
                self.raft_log.committed,
                sindex,
                sterm,
                to
            );
            let pr = self.get_progress_mut(to).unwrap();
            pr.become_snapshot(sindex);
            log::debug!("{:x} paused sending replication messages to {:x} [{}]", self.id, to, self.get_progress(to).unwrap());
        } else {
            m.typ = MessageType::MsgApp;
            m.index = next - 1;
            m.log_term = term.unwrap();
            m.entries = ents.unwrap();
            m.commit = self.raft_log.committed;
            let n = m.entries.len();
            if n != 0 {
                let id = self.id;
                let last = m.entries[n - 1].index;
                let pr = self.get_progress_mut(to).unwrap();
                match pr.state {
                    // optimistically increase the next when in ProgressStateReplicate
                    ProgressState::Replicate => {
                        pr.optimistic_update(last);
                        pr.ins.add(last);
                    }
                    ProgressState::Probe => pr.pause(),
                    s => panic!("{:x} is sending append in unhandled state {}", id, s),
                }
            }
        }
        self.send(m);
    }

    /// `sendHeartbeat` sends a heartbeat RPC to the given peer.
    fn send_heartbeat(&mut self, to: u64, ctx: Option<Vec<u8>>) {
        // Attach the commit as min(to.matched, r.committed). When the leader sends out
        // heartbeat message, the receiver(follower) might not be matched with the leader or it
        // might not have all the committed entries.
        let commit = self.get_progress(to).unwrap().matched.min(self.raft_log.committed);
        let m = Message { to, typ: MessageType::MsgHeartbeat, commit, context: ctx, ..Default::default() };
        self.send(m);
    }

    fn all_progress_ids(&self) -> Vec<u64> {
        // forEachProgress visits voters first and then learners; ids are disjoint
        self.prs.keys().chain(self.learner_prs.keys()).copied().collect()
    }

    /// `bcastAppend` sends RPC, with entries to all peers that are not up-to-date.
    fn bcast_append(&mut self) {
        for id in self.all_progress_ids() {
            if id == self.id {
                continue;
            }
            self.send_append(id);
        }
    }

    /// `bcastHeartbeat` sends RPC, without entries to all the peers.
    fn bcast_heartbeat(&mut self) {
        let last_ctx = self.read_only.last_pending_request_ctx();
        if last_ctx.is_empty() {
            self.bcast_heartbeat_with_ctx(None);
        } else {
            self.bcast_heartbeat_with_ctx(Some(last_ctx));
        }
    }

    fn bcast_heartbeat_with_ctx(&mut self, ctx: Option<Vec<u8>>) {
        for id in self.all_progress_ids() {
            if id == self.id {
                continue;
            }
            self.send_heartbeat(id, ctx.clone());
        }
    }

    /// `maybeCommit` attempts to advance the commit index. Returns true if the commit index
    /// changed (in which case the caller should call `bcast_append`).
    fn maybe_commit(&mut self) -> bool {
        let mut mis: Vec<u64> = self.prs.values().map(|p| p.matched).collect();
        mis.sort_unstable_by(|a, b| b.cmp(a));
        let mci = mis[self.quorum() - 1];
        let term = self.term;
        self.raft_log.maybe_commit(mci, term)
    }

    fn reset(&mut self, term: u64) {
        if self.term != term {
            self.term = term;
            self.vote = NONE;
        }
        self.lead = NONE;
        self.election_elapsed = 0;
        self.heartbeat_elapsed = 0;
        self.reset_randomized_election_timeout();
        self.abort_leader_transfer();
        self.votes = BTreeMap::new();
        let last = self.raft_log.last_index();
        let (id, max_inflight) = (self.id, self.max_inflight);
        for (pid, pr) in self.prs.iter_mut().chain(self.learner_prs.iter_mut()) {
            *pr = Progress::new(last + 1, 0, max_inflight, pr.is_learner);
            if *pid == id {
                pr.matched = last;
            }
        }
        self.pending_conf = false;
        self.read_only = ReadOnly::new(self.read_only.option);
    }

    fn append_entry(&mut self, mut es: Vec<Entry>) {
        let li = self.raft_log.last_index();
        for (i, e) in es.iter_mut().enumerate() {
            e.term = self.term;
            e.index = li + 1 + i as u64;
        }
        self.raft_log.append(&es);
        let last = self.raft_log.last_index();
        let id = self.id;
        self.get_progress_mut(id).expect("self progress").maybe_update(last);
        // Regardless of maybeCommit's return, our caller will call bcastAppend.
        self.maybe_commit();
    }

    /// `tickElection` is run by followers and candidates after electionTimeout.
    fn tick_election(&mut self) {
        self.election_elapsed += 1;
        if self.promotable() && self.past_election_timeout() {
            self.election_elapsed = 0;
            let _ = self.step(Message { from: self.id, typ: MessageType::MsgHup, ..Default::default() });
        }
    }

    /// `tickHeartbeat` is run by leaders to send a MsgBeat after heartbeatTimeout.
    fn tick_heartbeat(&mut self) {
        self.heartbeat_elapsed += 1;
        self.election_elapsed += 1;
        if self.election_elapsed >= self.election_timeout {
            self.election_elapsed = 0;
            if self.check_quorum {
                let _ = self.step(Message { from: self.id, typ: MessageType::MsgCheckQuorum, ..Default::default() });
            }
            // If current leader cannot transfer leadership in electionTimeout, it becomes
            // leader again.
            if self.state == StateType::Leader && self.lead_transferee != NONE {
                self.abort_leader_transfer();
            }
        }
        if self.state != StateType::Leader {
            return;
        }
        if self.heartbeat_elapsed >= self.heartbeat_timeout {
            self.heartbeat_elapsed = 0;
            let _ = self.step(Message { from: self.id, typ: MessageType::MsgBeat, ..Default::default() });
        }
    }

    /// Advances the internal logical clock by a single tick.
    pub fn do_tick(&mut self) {
        match self.tick {
            Tick::Election => self.tick_election(),
            Tick::Heartbeat => self.tick_heartbeat(),
        }
    }

    pub fn become_follower(&mut self, term: u64, lead: u64) {
        self.step = StepFn::Follower;
        self.reset(term);
        self.tick = Tick::Election;
        self.lead = lead;
        self.state = StateType::Follower;
        log::info!("{:x} became follower at term {}", self.id, self.term);
    }

    pub fn become_candidate(&mut self) {
        // TODO(xiangli) remove the panic when the raft implementation is stable
        if self.state == StateType::Leader {
            panic!("invalid transition [leader -> candidate]");
        }
        self.step = StepFn::Candidate;
        self.reset(self.term + 1);
        self.tick = Tick::Election;
        self.vote = self.id;
        self.state = StateType::Candidate;
        log::info!("{:x} became candidate at term {}", self.id, self.term);
    }

    pub fn become_pre_candidate(&mut self) {
        // TODO(xiangli) remove the panic when the raft implementation is stable
        if self.state == StateType::Leader {
            panic!("invalid transition [leader -> pre-candidate]");
        }
        // Becoming a pre-candidate changes our step functions and state, but doesn't change
        // anything else. In particular it does not increase r.Term or change r.Vote.
        self.step = StepFn::Candidate;
        self.votes = BTreeMap::new();
        self.tick = Tick::Election;
        self.state = StateType::PreCandidate;
        log::info!("{:x} became pre-candidate at term {}", self.id, self.term);
    }

    pub fn become_leader(&mut self) {
        // TODO(xiangli) remove the panic when the raft implementation is stable
        if self.state == StateType::Follower {
            panic!("invalid transition [follower -> leader]");
        }
        self.step = StepFn::Leader;
        self.reset(self.term);
        self.tick = Tick::Heartbeat;
        self.lead = self.id;
        self.state = StateType::Leader;
        let ents = self
            .raft_log
            .entries(self.raft_log.committed + 1, NO_LIMIT)
            .unwrap_or_else(|e| panic!("unexpected error getting uncommitted entries ({})", e));
        let nconf = num_of_pending_conf(&ents);
        if nconf > 1 {
            panic!("unexpected multiple uncommitted config entry");
        }
        if nconf == 1 {
            self.pending_conf = true;
        }
        self.append_entry(vec![Entry { data: None, ..Default::default() }]);
        log::info!("{:x} became leader at term {}", self.id, self.term);
    }

    fn campaign(&mut self, t: CampaignType) {
        let (term, vote_msg);
        if t == CampaignType::PreElection {
            self.become_pre_candidate();
            vote_msg = MessageType::MsgPreVote;
            // PreVote RPCs are sent for the next term before we've incremented r.Term.
            term = self.term + 1;
        } else {
            self.become_candidate();
            vote_msg = MessageType::MsgVote;
            term = self.term;
        }
        let id = self.id;
        if self.quorum() == self.poll(id, vote_resp_msg_type(vote_msg), true) {
            // We won the election after voting for ourselves (which must mean that this is a
            // single-node cluster). Advance to the next state.
            if t == CampaignType::PreElection {
                self.campaign(CampaignType::Election);
            } else {
                self.become_leader();
            }
            return;
        }
        let ids: Vec<u64> = self.prs.keys().copied().collect();
        for pid in ids {
            if pid == self.id {
                continue;
            }
            log::info!(
                "{:x} [logterm: {}, index: {}] sent {} request to {:x} at term {}",
                self.id,
                self.raft_log.last_term(),
                self.raft_log.last_index(),
                vote_msg,
                pid,
                self.term
            );
            let ctx = if t == CampaignType::Transfer { Some(t.as_str().as_bytes().to_vec()) } else { None };
            let (li, lt) = (self.raft_log.last_index(), self.raft_log.last_term());
            self.send(Message { term, to: pid, typ: vote_msg, index: li, log_term: lt, context: ctx, ..Default::default() });
        }
    }

    fn poll(&mut self, id: u64, t: MessageType, v: bool) -> usize {
        if v {
            log::info!("{:x} received {} from {:x} at term {}", self.id, t, id, self.term);
        } else {
            log::info!("{:x} received {} rejection from {:x} at term {}", self.id, t, id, self.term);
        }
        self.votes.entry(id).or_insert(v);
        self.votes.values().filter(|v| **v).count()
    }

    /// `Step`: handles a message.
    pub fn step(&mut self, mut m: Message) -> Result<(), RaftError> {
        // Handle the message term, which may result in our stepping down to a follower.
        if m.term == 0 {
            // local message
        } else if m.term > self.term {
            if m.typ == MessageType::MsgVote || m.typ == MessageType::MsgPreVote {
                let force = m.context.as_deref() == Some(CampaignType::Transfer.as_str().as_bytes());
                let in_lease = self.check_quorum && self.lead != NONE && self.election_elapsed < self.election_timeout;
                if !force && in_lease {
                    // If a server receives a RequestVote request within the minimum election
                    // timeout of hearing from a current leader, it does not update its term or
                    // grant its vote
                    log::info!(
                        "{:x} [logterm: {}, index: {}, vote: {:x}] ignored {} from {:x} [logterm: {}, index: {}] at term {}: lease is not expired (remaining ticks: {})",
                        self.id, self.raft_log.last_term(), self.raft_log.last_index(), self.vote, m.typ, m.from,
                        m.log_term, m.index, self.term, self.election_timeout - self.election_elapsed
                    );
                    return Ok(());
                }
            }
            if m.typ == MessageType::MsgPreVote {
                // Never change our term in response to a PreVote
            } else if m.typ == MessageType::MsgPreVoteResp && !m.reject {
                // We send pre-vote requests with a term in our future. If the pre-vote is
                // granted, we will increment our term when we get a quorum. If it is not, the
                // term comes from the node that rejected our vote so we should become a
                // follower at the new term.
            } else {
                log::info!(
                    "{:x} [term: {}] received a {} message with higher term from {:x} [term: {}]",
                    self.id, self.term, m.typ, m.from, m.term
                );
                if m.typ == MessageType::MsgApp || m.typ == MessageType::MsgHeartbeat || m.typ == MessageType::MsgSnap {
                    self.become_follower(m.term, m.from);
                } else {
                    self.become_follower(m.term, NONE);
                }
            }
        } else if m.term < self.term {
            if self.check_quorum && (m.typ == MessageType::MsgHeartbeat || m.typ == MessageType::MsgApp) {
                // We have received messages from a leader at a lower term. It is possible that
                // these messages were simply delayed in the network, but this could also mean
                // that this node has advanced its term number during a network partition, and
                // it is now unable to either win an election or to rejoin the majority on the
                // old term. Send an empty MsgAppResp to the sender to bump its term.
                self.send(Message { to: m.from, typ: MessageType::MsgAppResp, ..Default::default() });
            } else {
                // ignore other cases
                log::info!(
                    "{:x} [term: {}] ignored a {} message with lower term from {:x} [term: {}]",
                    self.id, self.term, m.typ, m.from, m.term
                );
            }
            return Ok(());
        }

        match m.typ {
            MessageType::MsgHup => {
                if self.state != StateType::Leader {
                    let ents = self
                        .raft_log
                        .slice(self.raft_log.applied + 1, self.raft_log.committed + 1, NO_LIMIT)
                        .unwrap_or_else(|e| panic!("unexpected error getting unapplied entries ({})", e));
                    let n = num_of_pending_conf(&ents);
                    if n != 0 && self.raft_log.committed > self.raft_log.applied {
                        log::warn!(
                            "{:x} cannot campaign at term {} since there are still {} pending configuration changes to apply",
                            self.id, self.term, n
                        );
                        return Ok(());
                    }
                    log::info!("{:x} is starting a new election at term {}", self.id, self.term);
                    if self.pre_vote {
                        self.campaign(CampaignType::PreElection);
                    } else {
                        self.campaign(CampaignType::Election);
                    }
                } else {
                    log::debug!("{:x} ignoring MsgHup because already leader", self.id);
                }
            }
            MessageType::MsgVote | MessageType::MsgPreVote => {
                if self.is_learner {
                    // TODO: learner may need to vote, in case of node down when confchange.
                    log::info!(
                        "{:x} [logterm: {}, index: {}, vote: {:x}] ignored {} from {:x} [logterm: {}, index: {}] at term {}: learner can not vote",
                        self.id, self.raft_log.last_term(), self.raft_log.last_index(), self.vote, m.typ, m.from,
                        m.log_term, m.index, self.term
                    );
                    return Ok(());
                }
                // The m.Term > r.Term clause is for MsgPreVote. For MsgVote m.Term should
                // always equal r.Term.
                if (self.vote == NONE || m.term > self.term || self.vote == m.from) && self.raft_log.is_up_to_date(m.index, m.log_term) {
                    log::info!(
                        "{:x} [logterm: {}, index: {}, vote: {:x}] cast {} for {:x} [logterm: {}, index: {}] at term {}",
                        self.id, self.raft_log.last_term(), self.raft_log.last_index(), self.vote, m.typ, m.from,
                        m.log_term, m.index, self.term
                    );
                    // When responding to Msg{Pre,}Vote messages we include the term from the
                    // message, not the local term.
                    self.send(Message { to: m.from, term: m.term, typ: vote_resp_msg_type(m.typ), ..Default::default() });
                    if m.typ == MessageType::MsgVote {
                        // Only record real votes.
                        self.election_elapsed = 0;
                        self.vote = m.from;
                    }
                } else {
                    log::info!(
                        "{:x} [logterm: {}, index: {}, vote: {:x}] rejected {} from {:x} [logterm: {}, index: {}] at term {}",
                        self.id, self.raft_log.last_term(), self.raft_log.last_index(), self.vote, m.typ, m.from,
                        m.log_term, m.index, self.term
                    );
                    self.send(Message { to: m.from, term: self.term, typ: vote_resp_msg_type(m.typ), reject: true, ..Default::default() });
                }
            }
            _ => {
                let step = self.step;
                let r = match step {
                    StepFn::Follower => self.step_follower(m),
                    StepFn::Candidate => self.step_candidate(m),
                    StepFn::Leader => self.step_leader(&mut m),
                };
                r?;
            }
        }
        Ok(())
    }

    fn step_leader(&mut self, m: &mut Message) -> Result<(), RaftError> {
        // These message types do not require any progress for m.From.
        match m.typ {
            MessageType::MsgBeat => {
                self.bcast_heartbeat();
                return Ok(());
            }
            MessageType::MsgCheckQuorum => {
                if !self.check_quorum_active() {
                    log::warn!("{:x} stepped down to follower since quorum is not active", self.id);
                    self.become_follower(self.term, NONE);
                }
                return Ok(());
            }
            MessageType::MsgProp => {
                if m.entries.is_empty() {
                    panic!("{:x} stepped empty MsgProp", self.id);
                }
                if !self.prs.contains_key(&self.id) {
                    // If we are not currently a member of the range (i.e. this node was removed
                    // from the configuration while serving as leader), drop any new proposals.
                    return Err(RaftError::ProposalDropped);
                }
                if self.lead_transferee != NONE {
                    log::debug!(
                        "{:x} [term {}] transfer leadership to {:x} is in progress; dropping proposal",
                        self.id, self.term, self.lead_transferee
                    );
                    return Err(RaftError::ProposalDropped);
                }
                for e in m.entries.iter_mut() {
                    if e.typ == EntryType::EntryConfChange {
                        if self.pending_conf {
                            log::info!("propose conf {:?} ignored since pending unapplied configuration", e);
                            *e = Entry { typ: EntryType::EntryNormal, ..Default::default() };
                        }
                        self.pending_conf = true;
                    }
                }
                let ents = std::mem::take(&mut m.entries);
                self.append_entry(ents);
                self.bcast_append();
                return Ok(());
            }
            MessageType::MsgReadIndex => {
                if self.quorum() > 1 {
                    if self.raft_log.zero_term_on_err_compacted(self.raft_log.term(self.raft_log.committed)) != self.term {
                        // Reject read only request when this leader has not committed any log
                        // entry at its term.
                        return Ok(());
                    }
                    // thinking: use an interally defined context instead of the user given
                    // context. We can express this in terms of the term and index instead of
                    // a user-supplied value.
                    match self.read_only.option {
                        ReadOnlyOption::Safe => {
                            let committed = self.raft_log.committed;
                            let ctx = m.entries[0].data.clone();
                            self.read_only.add_request(committed, m.clone());
                            self.bcast_heartbeat_with_ctx(ctx);
                        }
                        ReadOnlyOption::LeaseBased => {
                            let ri = self.raft_log.committed;
                            if m.from == NONE || m.from == self.id {
                                // from local member
                                self.read_states.push(ReadState {
                                    index: self.raft_log.committed,
                                    request_ctx: m.entries[0].data.clone().unwrap_or_default(),
                                });
                            } else {
                                let entries = m.entries.clone();
                                self.send(Message { to: m.from, typ: MessageType::MsgReadIndexResp, index: ri, entries, ..Default::default() });
                            }
                        }
                    }
                } else {
                    self.read_states.push(ReadState {
                        index: self.raft_log.committed,
                        request_ctx: m.entries[0].data.clone().unwrap_or_default(),
                    });
                }
                return Ok(());
            }
            _ => {}
        }

        // All other message types require a progress for m.From (pr).
        if self.get_progress(m.from).is_none() {
            log::debug!("{:x} no progress available for {:x}", self.id, m.from);
            return Ok(());
        }
        let from = m.from;
        match m.typ {
            MessageType::MsgAppResp => {
                self.get_progress_mut(from).unwrap().recent_active = true;
                if m.reject {
                    log::debug!(
                        "{:x} received msgApp rejection(lastindex: {}) from {:x} for index {}",
                        self.id, m.reject_hint, from, m.index
                    );
                    let sid = self.id;
                    let pr = self.get_progress_mut(from).unwrap();
                    if pr.maybe_decr_to(m.index, m.reject_hint) {
                        log::debug!("{:x} decreased progress of {:x} to [{}]", sid, from, pr);
                        if pr.state == ProgressState::Replicate {
                            pr.become_probe();
                        }
                        self.send_append(from);
                    }
                } else {
                    let old_paused = self.get_progress(from).unwrap().is_paused();
                    let updated = self.get_progress_mut(from).unwrap().maybe_update(m.index);
                    if updated {
                        {
                            let sid = self.id;
                            let pr = self.get_progress_mut(from).unwrap();
                            if pr.state == ProgressState::Probe {
                                pr.become_replicate();
                            } else if pr.state == ProgressState::Snapshot && pr.need_snapshot_abort() {
                                log::debug!(
                                    "{:x} snapshot aborted, resumed sending replication messages to {:x} [{}]",
                                    sid, from, pr
                                );
                                pr.become_probe();
                            } else if pr.state == ProgressState::Replicate {
                                pr.ins.free_to(m.index);
                            }
                        }
                        if self.maybe_commit() {
                            self.bcast_append();
                        } else if old_paused {
                            // update() reset the wait state on this node. If we had delayed
                            // sending an update before, send it now.
                            self.send_append(from);
                        }
                        // Transfer leadership is in progress.
                        if from == self.lead_transferee && self.get_progress(from).unwrap().matched == self.raft_log.last_index() {
                            log::info!("{:x} sent MsgTimeoutNow to {:x} after received MsgAppResp", self.id, from);
                            self.send_timeout_now(from);
                        }
                    }
                }
            }
            MessageType::MsgHeartbeatResp => {
                {
                    let pr = self.get_progress_mut(from).unwrap();
                    pr.recent_active = true;
                    pr.resume();
                    // free one slot for the full inflights window to allow progress.
                    if pr.state == ProgressState::Replicate && pr.ins.full() {
                        pr.ins.free_first_one();
                    }
                }
                if self.get_progress(from).unwrap().matched < self.raft_log.last_index() {
                    self.send_append(from);
                }
                if self.read_only.option != ReadOnlyOption::Safe || m.context.as_deref().map_or(true, |c| c.is_empty()) {
                    return Ok(());
                }
                let ack_count = self.read_only.recv_ack(m);
                if ack_count < self.quorum() {
                    return Ok(());
                }
                let rss = self.read_only.advance(m);
                for rs in rss {
                    let req = rs.req;
                    if req.from == NONE || req.from == self.id {
                        // from local member
                        self.read_states.push(ReadState { index: rs.index, request_ctx: req.entries[0].data.clone().unwrap_or_default() });
                    } else {
                        self.send(Message {
                            to: req.from,
                            typ: MessageType::MsgReadIndexResp,
                            index: rs.index,
                            entries: req.entries,
                            ..Default::default()
                        });
                    }
                }
            }
            MessageType::MsgSnapStatus => {
                let sid = self.id;
                let pr = self.get_progress_mut(from).unwrap();
                if pr.state != ProgressState::Snapshot {
                    return Ok(());
                }
                if !m.reject {
                    pr.become_probe();
                    log::debug!("{:x} snapshot succeeded, resumed sending replication messages to {:x} [{}]", sid, from, pr);
                } else {
                    pr.snapshot_failure();
                    pr.become_probe();
                    log::debug!("{:x} snapshot failed, resumed sending replication messages to {:x} [{}]", sid, from, pr);
                }
                // If snapshot finish, wait for the msgAppResp from the remote node before
                // sending out the next msgApp. If snapshot failure, wait for a heartbeat
                // interval before next try
                pr.pause();
            }
            MessageType::MsgUnreachable => {
                // During optimistic replication, if the remote becomes unreachable, there is
                // huge probability that a MsgApp is lost.
                let sid = self.id;
                let pr = self.get_progress_mut(from).unwrap();
                if pr.state == ProgressState::Replicate {
                    pr.become_probe();
                }
                log::debug!("{:x} failed to send message to {:x} because it is unreachable [{}]", sid, from, pr);
            }
            MessageType::MsgTransferLeader => {
                if self.get_progress(from).unwrap().is_learner {
                    log::debug!("{:x} is learner. Ignored transferring leadership", self.id);
                    return Ok(());
                }
                let lead_transferee = from;
                let last_lead_transferee = self.lead_transferee;
                if last_lead_transferee != NONE {
                    if last_lead_transferee == lead_transferee {
                        log::info!(
                            "{:x} [term {}] transfer leadership to {:x} is in progress, ignores request to same node {:x}",
                            self.id, self.term, lead_transferee, lead_transferee
                        );
                        return Ok(());
                    }
                    self.abort_leader_transfer();
                    log::info!("{:x} [term {}] abort previous transferring leadership to {:x}", self.id, self.term, last_lead_transferee);
                }
                if lead_transferee == self.id {
                    log::debug!("{:x} is already leader. Ignored transferring leadership to self", self.id);
                    return Ok(());
                }
                // Transfer leadership to third party.
                log::info!("{:x} [term {}] starts to transfer leadership to {:x}", self.id, self.term, lead_transferee);
                // Transfer leadership should be finished in one electionTimeout, so reset
                // r.electionElapsed.
                self.election_elapsed = 0;
                self.lead_transferee = lead_transferee;
                if self.get_progress(from).unwrap().matched == self.raft_log.last_index() {
                    self.send_timeout_now(lead_transferee);
                    log::info!(
                        "{:x} sends MsgTimeoutNow to {:x} immediately as {:x} already has up-to-date log",
                        self.id, lead_transferee, lead_transferee
                    );
                } else {
                    self.send_append(lead_transferee);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `stepCandidate` is shared by StateCandidate and StatePreCandidate; the difference is
    /// whether they respond to MsgVoteResp or MsgPreVoteResp.
    fn step_candidate(&mut self, m: Message) -> Result<(), RaftError> {
        let my_vote_resp_type =
            if self.state == StateType::PreCandidate { MessageType::MsgPreVoteResp } else { MessageType::MsgVoteResp };
        match m.typ {
            MessageType::MsgProp => {
                log::info!("{:x} no leader at term {}; dropping proposal", self.id, self.term);
                return Err(RaftError::ProposalDropped);
            }
            MessageType::MsgApp => {
                // always m.Term == r.Term
                self.become_follower(self.term, m.from);
                self.handle_append_entries(&m);
            }
            MessageType::MsgHeartbeat => {
                self.become_follower(self.term, m.from);
                self.handle_heartbeat(&m);
            }
            MessageType::MsgSnap => {
                self.become_follower(m.term, m.from);
                self.handle_snapshot(m);
            }
            t if t == my_vote_resp_type => {
                let gr = self.poll(m.from, m.typ, !m.reject);
                log::info!(
                    "{:x} [quorum:{}] has received {} {} votes and {} vote rejections",
                    self.id, self.quorum(), gr, m.typ, self.votes.len() - gr
                );
                let q = self.quorum();
                if q == gr {
                    if self.state == StateType::PreCandidate {
                        self.campaign(CampaignType::Election);
                    } else {
                        self.become_leader();
                        self.bcast_append();
                    }
                } else if q == self.votes.len() - gr {
                    // pb.MsgPreVoteResp contains future term of pre-candidate m.Term > r.Term;
                    // reuse r.Term
                    self.become_follower(self.term, NONE);
                }
            }
            MessageType::MsgTimeoutNow => {
                log::debug!("{:x} [term {} state {}] ignored MsgTimeoutNow from {:x}", self.id, self.term, self.state, m.from);
            }
            _ => {}
        }
        Ok(())
    }

    fn step_follower(&mut self, mut m: Message) -> Result<(), RaftError> {
        match m.typ {
            MessageType::MsgProp => {
                if self.lead == NONE {
                    log::info!("{:x} no leader at term {}; dropping proposal", self.id, self.term);
                    return Err(RaftError::ProposalDropped);
                } else if self.disable_proposal_forwarding {
                    log::info!("{:x} not forwarding to leader {:x} at term {}; dropping proposal", self.id, self.lead, self.term);
                    return Err(RaftError::ProposalDropped);
                }
                m.to = self.lead;
                self.send(m);
            }
            MessageType::MsgApp => {
                self.election_elapsed = 0;
                self.lead = m.from;
                self.handle_append_entries(&m);
            }
            MessageType::MsgHeartbeat => {
                self.election_elapsed = 0;
                self.lead = m.from;
                self.handle_heartbeat(&m);
            }
            MessageType::MsgSnap => {
                self.election_elapsed = 0;
                self.lead = m.from;
                self.handle_snapshot(m);
            }
            MessageType::MsgTransferLeader => {
                if self.lead == NONE {
                    log::info!("{:x} no leader at term {}; dropping leader transfer msg", self.id, self.term);
                    return Ok(());
                }
                m.to = self.lead;
                self.send(m);
            }
            MessageType::MsgTimeoutNow => {
                if self.promotable() {
                    log::info!(
                        "{:x} [term {}] received MsgTimeoutNow from {:x} and starts an election to get leadership.",
                        self.id, self.term, m.from
                    );
                    // Leadership transfers never use pre-vote even if r.preVote is true; we know
                    // we are not recovering from a partition so there is no need for the extra
                    // round trip.
                    self.campaign(CampaignType::Transfer);
                } else {
                    log::info!("{:x} received MsgTimeoutNow from {:x} but is not promotable", self.id, m.from);
                }
            }
            MessageType::MsgReadIndex => {
                if self.lead == NONE {
                    log::info!("{:x} no leader at term {}; dropping index reading msg", self.id, self.term);
                    return Ok(());
                }
                m.to = self.lead;
                self.send(m);
            }
            MessageType::MsgReadIndexResp => {
                if m.entries.len() != 1 {
                    log::error!("{:x} invalid format of MsgReadIndexResp from {:x}, entries count: {}", self.id, m.from, m.entries.len());
                    return Ok(());
                }
                self.read_states.push(ReadState { index: m.index, request_ctx: m.entries[0].data.clone().unwrap_or_default() });
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_append_entries(&mut self, m: &Message) {
        if m.index < self.raft_log.committed {
            let committed = self.raft_log.committed;
            self.send(Message { to: m.from, typ: MessageType::MsgAppResp, index: committed, ..Default::default() });
            return;
        }
        if let Some(mlastindex) = self.raft_log.maybe_append(m.index, m.log_term, m.commit, &m.entries) {
            self.send(Message { to: m.from, typ: MessageType::MsgAppResp, index: mlastindex, ..Default::default() });
        } else {
            log::debug!(
                "{:x} [logterm: {}, index: {}] rejected msgApp [logterm: {}, index: {}] from {:x}",
                self.id,
                self.raft_log.zero_term_on_err_compacted(self.raft_log.term(m.index)),
                m.index,
                m.log_term,
                m.index,
                m.from
            );
            let hint = self.raft_log.last_index();
            self.send(Message {
                to: m.from,
                typ: MessageType::MsgAppResp,
                index: m.index,
                reject: true,
                reject_hint: hint,
                ..Default::default()
            });
        }
    }

    fn handle_heartbeat(&mut self, m: &Message) {
        self.raft_log.commit_to(m.commit);
        self.send(Message { to: m.from, typ: MessageType::MsgHeartbeatResp, context: m.context.clone(), ..Default::default() });
    }

    fn handle_snapshot(&mut self, m: Message) {
        let (sindex, sterm) = (m.snapshot.metadata.index, m.snapshot.metadata.term);
        if self.restore(m.snapshot) {
            log::info!("{:x} [commit: {}] restored snapshot [index: {}, term: {}]", self.id, self.raft_log.committed, sindex, sterm);
            let li = self.raft_log.last_index();
            self.send(Message { to: m.from, typ: MessageType::MsgAppResp, index: li, ..Default::default() });
        } else {
            log::info!("{:x} [commit: {}] ignored snapshot [index: {}, term: {}]", self.id, self.raft_log.committed, sindex, sterm);
            let c = self.raft_log.committed;
            self.send(Message { to: m.from, typ: MessageType::MsgAppResp, index: c, ..Default::default() });
        }
    }

    /// `restore` recovers the state machine from a snapshot. It restores the log and the
    /// configuration of state machine.
    fn restore(&mut self, s: Snapshot) -> bool {
        if s.metadata.index <= self.raft_log.committed {
            return false;
        }
        if self.raft_log.match_term(s.metadata.index, s.metadata.term) {
            log::info!(
                "{:x} [commit: {}, lastindex: {}, lastterm: {}] fast-forwarded commit to snapshot [index: {}, term: {}]",
                self.id, self.raft_log.committed, self.raft_log.last_index(), self.raft_log.last_term(),
                s.metadata.index, s.metadata.term
            );
            self.raft_log.commit_to(s.metadata.index);
            return false;
        }
        log::info!(
            "{:x} [commit: {}, lastindex: {}, lastterm: {}] starts to restore snapshot [index: {}, term: {}]",
            self.id, self.raft_log.committed, self.raft_log.last_index(), self.raft_log.last_term(),
            s.metadata.index, s.metadata.term
        );
        let cs = s.metadata.conf_state.clone();
        self.raft_log.restore(s);
        self.prs = BTreeMap::new();
        self.learner_prs = BTreeMap::new();
        self.restore_node(&cs.nodes, false);
        self.restore_node(&cs.learners, true);
        true
    }

    fn restore_node(&mut self, nodes: &[u64], is_learner: bool) {
        for &n in nodes {
            let (mut matched, next) = (0, self.raft_log.last_index() + 1);
            if n == self.id {
                matched = next - 1;
                self.is_learner = is_learner;
            }
            self.set_progress(n, matched, next, is_learner);
            log::info!("{:x} restored progress of {:x} [{}]", self.id, n, self.get_progress(n).unwrap());
        }
    }

    /// `promotable` indicates whether state machine can be promoted to leader, which is true
    /// when its own id is in progress list.
    pub fn promotable(&self) -> bool {
        self.prs.contains_key(&self.id)
    }

    pub fn add_node(&mut self, id: u64) {
        self.add_node_or_learner_node(id, false);
    }

    pub fn add_learner(&mut self, id: u64) {
        self.add_node_or_learner_node(id, true);
    }

    fn add_node_or_learner_node(&mut self, id: u64, is_learner: bool) {
        self.pending_conf = false;
        match self.get_progress(id) {
            None => {
                let next = self.raft_log.last_index() + 1;
                self.set_progress(id, 0, next, is_learner);
            }
            Some(pr) => {
                if is_learner && !pr.is_learner {
                    // can only change Learner to Voter
                    log::info!("{:x} ignored addLeaner: do not support changing {:x} from raft peer to learner.", self.id, id);
                    return;
                }
                if is_learner == pr.is_learner {
                    // Ignore any redundant addNode calls (which can happen because the initial
                    // bootstrapping entries are applied twice).
                    return;
                }
                // change Learner to Voter, use origin Learner progress
                let mut pr = self.learner_prs.remove(&id).unwrap();
                pr.is_learner = false;
                self.prs.insert(id, pr);
            }
        }
        if self.id == id {
            self.is_learner = is_learner;
        }
        // When a node is first added, we should mark it as recently active. Otherwise, CheckQuorum
        // may cause us to step down if it is invoked before the added node has a chance to
        // communicate with us.
        self.get_progress_mut(id).unwrap().recent_active = true;
    }

    pub fn remove_node(&mut self, id: u64) {
        self.del_progress(id);
        self.pending_conf = false;
        // do not try to commit or abort transferring if there is no nodes in the cluster.
        if self.prs.is_empty() && self.learner_prs.is_empty() {
            return;
        }
        // The quorum size is now smaller, so see if any pending entries can be committed.
        if self.maybe_commit() {
            self.bcast_append();
        }
        // If the removed node is the lead_transferee, then abort the leadership transferring.
        if self.state == StateType::Leader && self.lead_transferee == id {
            self.abort_leader_transfer();
        }
    }

    pub fn reset_pending_conf(&mut self) {
        self.pending_conf = false;
    }

    fn set_progress(&mut self, id: u64, matched: u64, next: u64, is_learner: bool) {
        if !is_learner {
            self.learner_prs.remove(&id);
            self.prs.insert(id, Progress::new(next, matched, self.max_inflight, false));
            return;
        }
        if self.prs.contains_key(&id) {
            panic!("{:x} unexpected changing from voter to learner for {:x}", self.id, id);
        }
        self.learner_prs.insert(id, Progress::new(next, matched, self.max_inflight, true));
    }

    fn del_progress(&mut self, id: u64) {
        self.prs.remove(&id);
        self.learner_prs.remove(&id);
    }

    fn load_state(&mut self, state: HardState) {
        if state.commit < self.raft_log.committed || state.commit > self.raft_log.last_index() {
            panic!(
                "{:x} state.commit {} is out of range [{}, {}]",
                self.id,
                state.commit,
                self.raft_log.committed,
                self.raft_log.last_index()
            );
        }
        self.raft_log.committed = state.commit;
        self.term = state.term;
        self.vote = state.vote;
    }

    /// `pastElectionTimeout` returns true iff r.electionElapsed is greater than or equal to the
    /// randomized election timeout in [electiontimeout, 2 * electiontimeout - 1].
    fn past_election_timeout(&self) -> bool {
        self.election_elapsed >= self.randomized_election_timeout
    }

    fn reset_randomized_election_timeout(&mut self) {
        let n = match self.timeout_seed {
            None => rand_intn(self.election_timeout),
            Some(seed) => {
                // mirrors the Go overlay used by the differential oracle (tests/oracle/overlay)
                let x = seed
                    ^ self.id.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    ^ self.term.wrapping_mul(0xbf58_476d_1ce4_e5b9)
                    ^ self.raft_log.last_index().wrapping_mul(0x94d0_49bb_1331_11eb);
                let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^= z >> 31;
                (z % self.election_timeout as u64) as usize
            }
        };
        self.randomized_election_timeout = self.election_timeout + n;
    }

    /// `checkQuorumActive` returns true if the quorum is active from the view of the local
    /// raft state machine. Otherwise, it returns false.
    fn check_quorum_active(&mut self) -> bool {
        let mut act = 0;
        let id = self.id;
        for (pid, pr) in self.prs.iter_mut().chain(self.learner_prs.iter_mut()) {
            if *pid == id {
                // self is always active
                act += 1;
                continue;
            }
            if pr.recent_active && !pr.is_learner {
                act += 1;
            }
            pr.recent_active = false;
        }
        act >= self.quorum()
    }

    fn send_timeout_now(&mut self, to: u64) {
        self.send(Message { to, typ: MessageType::MsgTimeoutNow, ..Default::default() });
    }

    fn abort_leader_transfer(&mut self) {
        self.lead_transferee = NONE;
    }

    /// Used by `Node` for `ConfChangeUpdateNode` etc.
    pub fn apply_conf_change_type(&mut self, typ: ConfChangeType, node_id: u64) {
        match typ {
            ConfChangeType::ConfChangeAddNode => self.add_node(node_id),
            ConfChangeType::ConfChangeAddLearnerNode => self.add_learner(node_id),
            ConfChangeType::ConfChangeRemoveNode => self.remove_node(node_id),
            ConfChangeType::ConfChangeUpdateNode => self.reset_pending_conf(),
            _ => panic!("unexpected conf type"),
        }
    }

    pub fn conf_state(&self) -> ConfState {
        ConfState { nodes: self.voters(), learners: self.learners(), ..Default::default() }
    }

    /// Drains the outgoing messages (the Go node sets `r.msgs = nil` after handing out a Ready).
    pub fn take_msgs(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.msgs)
    }
}
