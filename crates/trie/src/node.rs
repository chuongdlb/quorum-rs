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

/// Go `fullNode`.
#[derive(Clone, Debug, Default)]
pub(crate) struct FullNode {
    /// Actual trie node data to encode/decode
    pub children: [Option<Node>; 17],
    pub flags: NodeFlag,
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
        for (i, node) in self.children.iter().enumerate() {
            match node {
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
    let mut n = FullNode { children: Default::default(), flags: NodeFlag::clean(hash.copied()) };
    for i in 0..16 {
        let (cld, rest) = decode_ref(elems).map_err(|e| e.wrap(format!("[{}]", i)))?;
        n.children[i] = cld;
        elems = rest;
    }
    let (val, _) = split_string(elems).map_err(|e| DecodeError::plain(e.to_string()))?;
    if !val.is_empty() {
        n.children[16] = Some(Node::new_value(val));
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
