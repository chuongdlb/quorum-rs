//! Port of `p2p/nodestate/nodestate.go`: a network node-related event subscription system.
//!
//! [`NodeStateMachine`] assigns binary state flags and fields of arbitrary type to each node
//! and allows subscriptions to flag/field changes which can also modify further flags and
//! fields, potentially triggering further subscriptions. An operation includes an initial
//! change and all resulting subsequent changes and always ends in a consistent global state.
//! It is initiated by a "top level" `set_state`/`set_field` call that blocks (also blocking
//! other top-level functions) until the operation is finished. Callbacks making further
//! changes should use the non-blocking `set_state_sub`/`set_field_sub` functions. The tree of
//! events resulting from the initial changes is traversed in a breadth-first order, ensuring
//! for each subscription callback that all other callbacks caused by the same change
//! triggering the current callback are processed before anything is triggered by the changes
//! made in the current callback. Callbacks are never called concurrently.
//!
//! The caller can also add timeouts assigned to a certain node and a subset of state flags.
//! If the timeout elapses, the flags are reset. If all relevant flags are reset then the timer
//! is dropped. State flags with no timeout are persisted in the database if the flag
//! descriptor enables saving. If a node has no state flags set at any moment then it is
//! discarded.
//!
//! Like Go, the machine blocks (a `Mutex` plus `Condvar`, no async) and callbacks run on the
//! calling thread, so callers inside an async runtime should use `spawn_blocking`. Field
//! values are `Arc<dyn Any>` ([`FieldValue`]) whose concrete type is checked against the type
//! the field was declared with, like Go's `reflect.Type` check.
//!
//! Misuse that Go reports with `panic` (flags from a different setup, starting twice,
//! operations before `start`, subscriptions after `start`, name collisions, ...) panics here
//! with the same message.

use crate::enode::{Node, ID};
use crate::enr::{self, IdentityScheme, Record};
use crate::log;
use crate::metrics::{Gauge, Meter};
use quorum_common::duration::Duration as QDuration;
use quorum_common::mclock::{Clock, Timer};
use quorum_ethdb::KeyValueStore;
use quorum_rlp::{Decodable, Encodable};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};

/// Go `ErrInvalidField` / `ErrClosed`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid field type")]
    InvalidField,
    #[error("already closed")]
    Closed,
    /// A database or encoding error returned by `persist`.
    #[error("{0}")]
    Other(String),
}

/// A node field value: Go's `interface{}` holding a value of the field's declared type.
/// Equality (Go `==` on interfaces) compares the dynamic type and then the value.
#[derive(Clone)]
pub struct FieldValue {
    v: Arc<dyn Any + Send + Sync>,
    eq: fn(&(dyn Any + Send + Sync), &(dyn Any + Send + Sync)) -> bool,
}

impl FieldValue {
    pub fn new<T: Any + Send + Sync + PartialEq>(v: T) -> FieldValue {
        FieldValue {
            v: Arc::new(v),
            eq: |a, b| match (a.downcast_ref::<T>(), b.downcast_ref::<T>()) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            },
        }
    }

    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        let r: &(dyn Any + Send + Sync) = &*self.v;
        r.downcast_ref::<T>()
    }

    fn type_id(&self) -> TypeId {
        let r: &(dyn Any + Send + Sync) = &*self.v;
        r.type_id()
    }
}

impl PartialEq for FieldValue {
    fn eq(&self, other: &Self) -> bool {
        self.type_id() == other.type_id() && (self.eq)(&*self.v, &*other.v)
    }
}

impl fmt::Debug for FieldValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FieldValue({:?})", self.type_id())
    }
}

/// Go `fieldDefinition.encode`.
pub type FieldEncode = Arc<dyn Fn(&FieldValue) -> Result<Vec<u8>, String> + Send + Sync>;
/// Go `fieldDefinition.decode`.
pub type FieldDecode = Arc<dyn Fn(&[u8]) -> Result<FieldValue, String> + Send + Sync>;
/// Go `StateCallback`: called when one of the state flags that is included in the
/// subscription state mask is changed. `old_state` and `new_state` are also masked with the
/// subscription mask so only the relevant bits are included.
pub type StateCallback = Arc<dyn Fn(&Node, Flags, Flags) + Send + Sync>;
/// Go `FieldCallback`: called when the value of a specific field is changed.
pub type FieldCallback = Arc<dyn Fn(&Node, Flags, Option<&FieldValue>, Option<&FieldValue>) + Send + Sync>;

/// Identity of a [`Setup`] (Go compares `*Setup` pointers) plus the flag names for printing.
struct SetupShared {
    names: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct FlagDefinition {
    name: String,
    persistent: bool,
}

#[derive(Clone)]
struct FieldDefinition {
    name: String,
    ftype: TypeId,
    ftype_name: &'static str,
    encode: Option<FieldEncode>,
    decode: Option<FieldDecode>,
}

/// Go `Setup`: the list of flags and fields used by the application.
pub struct Setup {
    pub version: u64,
    shared: Arc<SetupShared>,
    flags: Vec<FlagDefinition>,
    fields: Vec<FieldDefinition>,
}

impl Default for Setup {
    fn default() -> Self {
        Setup { version: 0, shared: Arc::new(SetupShared { names: Mutex::new(Vec::new()) }), flags: Vec::new(), fields: Vec::new() }
    }
}

/// The system-defined offline flag: assumed to be set before a node is loaded from the
/// database and after it is shut down.
const OFFLINE_STATE: u64 = 1;

/// Go `Flags`: a set of flags from a certain setup.
#[derive(Clone, Default)]
pub struct Flags {
    mask: u64,
    setup: Option<Arc<SetupShared>>,
}

/// Go `Field`: a field from a certain setup.
#[derive(Clone)]
pub struct Field {
    index: usize,
    setup: Arc<SetupShared>,
}

fn same_setup(a: &Option<Arc<SetupShared>>, b: &Option<Arc<SetupShared>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

impl Setup {
    /// A setup with the given `Setup.Version` (Go: `&Setup{Version: v}`).
    pub fn new(version: u64) -> Setup {
        Setup { version, ..Setup::default() }
    }

    fn new_flag_inner(&mut self, name: &str, persistent: bool) -> Flags {
        if self.flags.is_empty() {
            self.flags.push(FlagDefinition { name: "offline".into(), persistent: false });
            self.shared.names.lock().unwrap().push("offline".into());
        }
        let f = Flags { mask: 1u64 << self.flags.len(), setup: Some(self.shared.clone()) };
        self.flags.push(FlagDefinition { name: name.to_string(), persistent });
        self.shared.names.lock().unwrap().push(name.to_string());
        f
    }

    /// Go `NewFlag`.
    pub fn new_flag(&mut self, name: &str) -> Flags {
        self.new_flag_inner(name, false)
    }

    /// Go `NewPersistentFlag`.
    pub fn new_persistent_flag(&mut self, name: &str) -> Flags {
        self.new_flag_inner(name, true)
    }

    /// Go `OfflineFlag`.
    pub fn offline_flag(&self) -> Flags {
        Flags { mask: OFFLINE_STATE, setup: Some(self.shared.clone()) }
    }

    /// Go `NewField`: a new (non-persistent) node field holding values of type `T`.
    pub fn new_field<T: Any + Send + Sync + PartialEq>(&mut self, name: &str) -> Field {
        self.new_field_inner::<T>(name, None, None)
    }

    /// Go `NewPersistentField`.
    pub fn new_persistent_field<T: Any + Send + Sync + PartialEq>(&mut self, name: &str, encode: FieldEncode, decode: FieldDecode) -> Field {
        self.new_field_inner::<T>(name, Some(encode), Some(decode))
    }

    fn new_field_inner<T: Any + Send + Sync + PartialEq>(&mut self, name: &str, encode: Option<FieldEncode>, decode: Option<FieldDecode>) -> Field {
        let f = Field { index: self.fields.len(), setup: self.shared.clone() };
        self.fields.push(FieldDefinition {
            name: name.to_string(),
            ftype: TypeId::of::<T>(),
            ftype_name: std::any::type_name::<T>(),
            encode,
            decode,
        });
        f
    }
}

/// Go `flagOp`: binary flag operations that also check whether the operands belong to the
/// same setup.
fn flag_op(a: &Flags, b: &Flags, true_if_a: bool, true_if_b: bool, true_if_both: bool) -> Flags {
    let mut a_setup = a.setup.clone();
    let mut b_setup = b.setup.clone();
    if a_setup.is_none() {
        if a.mask != 0 {
            panic!("Node state flags have no setup reference");
        }
        a_setup = b_setup.clone();
    }
    if b_setup.is_none() {
        if b.mask != 0 {
            panic!("Node state flags have no setup reference");
        }
        b_setup = a_setup.clone();
    }
    if !same_setup(&a_setup, &b_setup) {
        panic!("Node state flags belong to a different setup");
    }
    let mut res = Flags { mask: 0, setup: a_setup };
    if true_if_a {
        res.mask |= a.mask & !b.mask;
    }
    if true_if_b {
        res.mask |= b.mask & !a.mask;
    }
    if true_if_both {
        res.mask |= a.mask & b.mask;
    }
    res
}

impl Flags {
    /// Returns the set of flags present in both `self` and `b`.
    pub fn and(&self, b: &Flags) -> Flags {
        flag_op(self, b, false, false, true)
    }
    /// Returns the set of flags present in `self` but not in `b`.
    pub fn and_not(&self, b: &Flags) -> Flags {
        flag_op(self, b, true, false, false)
    }
    /// Returns the set of flags present in either `self` or `b`.
    pub fn or(&self, b: &Flags) -> Flags {
        flag_op(self, b, true, true, true)
    }
    /// Returns the set of flags present in either `self` or `b` but not both.
    pub fn xor(&self, b: &Flags) -> Flags {
        flag_op(self, b, true, true, false)
    }
    /// Returns true if `b` is a subset of `self`.
    pub fn has_all(&self, b: &Flags) -> bool {
        flag_op(self, b, false, true, false).mask == 0
    }
    /// Returns true if `self` and `b` have no shared flags.
    pub fn has_none(&self, b: &Flags) -> bool {
        flag_op(self, b, false, false, true).mask == 0
    }
    /// Returns true if `self` and `b` have the same flags set.
    pub fn equals(&self, b: &Flags) -> bool {
        flag_op(self, b, true, true, false).mask == 0
    }
    /// Returns true if `self` has no flags set.
    pub fn is_empty(&self) -> bool {
        self.mask == 0
    }
}

/// Go `MergeFlags`: merges multiple sets of state flags.
pub fn merge_flags(list: &[Flags]) -> Flags {
    let Some(first) = list.first() else {
        return Flags::default();
    };
    let mut res = first.clone();
    for f in &list[1..] {
        res = res.or(f);
    }
    res
}

impl fmt::Display for Flags {
    /// Go `Flags.String`: a list of the names of the flags specified in the bit mask.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mask == 0 {
            return f.write_str("[]");
        }
        let mut s = String::from("[");
        let mut comma = false;
        if let Some(setup) = &self.setup {
            for (index, name) in setup.names.lock().unwrap().iter().enumerate() {
                if self.mask & (1u64 << index) != 0 {
                    if comma {
                        s.push_str(", ");
                    }
                    s.push_str(name);
                    comma = true;
                }
            }
        }
        s.push(']');
        f.write_str(&s)
    }
}

impl fmt::Debug for Flags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Go `nodeInfoEnc`.
struct NodeInfoEnc {
    enr: Record,
    version: u64,
    state: u64,
    fields: Vec<Vec<u8>>,
}

impl Encodable for NodeInfoEnc {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        quorum_rlp::encode_list(out, |o| {
            self.enr.rlp_append(o);
            self.version.rlp_append(o);
            self.state.rlp_append(o);
            quorum_rlp::encode_slice(o, &self.fields);
        });
    }
}

impl Decodable for NodeInfoEnc {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut outer = quorum_rlp::Stream::from_bytes(*buf, 0);
        let raw = outer.raw()?;
        *buf = &buf[raw.len()..];
        let mut s = quorum_rlp::Stream::from_bytes(&raw, 0);
        s.list()?;
        let enr: Record = s.decode()?;
        let version: u64 = s.decode()?;
        let state: u64 = s.decode()?;
        s.list()?;
        let mut fields = Vec::new();
        loop {
            match s.bytes() {
                Ok(b) => fields.push(b),
                Err(quorum_rlp::Error::TooFewElements) => break,
                Err(e) => return Err(e),
            }
        }
        s.list_end()?;
        s.list_end()?;
        Ok(NodeInfoEnc { enr, version, state, fields })
    }
}

/// Go `dummyIdentity`: accepts any signature and uses the given ID as the node address.
struct DummyIdentity(ID);

impl IdentityScheme for DummyIdentity {
    fn verify(&self, _r: &Record, _sig: &[u8]) -> Result<(), enr::Error> {
        Ok(())
    }
    fn node_addr(&self, _r: &Record) -> Option<Vec<u8>> {
        Some(self.0 .0.to_vec())
    }
}

struct NodeStateTimeout {
    mask: Arc<AtomicU64>,
    timer: Box<dyn Timer>,
}

/// Go `nodeInfo`: node state, fields and state timeouts.
pub(crate) struct NodeInfo {
    node: Node,
    state: u64,
    timeouts: Vec<NodeStateTimeout>,
    fields: Vec<Option<FieldValue>>,
    field_count: usize,
    db: bool,
    dirty: bool,
}

#[derive(Clone)]
struct StateSub {
    mask: u64,
    callback: StateCallback,
}

struct FieldInfo {
    def: FieldDefinition,
    subs: Arc<Vec<FieldCallback>>,
}

struct OfflineCallback {
    node: Node,
    state: u64,
    fields: Vec<Option<FieldValue>>,
}

type Pending = Box<dyn FnOnce() + Send>;

struct Inner {
    started: bool,
    closed: bool,
    nodes: HashMap<ID, NodeInfo>,
    offline_callback_list: Vec<OfflineCallback>,
    op_flag: bool,
    op_pending: Vec<Pending>,
    fields: Vec<FieldInfo>,
    state_subs: Arc<Vec<StateSub>>,
    /// Testing hook, only for testing purposes.
    save_node_hook: Option<Arc<dyn Fn(&NodeInfo) + Send + Sync>>,
}

/// Go `NodeStateMachine`.
pub struct NodeStateMachine {
    lock: Mutex<Inner>,
    /// Go `opWait`: signaled when the operation ends.
    op_wait: Condvar,
    clock: Arc<dyn Clock>,
    db: Option<Arc<dyn KeyValueStore>>,
    db_node_key: Vec<u8>,
    setup: Arc<SetupShared>,
    version: u64,
    flag_count: usize,
    save_flags: u64,
    weak_self: Weak<NodeStateMachine>,
}

impl NodeStateMachine {
    /// Go `NewNodeStateMachine`: creates a new node state machine. If `db` is not `None` then
    /// the node states, fields and active timeouts are persisted. Persistence can be enabled
    /// or disabled for each state flag and field. The setup's `version` is read here (Go
    /// reads it on every use, which only matters if it is changed while the machine is
    /// alive).
    pub fn new(db: Option<Arc<dyn KeyValueStore>>, db_key: &[u8], clock: Arc<dyn Clock>, setup: &Setup) -> Arc<NodeStateMachine> {
        if setup.flags.is_empty() {
            panic!("No state flags defined");
        }
        if setup.flags.len() > 64 {
            panic!("Too many node state flags");
        }
        let mut save_flags = 0u64;
        let mut state_name_map = HashMap::new();
        for (index, flag) in setup.flags.iter().enumerate() {
            if state_name_map.insert(flag.name.clone(), index).is_some() {
                panic!("Node state flag name collision: {}", flag.name);
            }
            if flag.persistent {
                save_flags |= 1u64 << index;
            }
        }
        let mut field_name_map = HashMap::new();
        let mut fields = Vec::with_capacity(setup.fields.len());
        for (index, field) in setup.fields.iter().enumerate() {
            if field_name_map.insert(field.name.clone(), index).is_some() {
                panic!("Node field name collision: {}", field.name);
            }
            fields.push(FieldInfo { def: field.clone(), subs: Arc::new(Vec::new()) });
        }
        Arc::new_cyclic(|weak| NodeStateMachine {
            lock: Mutex::new(Inner {
                started: false,
                closed: false,
                nodes: HashMap::new(),
                offline_callback_list: Vec::new(),
                op_flag: false,
                op_pending: Vec::new(),
                fields,
                state_subs: Arc::new(Vec::new()),
                save_node_hook: None,
            }),
            op_wait: Condvar::new(),
            clock,
            db,
            db_node_key: db_key.to_vec(),
            setup: setup.shared.clone(),
            version: setup.version,
            flag_count: setup.flags.len(),
            save_flags,
            weak_self: weak.clone(),
        })
    }

    /// Go `stateMask`: checks whether the set of flags belongs to the same setup and returns
    /// its internal bit mask.
    fn state_mask(&self, flags: &Flags) -> u64 {
        let same = matches!(&flags.setup, Some(s) if Arc::ptr_eq(s, &self.setup));
        if !same && flags.mask != 0 {
            panic!("Node state flags belong to a different setup");
        }
        flags.mask
    }

    /// Go `fieldIndex`.
    fn field_index(&self, field: &Field) -> usize {
        if !Arc::ptr_eq(&field.setup, &self.setup) {
            panic!("Node field belongs to a different setup");
        }
        field.index
    }

    fn flags(&self, mask: u64) -> Flags {
        Flags { mask, setup: Some(self.setup.clone()) }
    }

    fn guard(&self) -> MutexGuard<'_, Inner> {
        self.lock.lock().unwrap()
    }

    /// Go `SubscribeState`: adds a node state subscription. The callback is called while the
    /// state machine mutex is not held and it is allowed to make further state updates using
    /// the non-blocking `set_state_sub`/`set_field_sub` functions. State subscriptions
    /// should be installed before loading the node database or making the first state
    /// update.
    pub fn subscribe_state(&self, flags: &Flags, callback: StateCallback) {
        let mut g = self.guard();
        if g.started {
            panic!("state machine already started");
        }
        let mask = self.state_mask(flags);
        Arc::make_mut(&mut g.state_subs).push(StateSub { mask, callback });
    }

    /// Go `SubscribeField`. Same rules apply as for `subscribe_state`.
    pub fn subscribe_field(&self, field: &Field, callback: FieldCallback) {
        let mut g = self.guard();
        if g.started {
            panic!("state machine already started");
        }
        let idx = self.field_index(field);
        Arc::make_mut(&mut g.fields[idx].subs).push(callback);
    }

    fn new_node(&self, g: &Inner, n: &Node) -> NodeInfo {
        NodeInfo { node: n.clone(), state: 0, timeouts: Vec::new(), fields: vec![None; g.fields.len()], field_count: 0, db: false, dirty: false }
    }

    /// Go `checkStarted`.
    fn check_started(g: &Inner) {
        if !g.started {
            panic!("state machine not started yet");
        }
    }

    /// Go `Start`: starts the state machine, enabling state and field operations and
    /// disabling further subscriptions.
    pub fn start(&self) {
        let mut g = self.guard();
        if g.started {
            panic!("state machine already started");
        }
        g.started = true;
        if self.db.is_some() {
            self.load_from_db(&mut g);
        }
        let (mut g, _) = self.op_start(g);
        Self::offline_callbacks(&mut g, true, &self.setup);
        let g = self.op_finish(g);
        drop(g);
    }

    /// Go `Stop`: stops the state machine and saves its state if a database was supplied.
    pub fn stop(&self) {
        let g = self.guard();
        Self::check_started(&g);
        let (mut g, ok) = self.op_start(g);
        if !ok {
            panic!("already closed");
        }
        let entries: Vec<OfflineCallback> =
            g.nodes.values().map(|node| OfflineCallback { node: node.node.clone(), state: node.state, fields: node.fields.clone() }).collect();
        g.offline_callback_list.extend(entries);
        if self.db.is_some() {
            self.save_to_db(&mut g);
        }
        Self::offline_callbacks(&mut g, false, &self.setup);
        g.closed = true;
        let g = self.op_finish(g);
        drop(g);
    }

    /// Go `loadFromDb`: loads persisted node states from the database.
    fn load_from_db(&self, g: &mut Inner) {
        let db = self.db.as_ref().unwrap();
        let mut it = db.new_iterator(&self.db_node_key, &[]);
        let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        while it.next() {
            entries.push((it.key().to_vec(), it.value().to_vec()));
        }
        it.release();
        for (key, value) in entries {
            if key.len() != self.db_node_key.len() + 32 {
                log::error_v(
                    "Node state db entry with invalid length",
                    &[("found", (key.len().to_string()).into()), ("expected", ((self.db_node_key.len() + 32).to_string()).into())],
                );
                continue;
            }
            let mut id = ID::default();
            id.0.copy_from_slice(&key[self.db_node_key.len()..]);
            self.decode_node(g, id, &value);
        }
    }

    /// Go `decodeNode`: decodes a node database entry and adds it to the node set if
    /// successful.
    fn decode_node(&self, g: &mut Inner, id: ID, data: &[u8]) {
        let enc: NodeInfoEnc = match quorum_rlp::decode(data) {
            Ok(e) => e,
            Err(e) => {
                log::error_v("Failed to decode node info", &[("id", crate::log::LogVal::id(&id)), ("error", (e.to_string()).into())]);
                return;
            }
        };
        let n = match Node::new(&DummyIdentity(id), &enc.enr) {
            Ok(n) => n,
            Err(e) => {
                log::error_v("Failed to create node from stored record", &[("id", crate::log::LogVal::id(&id)), ("error", (e.to_string()).into())]);
                return;
            }
        };
        let mut node = self.new_node(g, &n);
        node.db = true;

        if enc.version != self.version {
            log::debug_v("Removing stored node with unknown version", &[("current", (self.version.to_string()).into()), ("stored", (enc.version.to_string()).into())]);
            self.delete_node(id);
            return;
        }
        if enc.fields.len() > g.fields.len() {
            log::error_v("Invalid node field count", &[("id", crate::log::LogVal::id(&id)), ("stored", (enc.fields.len().to_string()).into())]);
            return;
        }
        // Resolve persisted node fields
        for (i, enc_field) in enc.fields.iter().enumerate() {
            if enc_field.is_empty() {
                continue;
            }
            match &g.fields[i].def.decode {
                Some(decode) => match decode(enc_field) {
                    Ok(field) => {
                        node.fields[i] = Some(field);
                        node.field_count += 1;
                    }
                    Err(e) => {
                        log::error_v("Failed to decode node field", &[("id", crate::log::LogVal::id(&id)), ("field name", (g.fields[i].def.name.clone()).into()), ("error", (e).into())]);
                        return;
                    }
                },
                None => {
                    log::error_v("Cannot decode node field", &[("id", crate::log::LogVal::id(&id)), ("field name", (g.fields[i].def.name.clone()).into())]);
                    return;
                }
            }
        }
        // It's a compatible node record, add it to set.
        node.state = enc.state;
        let fields = node.fields.clone();
        g.offline_callback_list.push(OfflineCallback { node: node.node.clone(), state: node.state, fields });
        log::debug_v("Loaded node state", &[("id", crate::log::LogVal::id(&id)), ("state", (self.flags(enc.state).to_string()).into())]);
        g.nodes.insert(id, node);
    }

    fn db_key(&self, id: &ID) -> Vec<u8> {
        let mut k = self.db_node_key.clone();
        k.extend_from_slice(&id.0);
        k
    }

    /// Go `saveNode`: saves the given node info to the database.
    fn save_node(&self, id: ID, node: &mut NodeInfo, field_defs: &[FieldInfo], hook: &Option<Arc<dyn Fn(&NodeInfo) + Send + Sync>>) -> Result<(), String> {
        let Some(db) = &self.db else {
            return Ok(());
        };
        let mut stored_state = node.state & self.save_flags;
        for t in &node.timeouts {
            stored_state &= !t.mask.load(Ordering::SeqCst);
        }
        let mut enc = NodeInfoEnc { enr: node.node.record(), version: self.version, state: stored_state, fields: vec![Vec::new(); field_defs.len()] };
        log::debug_v("Saved node state", &[("id", crate::log::LogVal::id(&id)), ("state", (self.flags(enc.state).to_string()).into())]);
        let mut last_index: isize = -1;
        for (i, f) in node.fields.iter().enumerate() {
            let Some(f) = f else { continue };
            let Some(encode) = &field_defs[i].def.encode else { continue };
            enc.fields[i] = encode(f)?;
            last_index = i as isize;
        }
        if stored_state == 0 && last_index == -1 {
            if node.db {
                node.db = false;
                self.delete_node(id);
            }
            node.dirty = false;
            return Ok(());
        }
        enc.fields.truncate((last_index + 1) as usize);
        let data = quorum_rlp::encode(&enc);
        db.put(&self.db_key(&id), &data).map_err(|e| e.to_string())?;
        node.dirty = false;
        node.db = true;
        if let Some(h) = hook {
            h(node);
        }
        Ok(())
    }

    /// Go `deleteNode`: removes a node info from the database.
    fn delete_node(&self, id: ID) {
        if let Some(db) = &self.db {
            let _ = db.delete(&self.db_key(&id));
        }
    }

    /// Go `saveToDb`: saves the persistent flags and fields of all nodes that have been
    /// changed.
    fn save_to_db(&self, g: &mut Inner) {
        let hook = g.save_node_hook.clone();
        let Inner { nodes, fields, .. } = g;
        for (id, node) in nodes.iter_mut() {
            if node.dirty {
                if let Err(e) = self.save_node(*id, node, fields, &hook) {
                    log::error_v("Failed to save node", &[("id", crate::log::LogVal::id(&id)), ("error", (e).into())]);
                }
            }
        }
    }

    /// Go `updateEnode`: updates the enode entry belonging to the given node if it already
    /// exists. Returns the ID; the caller looks up the node info itself.
    fn update_enode(g: &mut Inner, n: &Node) -> ID {
        let id = n.id();
        if let Some(node) = g.nodes.get_mut(&id) {
            if n.seq() > node.node.seq() {
                node.node = n.clone();
                node.dirty = true;
            }
        }
        id
    }

    /// Go `Persist`: saves the persistent state and fields of the given node immediately.
    pub fn persist(&self, n: &Node) -> Result<(), Error> {
        let mut g = self.guard();
        Self::check_started(&g);
        let id = Self::update_enode(&mut g, n);
        let hook = g.save_node_hook.clone();
        let Inner { nodes, fields, .. } = &mut *g;
        if let Some(node) = nodes.get_mut(&id) {
            if node.dirty {
                let r = self.save_node(id, node, fields, &hook);
                if let Err(e) = &r {
                    log::error_v("Failed to save node", &[("id", crate::log::LogVal::id(&id)), ("error", (e.clone()).into())]);
                }
                return r.map_err(Error::Other);
            }
        }
        Ok(())
    }

    /// Go `SetState`: updates the given node state flags and blocks until the operation is
    /// finished. If a flag with a timeout is set again, the operation removes or replaces
    /// the existing timeout.
    pub fn set_state(&self, n: &Node, set_flags: &Flags, reset_flags: &Flags, timeout: QDuration) -> Result<(), Error> {
        let g = self.guard();
        let (mut g, ok) = self.op_start(g);
        if !ok {
            return Err(Error::Closed);
        }
        self.set_state_inner(&mut g, n, set_flags, reset_flags, timeout);
        let g = self.op_finish(g);
        drop(g);
        Ok(())
    }

    /// Go `SetStateSub`: updates the given node state flags without blocking (should be
    /// called from a subscription/operation callback).
    pub fn set_state_sub(&self, n: &Node, set_flags: &Flags, reset_flags: &Flags, timeout: QDuration) {
        let mut g = self.guard();
        Self::op_check(&g);
        self.set_state_inner(&mut g, n, set_flags, reset_flags, timeout);
    }

    fn set_state_inner(&self, g: &mut Inner, n: &Node, set_flags: &Flags, reset_flags: &Flags, timeout: QDuration) {
        Self::check_started(g);
        let set = self.state_mask(set_flags);
        let reset = self.state_mask(reset_flags);
        let id = Self::update_enode(g, n);
        if !g.nodes.contains_key(&id) {
            if set == 0 {
                return;
            }
            let node = self.new_node(g, n);
            g.nodes.insert(id, node);
        }
        let (old_state, new_state, changed) = {
            let node = g.nodes.get_mut(&id).unwrap();
            let old_state = node.state;
            let new_state = (node.state & !reset) | set;
            node.state = new_state;
            // Remove the timeout callbacks for all reset and set flags, even they are not
            // existent (it's noop).
            self.remove_timeouts(node, set | reset);
            (old_state, new_state, old_state ^ new_state)
        };
        // Register the timeout callback if required
        if timeout.0 != 0 && set != 0 {
            self.add_timeout_inner(g, n, set, timeout);
        }
        if new_state == old_state {
            return;
        }
        let node = g.nodes.get_mut(&id).unwrap();
        if new_state == 0 && node.field_count == 0 {
            let was_db = node.db;
            g.nodes.remove(&id);
            if was_db {
                self.delete_node(id);
            }
        } else if changed & self.save_flags != 0 {
            node.dirty = true;
        }
        let subs = g.state_subs.clone();
        let setup = self.setup.clone();
        let n = n.clone();
        g.op_pending.push(Box::new(move || {
            for sub in subs.iter() {
                if changed & sub.mask != 0 {
                    (sub.callback)(
                        &n,
                        Flags { mask: old_state & sub.mask, setup: Some(setup.clone()) },
                        Flags { mask: new_state & sub.mask, setup: Some(setup.clone()) },
                    );
                }
            }
        }));
    }

    /// Go `opCheck`: checks whether an operation is active.
    fn op_check(g: &Inner) {
        if !g.op_flag {
            panic!("Operation has not started");
        }
    }

    /// Go `opStart`: waits until other operations are finished and starts a new one.
    fn op_start<'a>(&'a self, mut g: MutexGuard<'a, Inner>) -> (MutexGuard<'a, Inner>, bool) {
        while g.op_flag {
            g = self.op_wait.wait(g).unwrap();
        }
        if g.closed {
            return (g, false);
        }
        g.op_flag = true;
        (g, true)
    }

    /// Go `opFinish`: finishes the current operation by running all pending callbacks.
    /// Callbacks resulting from a state/field change performed in a previous callback are
    /// always put at the end of the pending list and therefore processed after all callbacks
    /// resulting from the previous state/field change.
    fn op_finish<'a>(&'a self, mut g: MutexGuard<'a, Inner>) -> MutexGuard<'a, Inner> {
        while !g.op_pending.is_empty() {
            let list = std::mem::take(&mut g.op_pending);
            drop(g);
            for cb in list {
                cb();
            }
            g = self.guard();
        }
        g.op_flag = false;
        self.op_wait.notify_all();
        g
    }

    /// Go `Operation`: calls the given function as an operation callback. This allows the
    /// caller to start an operation with multiple initial changes. The same rules apply as
    /// for subscription callbacks.
    pub fn operation<F: FnOnce()>(&self, f: F) -> Result<(), Error> {
        let g = self.guard();
        let (g, started) = self.op_start(g);
        drop(g);
        if !started {
            return Err(Error::Closed);
        }
        f();
        let g = self.guard();
        let g = self.op_finish(g);
        drop(g);
        Ok(())
    }

    /// Go `offlineCallbacks`: calls state update callbacks at startup or shutdown.
    fn offline_callbacks(g: &mut Inner, start: bool, setup: &Arc<SetupShared>) {
        let list = std::mem::take(&mut g.offline_callback_list);
        for cb in list {
            let subs = g.state_subs.clone();
            let field_subs: Vec<Arc<Vec<FieldCallback>>> = g.fields.iter().map(|f| f.subs.clone()).collect();
            let setup = setup.clone();
            g.op_pending.push(Box::new(move || {
                let flags = |mask: u64| Flags { mask, setup: Some(setup.clone()) };
                for sub in subs.iter() {
                    let off_state = OFFLINE_STATE & sub.mask;
                    let on_state = cb.state & sub.mask;
                    if off_state == on_state {
                        continue;
                    }
                    if start {
                        (sub.callback)(&cb.node, flags(off_state), flags(on_state));
                    } else {
                        (sub.callback)(&cb.node, flags(on_state), flags(off_state));
                    }
                }
                for (i, f) in cb.fields.iter().enumerate() {
                    let Some(f) = f else { continue };
                    if field_subs[i].is_empty() {
                        continue;
                    }
                    for fsub in field_subs[i].iter() {
                        if start {
                            fsub(&cb.node, flags(OFFLINE_STATE), None, Some(f));
                        } else {
                            fsub(&cb.node, flags(OFFLINE_STATE), Some(f), None);
                        }
                    }
                }
            }));
        }
    }

    /// Go `AddTimeout`: adds a node state timeout associated to the given state flag(s).
    /// After the specified time interval, the relevant states will be reset.
    pub fn add_timeout(&self, n: &Node, flags: &Flags, timeout: QDuration) -> Result<(), Error> {
        let mut g = self.guard();
        Self::check_started(&g);
        if g.closed {
            return Err(Error::Closed);
        }
        let mask = self.state_mask(flags);
        self.add_timeout_inner(&mut g, n, mask, timeout);
        Ok(())
    }

    /// Go `addTimeout`.
    fn add_timeout_inner(&self, g: &mut Inner, n: &Node, mut mask: u64, timeout: QDuration) {
        let id = Self::update_enode(g, n);
        let Some(node) = g.nodes.get_mut(&id) else {
            return;
        };
        mask &= node.state;
        if mask == 0 {
            return;
        }
        self.remove_timeouts(node, mask);
        let t_mask = Arc::new(AtomicU64::new(mask));
        let weak = self.weak_self.clone();
        let setup = self.setup.clone();
        let (n2, m2) = (n.clone(), t_mask.clone());
        let timer = self.clock.after_func(
            timeout,
            Box::new(move || {
                if let Some(ns) = weak.upgrade() {
                    let reset = Flags { mask: m2.load(Ordering::SeqCst), setup: Some(setup) };
                    let _ = ns.set_state(&n2, &Flags::default(), &reset, QDuration(0));
                }
            }),
        );
        node.timeouts.push(NodeStateTimeout { mask: t_mask, timer });
        if mask & self.save_flags != 0 {
            node.dirty = true;
        }
    }

    /// Go `removeTimeouts`: removes node state timeouts associated to the given state
    /// flag(s). If a timeout was associated to multiple flags which are not all included in
    /// the specified remove mask then only the included flags are de-associated and the
    /// timer stays active.
    fn remove_timeouts(&self, node: &mut NodeInfo, mask: u64) {
        let mut i = 0;
        while i < node.timeouts.len() {
            let t = &node.timeouts[i];
            let t_mask = t.mask.load(Ordering::SeqCst);
            let matched = t_mask & mask;
            if matched == 0 {
                i += 1;
                continue;
            }
            t.mask.store(t_mask - matched, Ordering::SeqCst);
            if t_mask - matched != 0 {
                i += 1;
                continue;
            }
            t.timer.stop();
            node.timeouts.swap_remove(i);
            if matched & self.save_flags != 0 {
                node.dirty = true;
            }
        }
    }

    /// Go `GetField`: retrieves the given field of the given node. Note that when used in a
    /// subscription callback the result can be out of sync with the state change represented
    /// by the callback parameters so extra safety checks might be necessary.
    pub fn get_field(&self, n: &Node, field: &Field) -> Option<FieldValue> {
        let mut g = self.guard();
        Self::check_started(&g);
        if g.closed {
            return None;
        }
        let id = Self::update_enode(&mut g, n);
        let idx = self.field_index(field);
        g.nodes.get(&id).and_then(|node| node.fields[idx].clone())
    }

    /// Go `GetState`: retrieves the current state of the given node. Note that when used in
    /// a subscription callback the result can be out of sync with the state change
    /// represented by the callback parameters so extra safety checks might be necessary.
    pub fn get_state(&self, n: &Node) -> Flags {
        let mut g = self.guard();
        Self::check_started(&g);
        if g.closed {
            return Flags::default();
        }
        let id = Self::update_enode(&mut g, n);
        match g.nodes.get(&id) {
            Some(node) => self.flags(node.state),
            None => Flags::default(),
        }
    }

    /// Go `SetField`: sets the given field of the given node (`None` clears it) and blocks
    /// until the operation is finished.
    pub fn set_field(&self, n: &Node, field: &Field, value: Option<FieldValue>) -> Result<(), Error> {
        let g = self.guard();
        let (mut g, ok) = self.op_start(g);
        if !ok {
            return Err(Error::Closed);
        }
        let r = self.set_field_inner(&mut g, n, field, value);
        let g = self.op_finish(g);
        drop(g);
        r
    }

    /// Go `SetFieldSub`: sets the given field of the given node without blocking (should be
    /// called from a subscription/operation callback).
    pub fn set_field_sub(&self, n: &Node, field: &Field, value: Option<FieldValue>) -> Result<(), Error> {
        let mut g = self.guard();
        Self::op_check(&g);
        self.set_field_inner(&mut g, n, field, value)
    }

    fn set_field_inner(&self, g: &mut Inner, n: &Node, field: &Field, value: Option<FieldValue>) -> Result<(), Error> {
        Self::check_started(g);
        let id = Self::update_enode(g, n);
        if !g.nodes.contains_key(&id) {
            if value.is_none() {
                return Ok(());
            }
            let node = self.new_node(g, n);
            g.nodes.insert(id, node);
        }
        let field_index = self.field_index(field);
        let (ftype, ftype_name, has_encode) = {
            let f = &g.fields[field_index];
            (f.def.ftype, f.def.ftype_name, f.def.encode.is_some())
        };
        if let Some(v) = &value {
            if v.type_id() != ftype {
                log::error_v("Invalid field type", &[("required", (ftype_name.to_string()).into())]);
                return Err(Error::InvalidField);
            }
        }
        let node = g.nodes.get_mut(&id).unwrap();
        let old_value = node.fields[field_index].clone();
        if value == old_value {
            return Ok(());
        }
        if old_value.is_some() {
            node.field_count -= 1;
        }
        if value.is_some() {
            node.field_count += 1;
        }
        node.fields[field_index] = value.clone();
        if node.state == 0 && node.field_count == 0 {
            let was_db = node.db;
            g.nodes.remove(&id);
            if was_db {
                self.delete_node(id);
            }
        } else if has_encode {
            node.dirty = true;
        }
        let state = g.nodes.get(&id).map(|n| n.state).unwrap_or(0);
        let subs = g.fields[field_index].subs.clone();
        let setup = self.setup.clone();
        let n = n.clone();
        g.op_pending.push(Box::new(move || {
            for cb in subs.iter() {
                cb(&n, Flags { mask: state, setup: Some(setup.clone()) }, old_value.as_ref(), value.as_ref());
            }
        }));
        Ok(())
    }

    /// Go `ForEach`: calls the callback for each node having all of the required and none of
    /// the disabled flags set. Note that this callback is not an operation callback but
    /// `for_each` can be called from an `operation` callback or `operation` can also be
    /// called from a `for_each` callback if necessary.
    pub fn for_each<F: FnMut(&Node, Flags)>(&self, require_flags: &Flags, disable_flags: &Flags, mut cb: F) {
        let g = self.guard();
        Self::check_started(&g);
        let require = self.state_mask(require_flags);
        let disable = self.state_mask(disable_flags);
        let callbacks: Vec<(Node, u64)> = g
            .nodes
            .values()
            .filter(|node| node.state & require == require && node.state & disable == 0)
            .map(|node| (node.node.clone(), node.state & (require | disable)))
            .collect();
        drop(g);
        for (n, state) in callbacks {
            cb(&n, self.flags(state));
        }
    }

    /// Go `GetNode`: returns the enode currently associated with the given ID.
    pub fn get_node(&self, id: &ID) -> Option<Node> {
        let g = self.guard();
        Self::check_started(&g);
        g.nodes.get(id).map(|n| n.node.clone())
    }

    /// Go `AddLogMetrics`: adds logging and/or metrics for nodes entering, exiting and
    /// currently being in a given set specified by required and disabled state flags.
    pub fn add_log_metrics(
        &self,
        require_flags: &Flags,
        disable_flags: &Flags,
        name: &str,
        in_meter: Option<Arc<dyn Meter>>,
        out_meter: Option<Arc<dyn Meter>>,
        gauge: Option<Arc<dyn Gauge>>,
    ) {
        let count = Arc::new(AtomicI64::new(0));
        let (require, disable) = (require_flags.clone(), disable_flags.clone());
        let name = name.to_string();
        self.subscribe_state(
            &require_flags.or(disable_flags),
            Arc::new(move |n: &Node, old_state: Flags, new_state: Flags| {
                let old_match = old_state.has_all(&require) && old_state.has_none(&disable);
                let new_match = new_state.has_all(&require) && new_state.has_none(&disable);
                if new_match == old_match {
                    return;
                }
                let c;
                if new_match {
                    c = count.fetch_add(1, Ordering::SeqCst) + 1;
                    if !name.is_empty() {
                        log::debug_v("Node entered", &[("set", (name.clone()).into()), ("id", crate::log::LogVal::id(&n.id())), ("count", (c.to_string()).into())]);
                    }
                    if let Some(m) = &in_meter {
                        m.mark(1);
                    }
                } else {
                    c = count.fetch_sub(1, Ordering::SeqCst) - 1;
                    if !name.is_empty() {
                        log::debug_v("Node left", &[("set", (name.clone()).into()), ("id", crate::log::LogVal::id(&n.id())), ("count", (c.to_string()).into())]);
                    }
                    if let Some(m) = &out_meter {
                        m.mark(1);
                    }
                }
                if let Some(g) = &gauge {
                    g.update(c);
                }
            }),
        );
    }

    /// Number of state flags defined by the setup (including the offline flag).
    pub fn flag_count(&self) -> usize {
        self.flag_count
    }
}

#[cfg(test)]
#[path = "nodestate_tests.rs"]
mod tests;
