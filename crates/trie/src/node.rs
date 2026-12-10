//! Port of `trie/node.go`: the in-memory trie node types and the RLP node decoder.

use std::fmt;
use std::sync::{Arc, OnceLock};

use quorum_common::Hash;
use quorum_rlp::{count_values, split, split_list, split_string, Kind};

use crate::encoding::{compact_to_hex, has_term};

pub(crate) const HASH_LEN: usize = 32;

const INDICES: [&str; 17] =
    ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "a", "b", "c", "d", "e", "f", "[17]"];

/// Go `nodeFlag`: caching-related metadata about a node.
///
/// The hash is cached through a `OnceLock` so that hashing only needs shared access to
/// the (copy-on-write, `Arc`-shared) node tree. A freshly built or modified node always
/// starts with an empty cache.
#[derive(Clone, Debug, Default)]
pub(crate) struct NodeFlag {
    /// cached hash of the node (may be unset)
    pub hash: OnceLock<Hash>,
    /// whether the node has changes that must be written to the database
    pub dirty: bool,
}

impl NodeFlag {
    /// Go `Trie.newFlag`: the cache flag value for a newly created node.
    pub fn new_dirty() -> NodeFlag {
        NodeFlag { hash: OnceLock::new(), dirty: true }
    }

    /// Flags of a node loaded from the database (clean, with a known hash).
    pub fn clean(hash: Option<Hash>) -> NodeFlag {
        let cell = OnceLock::new();
        if let Some(h) = hash {
            let _ = cell.set(h);
        }
        NodeFlag { hash: cell, dirty: false }
    }
}

/// Go `fullNode`: 17 child slots (16 nibbles plus the value slot). Only the occupied slots are
/// stored: a bitmap of the occupied indices and the children in index order. Almost every full
/// node of a state trie has far fewer than 17 children, so this is several times smaller than
/// an array of 17 optional nodes.
#[derive(Clone, Debug, Default)]
pub(crate) struct FullNode {
    mask: u32,
    kids: Vec<Node>,
    pub flags: NodeFlag,
}

impl FullNode {
    pub fn new(flags: NodeFlag) -> FullNode {
        FullNode { mask: 0, kids: Vec::new(), flags }
    }

    #[inline]
    fn pos(&self, i: usize) -> usize {
        (self.mask & ((1u32 << i) - 1)).count_ones() as usize
    }

    /// The child in slot `i`.
    #[inline]
    pub fn get(&self, i: usize) -> Option<&Node> {
        if self.mask & (1 << i) == 0 {
            None
        } else {
            Some(&self.kids[self.pos(i)])
        }
    }

    /// The child in slot `i` (cloned: a reference count increment).
    #[inline]
    pub fn child(&self, i: usize) -> Option<Node> {
        self.get(i).cloned()
    }

    #[inline]
    pub fn is_some(&self, i: usize) -> bool {
        self.mask & (1 << i) != 0
    }

    /// Sets slot `i`.
    pub fn set(&mut self, i: usize, n: Option<Node>) {
        let has = self.mask & (1 << i) != 0;
        match (has, n) {
            (true, Some(n)) => {
                let p = self.pos(i);
                self.kids[p] = n;
            }
            (true, None) => {
                let p = self.pos(i);
                self.kids.remove(p);
                self.mask &= !(1 << i);
            }
            (false, Some(n)) => {
                let p = self.pos(i);
                self.kids.reserve_exact(1);
                self.kids.insert(p, n);
                self.mask |= 1 << i;
            }
            (false, None) => {}
        }
    }

    /// Removes and returns the child in slot `i`.
    pub fn take(&mut self, i: usize) -> Option<Node> {
        if self.mask & (1 << i) == 0 {
            return None;
        }
        let p = self.pos(i);
        self.mask &= !(1 << i);
        Some(self.kids.remove(p))
    }

    /// Mutable access to an occupied slot.
    #[inline]
    pub fn get_mut(&mut self, i: usize) -> Option<&mut Node> {
        if self.mask & (1 << i) == 0 {
            None
        } else {
            let p = self.pos(i);
            Some(&mut self.kids[p])
        }
    }

    /// Runs `f` on the (possibly empty) slot `i` and stores the result back.
    pub fn with_slot<R>(&mut self, i: usize, f: impl FnOnce(&mut Option<Node>) -> R) -> R {
        let mut slot = self.take(i);
        let r = f(&mut slot);
        self.set(i, slot);
        r
    }

    /// Moves the children in slots 0..16 out of the node (slot 16 stays).
    pub fn take_children(&mut self) -> [Option<Node>; 16] {
        let mut out: [Option<Node>; 16] = Default::default();
        let mut m = self.mask & 0xffff;
        let mut kids = std::mem::take(&mut self.kids);
        let has16 = self.mask & (1 << 16) != 0;
        let last = if has16 { kids.pop() } else { None };
        for (i, k) in (0..16).filter(|i| m & (1 << i) != 0).zip(kids) {
            out[i] = Some(k);
        }
        m = 0;
        if let Some(l) = last {
            self.kids.push(l);
            m = 1 << 16;
        }
        self.mask = m;
        out
    }

    /// Clones the children in slots 0..16.
    pub fn clone_children(&self) -> [Option<Node>; 16] {
        let mut out: [Option<Node>; 16] = Default::default();
        for (i, k) in self.iter() {
            if i < 16 {
                out[i] = Some(k.clone());
            }
        }
        out
    }

    /// Occupied slots in index order.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &Node)> + '_ {
        let mut m = self.mask;
        let mut k = self.kids.iter();
        std::iter::from_fn(move || {
            if m == 0 {
                return None;
            }
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            Some((i, k.next().unwrap()))
        })
    }
}

/// Go `shortNode`.
#[derive(Clone, Debug)]
pub(crate) struct ShortNode {
    /// Key in hex (nibble) form, optionally terminated by 0x10.
    pub key: Vec<u8>,
    /// `None` only for the (invalid) decoded form `[key, ""]`, which Go keeps as a nil Val.
    pub val: Option<Node>,
    pub flags: NodeFlag,
}

/// Go `node`. `None` (`Option<Node>`) stands for the Go nil node.
#[derive(Clone)]
pub(crate) enum Node {
    Full(Arc<FullNode>),
    Short(Arc<ShortNode>),
    /// Go `hashNode`: always 32 bytes in a live trie.
    Hash(Hash),
    /// Go `valueNode`.
    Value(Arc<[u8]>),
}

impl Node {
    /// Go `node.cache()`: the cached hash and the dirty flag.
    pub fn cache(&self) -> (Option<Hash>, bool) {
        match self {
            Node::Full(n) => (n.flags.hash.get().copied(), n.flags.dirty),
            Node::Short(n) => (n.flags.hash.get().copied(), n.flags.dirty),
            Node::Hash(_) | Node::Value(_) => (None, true),
        }
    }

    pub fn new_short(key: Vec<u8>, val: Node, flags: NodeFlag) -> Node {
        Node::Short(Arc::new(ShortNode { key, val: Some(val), flags }))
    }

    pub fn new_value(v: &[u8]) -> Node {
        Node::Value(Arc::from(v))
    }

    /// Go `fstring`.
    pub fn fstring(&self, ind: &str) -> String {
        match self {
            Node::Full(n) => n.fstring(ind),
            Node::Short(n) => format!(
                "{{{}: {}}} ",
                hex::encode(&n.key),
                match &n.val {
                    Some(v) => v.fstring(&format!("{}  ", ind)),
                    None => "<nil>".to_string(),
                }
            ),
            Node::Hash(h) => format!("<{}> ", hex::encode(h.0)),
            Node::Value(v) => format!("{} ", hex::encode(v)),
        }
    }
}

impl FullNode {
    pub fn fstring(&self, ind: &str) -> String {
        let mut resp = format!("[\n{}  ", ind);
        for i in 0..17 {
            match self.get(i) {
                None => resp += &format!("{}: <nil> ", INDICES[i]),
                Some(n) => resp += &format!("{}: {}", INDICES[i], n.fstring(&format!("{}  ", ind))),
            }
        }
        resp + &format!("\n{}] ", ind)
    }
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.fstring(""))
    }
}

/// Go `decodeError`: wraps a decoding error with information about the path to the
/// invalid child node (for debugging encoding issues).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    what: String,
    stack: Vec<String>,
}

impl DecodeError {
    fn plain(what: impl Into<String>) -> DecodeError {
        DecodeError { what: what.into(), stack: Vec::new() }
    }

    /// Go `wrapError`.
    fn wrap(mut self, ctx: impl Into<String>) -> DecodeError {
        self.stack.push(ctx.into());
        self
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.stack.is_empty() {
            f.write_str(&self.what)
        } else {
            write!(f, "{} (decode path: {})", self.what, self.stack.join("<-"))
        }
    }
}

impl std::error::Error for DecodeError {}

/// Go `mustDecodeNode`.
pub(crate) fn must_decode_node(hash: Option<&Hash>, buf: &[u8]) -> Node {
    match decode_node(hash, buf) {
        Ok(n) => n,
        Err(e) => {
            let h = hash.map(|h| hex::encode(h.0)).unwrap_or_default();
            panic!("node {}: {}", h, e)
        }
    }
}

/// Go `decodeNode`: parses the RLP encoding of a trie node.
pub(crate) fn decode_node(hash: Option<&Hash>, buf: &[u8]) -> Result<Node, DecodeError> {
    if buf.is_empty() {
        return Err(DecodeError::plain("unexpected EOF"));
    }
    let (elems, _) = split_list(buf).map_err(|e| DecodeError::plain(format!("decode error: {}", e)))?;
    // The CountValues error is ignored in Go and yields a count of zero.
    let c = count_values(elems).unwrap_or(0);
    match c {
        2 => decode_short(hash, elems).map_err(|e| e.wrap("short")),
        17 => decode_full(hash, elems).map_err(|e| e.wrap("full")),
        _ => Err(DecodeError::plain(format!("invalid number of list elements: {}", c))),
    }
}

fn decode_short(hash: Option<&Hash>, elems: &[u8]) -> Result<Node, DecodeError> {
    let (kbuf, rest) = split_string(elems).map_err(|e| DecodeError::plain(e.to_string()))?;
    let flag = NodeFlag::clean(hash.copied());
    let key = compact_to_hex(kbuf);
    if has_term(&key) {
        // value node
        let (val, _) =
            split_string(rest).map_err(|e| DecodeError::plain(format!("invalid value node: {}", e)))?;
        return Ok(Node::new_short(key, Node::new_value(val), flag));
    }
    let (r, _) = decode_ref(rest).map_err(|e| e.wrap("val"))?;
    Ok(Node::Short(Arc::new(ShortNode { key, val: r, flags: flag })))
}

fn decode_full(hash: Option<&Hash>, mut elems: &[u8]) -> Result<Node, DecodeError> {
    let mut n = FullNode::new(NodeFlag::clean(hash.copied()));
    for i in 0..16 {
        let (cld, rest) = decode_ref(elems).map_err(|e| e.wrap(format!("[{}]", i)))?;
        if cld.is_some() {
            n.kids.push(cld.unwrap());
            n.mask |= 1 << i;
        }
        elems = rest;
    }
    let (val, _) = split_string(elems).map_err(|e| DecodeError::plain(e.to_string()))?;
    if !val.is_empty() {
        n.set(16, Some(Node::new_value(val)));
    }
    Ok(Node::Full(Arc::new(n)))
}

fn decode_ref(buf: &[u8]) -> Result<(Option<Node>, &[u8]), DecodeError> {
    let (kind, val, rest) = split(buf).map_err(|e| DecodeError::plain(e.to_string()))?;
    match kind {
        Kind::List => {
            // 'embedded' node reference. The encoding must be smaller
            // than a hash in order to be valid.
            let size = buf.len() - rest.len();
            if size > HASH_LEN {
                return Err(DecodeError::plain(format!(
                    "oversized embedded node (size is {} bytes, want size < {})",
                    size, HASH_LEN
                )));
            }
            let n = decode_node(None, buf)?;
            Ok((Some(n), rest))
        }
        Kind::String if val.is_empty() => Ok((None, rest)), // empty node
        Kind::String if val.len() == 32 => {
            let mut h = [0u8; 32];
            h.copy_from_slice(val);
            Ok((Some(Node::Hash(Hash(h))), rest))
        }
        _ => Err(DecodeError::plain(format!("invalid RLP string size {} (want 0 or 32)", val.len()))),
    }
}
