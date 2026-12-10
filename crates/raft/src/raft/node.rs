//! `raft/node.go`: the `Node` driver. The Go implementation is a goroutine selecting over a set
//! of channels; here the same state lives behind one mutex and condition variable, with every
//! operation applying atomically exactly as one iteration of the Go `run` loop would. The
//! "top of loop" work (leader tracking, role events) is done by `Inner::refresh`.

use super::core::{Config, Raft, SoftState, NONE};
use super::read_only::ReadState;
use super::status::{get_status, Status};
use super::util::{is_local_msg, is_response_msg};
use super::RaftError;
use crate::pb::{ConfChange, ConfChangeType, ConfState, Entry, EntryType, HardState, Message, MessageType, Snapshot};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// `LEADER` / `NOT_LEADER` role events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Leader = 1,
    NotLeader = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotStatus {
    Finish,
    Failure,
}

/// `Peer` describes a member passed to `start_node`.
#[derive(Clone, Debug, Default)]
pub struct Peer {
    pub id: u64,
    pub context: Option<Vec<u8>>,
}

/// `Ready` encapsulates the entries and messages that are ready to read, be saved to stable
/// storage, committed or sent to other peers.
#[derive(Clone, Debug, Default)]
pub struct Ready {
    pub soft_state: Option<SoftState>,
    pub hard_state: HardState,
    pub read_states: Vec<ReadState>,
    pub entries: Vec<Entry>,
    pub snapshot: Snapshot,
    pub committed_entries: Vec<Entry>,
    pub messages: Vec<Message>,
    pub must_sync: bool,
}

impl Ready {
    pub fn contains_updates(&self) -> bool {
        self.soft_state.is_some()
            || !is_empty_hard_state(&self.hard_state)
            || self.snapshot.metadata.index != 0
            || !self.entries.is_empty()
            || !self.committed_entries.is_empty()
            || !self.messages.is_empty()
            || !self.read_states.is_empty()
    }
}

pub fn is_empty_hard_state(st: &HardState) -> bool {
    st.term == 0 && st.vote == 0 && st.commit == 0
}

pub fn must_sync(st: &HardState, prevst: &HardState, entsnum: usize) -> bool {
    entsnum != 0 || st.vote != prevst.vote || st.term != prevst.term
}

/// `newReady` (does not drain `r.msgs`).
pub fn new_ready(r: &Raft, prev_soft_st: &SoftState, prev_hard_st: &HardState) -> Ready {
    let mut rd = Ready {
        entries: r.raft_log.unstable_entries(),
        committed_entries: r.raft_log.next_ents(),
        messages: r.msgs.clone(),
        ..Default::default()
    };
    let soft = r.soft_state();
    if soft != *prev_soft_st {
        rd.soft_state = Some(soft);
    }
    let hard = r.hard_state();
    if hard != *prev_hard_st {
        rd.hard_state = hard;
    }
    if let Some(s) = &r.raft_log.unstable.snapshot {
        rd.snapshot = s.clone();
    }
    if !r.read_states.is_empty() {
        rd.read_states = r.read_states.clone();
    }
    rd.must_sync = must_sync(&rd.hard_state, prev_hard_st, rd.entries.len());
    rd
}

/// A cancellable deadline, the equivalent of the Go `context.Context` passed to proposals.
#[derive(Clone, Default)]
pub struct Context {
    deadline: Option<Instant>,
    cancelled: Option<Arc<AtomicBool>>,
}

impl Context {
    pub fn background() -> Context {
        Context::default()
    }

    pub fn with_timeout(d: Duration) -> Context {
        Context { deadline: Some(Instant::now() + d), cancelled: None }
    }

    /// A context that can be cancelled through the returned flag.
    pub fn with_cancel() -> (Context, Arc<AtomicBool>) {
        let f = Arc::new(AtomicBool::new(false));
        (Context { deadline: None, cancelled: Some(f.clone()) }, f)
    }

    pub fn with_cancel_flag(mut self, f: Arc<AtomicBool>) -> Context {
        self.cancelled = Some(f);
        self
    }

    pub fn err(&self) -> Option<RaftError> {
        if let Some(c) = &self.cancelled {
            if c.load(Ordering::SeqCst) {
                return Some(RaftError::Canceled);
            }
        }
        if let Some(d) = self.deadline {
            if Instant::now() >= d {
                return Some(RaftError::DeadlineExceeded);
            }
        }
        None
    }

    fn slice(&self) -> Duration {
        let mut d = Duration::from_millis(50);
        if let Some(dl) = self.deadline {
            d = d.min(dl.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        }
        d
    }
}

/// The latest-value ring channel of size 1 used for role events.
struct RoleRing {
    v: Mutex<(Option<Role>, bool)>,
    cv: Condvar,
}

/// The receiving end of the node's role events (`Node.RoleChan().Out()`).
#[derive(Clone)]
pub struct RoleChan {
    ring: Arc<RoleRing>,
}

impl RoleChan {
    /// Blocks for the next role; `None` once the node is stopped and nothing is pending.
    pub fn recv(&self) -> Option<Role> {
        let mut g = self.ring.v.lock().unwrap();
        loop {
            if let Some(r) = g.0.take() {
                return Some(r);
            }
            if g.1 {
                return None;
            }
            g = self.ring.cv.wait(g).unwrap();
        }
    }

    /// Like `recv` with a timeout; `Err(true)` is a timeout, `Err(false)` a closed channel.
    pub fn recv_timeout(&self, d: Duration) -> Result<Role, bool> {
        let deadline = Instant::now() + d;
        let mut g = self.ring.v.lock().unwrap();
        loop {
            if let Some(r) = g.0.take() {
                return Ok(r);
            }
            if g.1 {
                return Err(false);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(true);
            }
            g = self.ring.cv.wait_timeout(g, deadline - now).unwrap().0;
        }
    }

    pub fn try_recv(&self) -> Option<Role> {
        self.ring.v.lock().unwrap().0.take()
    }
}

struct Inner {
    r: Raft,
    prev_soft_st: SoftState,
    prev_hard_st: HardState,
    prev_last_unstable: Option<(u64, u64)>,
    prev_snapi: u64,
    awaiting_advance: bool,
    lead: u64,
    propc: bool,
    stopped: bool,
}

struct Shared {
    m: Mutex<Inner>,
    cv: Condvar,
    role: Arc<RoleRing>,
}

/// A node in a raft cluster.
#[derive(Clone)]
pub struct Node {
    sh: Arc<Shared>,
}

/// `StartNode`: a new node with the given peers appended as bootstrap conf-change entries.
pub fn start_node(c: &Config, peers: &[Peer]) -> Node {
    let mut r = Raft::new(c);
    // become the follower at term 1 and apply initial configuration entries of term 1
    r.become_follower(1, NONE);
    for peer in peers {
        let cc = ConfChange {
            typ: ConfChangeType::ConfChangeAddNode,
            node_id: peer.id,
            context: peer.context.clone(),
            ..Default::default()
        };
        let e = Entry {
            typ: EntryType::EntryConfChange,
            term: 1,
            index: r.raft_log.last_index() + 1,
            data: Some(cc.marshal()),
            ..Default::default()
        };
        r.raft_log.append(&[e]);
    }
    // Mark these initial entries as committed.
    r.raft_log.committed = r.raft_log.last_index();
    // Now apply them; the nodes will be added to raft twice (here and via ApplyConfChange).
    for peer in peers {
        r.add_node(peer.id);
    }
    Node::run(r)
}

/// `RestartNode`: membership is restored from the storage.
pub fn restart_node(c: &Config) -> Node {
    Node::run(Raft::new(c))
}

impl Node {
    fn run(r: Raft) -> Node {
        let prev_soft_st = r.soft_state();
        let role = Arc::new(RoleRing { v: Mutex::new((None, false)), cv: Condvar::new() });
        let inner = Inner {
            r,
            prev_soft_st,
            prev_hard_st: HardState::default(),
            prev_last_unstable: None,
            prev_snapi: 0,
            awaiting_advance: false,
            lead: NONE,
            propc: false,
            stopped: false,
        };
        let sh = Arc::new(Shared { m: Mutex::new(inner), cv: Condvar::new(), role });
        // top of the first loop iteration
        {
            let mut g = sh.m.lock().unwrap();
            g.refresh(&sh.role);
        }
        Node { sh }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Raft) -> T) -> Result<T, RaftError> {
        let mut g = self.sh.m.lock().unwrap();
        if g.stopped {
            return Err(RaftError::Stopped);
        }
        let t = f(&mut g.r);
        g.refresh(&self.sh.role);
        drop(g);
        self.sh.cv.notify_all();
        Ok(t)
    }

    /// Increments the internal logical clock by a single tick.
    pub fn tick(&self) {
        let _ = self.with(|r| r.do_tick());
    }

    pub fn campaign(&self, ctx: &Context) -> Result<(), RaftError> {
        self.step_inner(ctx, Message { typ: MessageType::MsgHup, ..Default::default() }, false)
    }

    /// Proposes that data be appended to the log; waits for the result of the step.
    pub fn propose(&self, ctx: &Context, data: Vec<u8>) -> Result<(), RaftError> {
        let m = Message { typ: MessageType::MsgProp, entries: vec![Entry { data: Some(data), ..Default::default() }], ..Default::default() };
        self.step_inner(ctx, m, true)
    }

    /// Advances the state machine using msgs (ignores local messages).
    pub fn step(&self, ctx: &Context, m: Message) -> Result<(), RaftError> {
        if is_local_msg(m.typ) {
            return Ok(());
        }
        self.step_inner(ctx, m, false)
    }

    pub fn propose_conf_change(&self, ctx: &Context, cc: &ConfChange) -> Result<(), RaftError> {
        let data = cc.marshal();
        self.step(
            ctx,
            Message {
                typ: MessageType::MsgProp,
                entries: vec![Entry { typ: EntryType::EntryConfChange, data: Some(data), ..Default::default() }],
                ..Default::default()
            },
        )
    }

    fn step_inner(&self, ctx: &Context, mut m: Message, wait: bool) -> Result<(), RaftError> {
        if m.typ != MessageType::MsgProp {
            // recvc
            let mut g = self.sh.m.lock().unwrap();
            if g.stopped {
                return Err(RaftError::Stopped);
            }
            if let Some(e) = ctx.err() {
                return Err(e);
            }
            // filter out response message from unknown From.
            if g.r.get_progress(m.from).is_some() || !is_response_msg(m.typ) {
                let _ = g.r.step(m);
            }
            g.refresh(&self.sh.role);
            drop(g);
            self.sh.cv.notify_all();
            return Ok(());
        }
        // propc: blocks until a leader is known
        let mut g = self.sh.m.lock().unwrap();
        loop {
            if g.stopped {
                return Err(RaftError::Stopped);
            }
            if let Some(e) = ctx.err() {
                return Err(e);
            }
            if g.propc {
                break;
            }
            g = self.sh.cv.wait_timeout(g, ctx.slice()).unwrap().0;
        }
        m.from = g.r.id;
        let res = g.r.step(m);
        g.refresh(&self.sh.role);
        drop(g);
        self.sh.cv.notify_all();
        if wait {
            res
        } else {
            Ok(())
        }
    }

    /// Blocks until a `Ready` is available (and the previous one was advanced). `None` when the
    /// node is stopped.
    pub fn ready(&self) -> Option<Ready> {
        self.ready_timeout(None).ok().flatten()
    }

    /// Waits up to `d` (forever when `None`) for a `Ready`. `Ok(None)` means the node is
    /// stopped, `Err(())` a timeout.
    pub fn ready_timeout(&self, d: Option<Duration>) -> Result<Option<Ready>, ()> {
        let deadline = d.map(|d| Instant::now() + d);
        let mut g = self.sh.m.lock().unwrap();
        loop {
            if g.stopped {
                return Ok(None);
            }
            if let Some(rd) = g.take_ready() {
                return Ok(Some(rd));
            }
            match deadline {
                None => g = self.sh.cv.wait(g).unwrap(),
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Err(());
                    }
                    g = self.sh.cv.wait_timeout(g, dl - now).unwrap().0;
                }
            }
        }
    }

    /// Non-blocking `ready`.
    pub fn try_ready(&self) -> Option<Ready> {
        let mut g = self.sh.m.lock().unwrap();
        if g.stopped {
            return None;
        }
        g.take_ready()
    }

    /// Notifies the node that the application has saved progress up to the last `Ready`.
    pub fn advance(&self) {
        let mut g = self.sh.m.lock().unwrap();
        if g.stopped {
            return;
        }
        if !g.awaiting_advance {
            log::warn!("raft: Advance called without an outstanding Ready");
            return;
        }
        if g.prev_hard_st.commit != 0 {
            let c = g.prev_hard_st.commit;
            g.r.raft_log.applied_to(c);
        }
        if let Some((i, t)) = g.prev_last_unstable.take() {
            g.r.raft_log.stable_to(i, t);
        }
        let si = g.prev_snapi;
        g.r.raft_log.stable_snap_to(si);
        g.awaiting_advance = false;
        g.refresh(&self.sh.role);
        drop(g);
        self.sh.cv.notify_all();
    }

    /// `ApplyConfChange`: applies a config change to the local node and returns the resulting
    /// `ConfState`.
    pub fn apply_conf_change(&self, cc: &ConfChange) -> ConfState {
        let mut g = self.sh.m.lock().unwrap();
        if g.stopped {
            return ConfState::default();
        }
        if cc.node_id == NONE {
            g.r.reset_pending_conf();
        } else {
            match cc.typ {
                ConfChangeType::ConfChangeAddNode => g.r.add_node(cc.node_id),
                ConfChangeType::ConfChangeAddLearnerNode => g.r.add_learner(cc.node_id),
                ConfChangeType::ConfChangeRemoveNode => {
                    // block incoming proposal when local node is removed
                    if cc.node_id == g.r.id {
                        g.propc = false;
                    }
                    g.r.remove_node(cc.node_id)
                }
                ConfChangeType::ConfChangeUpdateNode => g.r.reset_pending_conf(),
                _ => panic!("unexpected conf type"),
            }
        }
        let cs = ConfState { nodes: g.r.voters(), learners: g.r.learners(), ..Default::default() };
        g.refresh_keep_propc(&self.sh.role);
        drop(g);
        self.sh.cv.notify_all();
        cs
    }

    pub fn status(&self) -> Status {
        let g = self.sh.m.lock().unwrap();
        if g.stopped {
            return Status {
                id: 0,
                hard_state: HardState::default(),
                soft_state: SoftState { lead: NONE, raft_state: super::core::StateType::Follower },
                applied: 0,
                progress: Default::default(),
                lead_transferee: 0,
            };
        }
        get_status(&g.r)
    }

    pub fn report_unreachable(&self, id: u64) {
        let _ = self.with(|r| {
            let _ = r.step(Message { typ: MessageType::MsgUnreachable, from: id, ..Default::default() });
        });
    }

    pub fn report_snapshot(&self, id: u64, status: SnapshotStatus) {
        let rej = status == SnapshotStatus::Failure;
        let _ = self.with(|r| {
            let _ = r.step(Message { typ: MessageType::MsgSnapStatus, from: id, reject: rej, ..Default::default() });
        });
    }

    pub fn transfer_leadership(&self, lead: u64, transferee: u64) {
        let _ = self.with(|r| {
            let _ = r.step(Message { typ: MessageType::MsgTransferLeader, from: transferee, to: lead, ..Default::default() });
        });
    }

    pub fn read_index(&self, ctx: &Context, rctx: Vec<u8>) -> Result<(), RaftError> {
        self.step_inner(
            ctx,
            Message { typ: MessageType::MsgReadIndex, entries: vec![Entry { data: Some(rctx), ..Default::default() }], ..Default::default() },
            false,
        )
    }

    pub fn role_chan(&self) -> RoleChan {
        RoleChan { ring: self.sh.role.clone() }
    }

    /// Stops the node; blocked callers return `Stopped`.
    pub fn stop(&self) {
        let mut g = self.sh.m.lock().unwrap();
        if g.stopped {
            return;
        }
        g.stopped = true;
        drop(g);
        {
            let mut rg = self.sh.role.v.lock().unwrap();
            rg.1 = true;
        }
        self.sh.role.cv.notify_all();
        self.sh.cv.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.sh.m.lock().unwrap().stopped
    }

    /// Test/inspection access to the state machine under the node lock.
    pub fn with_raft<T>(&self, f: impl FnOnce(&mut Raft) -> T) -> T {
        let mut g = self.sh.m.lock().unwrap();
        let t = f(&mut g.r);
        g.refresh(&self.sh.role);
        drop(g);
        self.sh.cv.notify_all();
        t
    }
}

impl Inner {
    /// Hands out the pending `Ready`, mirroring the `case readyc <- rd:` arm.
    fn take_ready(&mut self) -> Option<Ready> {
        if self.awaiting_advance {
            return None;
        }
        let rd = new_ready(&self.r, &self.prev_soft_st, &self.prev_hard_st);
        if !rd.contains_updates() {
            return None;
        }
        if let Some(s) = rd.soft_state {
            self.prev_soft_st = s;
        }
        if let Some(last) = rd.entries.last() {
            self.prev_last_unstable = Some((last.index, last.term));
        }
        if !is_empty_hard_state(&rd.hard_state) {
            self.prev_hard_st = rd.hard_state;
        }
        if rd.snapshot.metadata.index != 0 {
            self.prev_snapi = rd.snapshot.metadata.index;
        }
        self.r.msgs = Vec::new();
        self.r.read_states = Vec::new();
        self.awaiting_advance = true;
        Some(rd)
    }

    /// The leader-tracking block at the top of the Go loop.
    fn refresh(&mut self, role: &RoleRing) {
        if self.lead != self.r.lead {
            if self.r.has_leader() {
                if self.lead == NONE {
                    log::info!("raft.node: {:x} elected leader {:x} at term {}", self.r.id, self.r.lead, self.r.term);
                } else {
                    log::info!(
                        "raft.node: {:x} changed leader from {:x} to {:x} at term {}",
                        self.r.id, self.lead, self.r.lead, self.r.term
                    );
                }
                self.propc = true;
            } else {
                log::info!("raft.node: {:x} lost leader {:x} at term {}", self.r.id, self.lead, self.r.term);
                self.propc = false;
            }
            self.lead = self.r.lead;
            let r = if self.lead == self.r.id { Role::Leader } else { Role::NotLeader };
            {
                let mut g = role.v.lock().unwrap();
                g.0 = Some(r);
            }
            role.cv.notify_all();
        }
    }

    fn refresh_keep_propc(&mut self, role: &RoleRing) {
        self.refresh(role);
    }
}
