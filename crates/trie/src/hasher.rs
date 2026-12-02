//! Port of `trie/hasher.go`.
//!
//! The Go hasher collapses a node (compact keys, hashed children) and RLP encodes it. Here the
//! collapsed form is never materialised: the node is encoded straight from the expanded tree.
//! The resulting bytes, hashes and the "cache the hash in the (copy-on-write) node" behaviour
//! are identical. Hashing is sequential (the parallel mode of Go only changes timing).

use std::sync::Arc;

use quorum_common::{keccak256, Hash};

use crate::encoding::hex_to_compact_into;
use crate::node::{FullNode, Node, ShortNode};

/// Room reserved in front of a node payload so the list header can be written in place.
pub(crate) const LIST_GAP: usize = 9;

/// Appends `data` as an RLP string.
#[inline]
pub(crate) fn push_string(buf: &mut Vec<u8>, data: &[u8]) {
    if data.len() == 1 && data[0] < 0x80 {
        buf.push(data[0]);
    } else {
        push_header(buf, data.len(), 0x80, 0xb7);
        buf.extend_from_slice(data);
    }
}

#[inline]
fn push_header(buf: &mut Vec<u8>, len: usize, short: u8, long: u8) {
    if len < 56 {
        buf.push(short + len as u8);
    } else {
        let be = (len as u64).to_be_bytes();
        let skip = be.iter().take_while(|b| **b == 0).count();
        buf.push(long + (8 - skip) as u8);
        buf.extend_from_slice(&be[skip..]);
    }
}

/// Appends a 32 byte hash as an RLP string.
#[inline]
pub(crate) fn push_hash(buf: &mut Vec<u8>, h: &Hash) {
    buf.push(0xa0);
    buf.extend_from_slice(&h.0);
}

/// Starts a node buffer: reserves the header gap.
#[inline]
pub(crate) fn begin(buf: &mut Vec<u8>) {
    buf.clear();
    buf.extend_from_slice(&[0u8; LIST_GAP]);
}

/// Writes the list header in front of the payload and returns the start index of the full
/// encoding inside `buf`.
#[inline]
pub(crate) fn finish_list(buf: &mut Vec<u8>) -> usize {
    let payload = buf.len() - LIST_GAP;
    let mut hdr = [0u8; 9];
    let hl;
    if payload < 56 {
        hdr[0] = 0xc0 + payload as u8;
        hl = 1;
    } else {
        let be = (payload as u64).to_be_bytes();
        let skip = be.iter().take_while(|b| **b == 0).count();
        hdr[0] = 0xf7 + (8 - skip) as u8;
        hdr[1..1 + 8 - skip].copy_from_slice(&be[skip..]);
        hl = 1 + 8 - skip;
    }
    let start = LIST_GAP - hl;
    buf[start..LIST_GAP].copy_from_slice(&hdr[..hl]);
    start
}

/// An embedded node encoding (shorter than 32 bytes).
#[derive(Clone, Copy)]
pub(crate) struct Embedded {
    len: u8,
    buf: [u8; 32],
}

impl Embedded {
    pub(crate) fn new(enc: &[u8]) -> Embedded {
        debug_assert!(enc.len() < 32);
        let mut buf = [0u8; 32];
        buf[..enc.len()].copy_from_slice(enc);
        Embedded { len: enc.len() as u8, buf }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }
}

/// Result of hashing a node: its hash, or its RLP when it is too small to be hashed.
#[derive(Clone, Copy)]
pub(crate) enum HashRef {
    Hash(Hash),
    Embedded(Embedded),
}

/// Go `hasher` (without the parallel mode).
#[derive(Default)]
pub(crate) struct Hasher {
    pool: Vec<Vec<u8>>,
}

impl Hasher {
    pub fn new() -> Hasher {
        Hasher { pool: Vec::new() }
    }

    pub(crate) fn take(&mut self) -> Vec<u8> {
        let mut b = self.pool.pop().unwrap_or_else(|| Vec::with_capacity(560));
        begin(&mut b);
        b
    }

    pub(crate) fn give(&mut self, b: Vec<u8>) {
        self.pool.push(b);
    }

    /// Appends the (collapsed) reference of `child` to a node payload.
    fn push_child(&mut self, buf: &mut Vec<u8>, child: Option<&Node>) {
        match child {
            None => buf.push(0x80),
            Some(Node::Hash(h)) => push_hash(buf, h),
            Some(Node::Value(v)) => push_string(buf, v),
            Some(n) => match self.hash(n, false) {
                HashRef::Hash(h) => push_hash(buf, &h),
                HashRef::Embedded(e) => buf.extend_from_slice(e.as_slice()),
            },
        }
    }

    /// Encodes a short node into `buf` (header gap included), hashing its child subtree.
    fn encode_short(&mut self, n: &ShortNode, buf: &mut Vec<u8>) -> usize {
        let mut ck = [0u8; 40];
        let mut tmp = Vec::new();
        let compact: &[u8] = if n.key.len() <= 64 {
            // Avoid the heap for the usual key sizes.
            let mut v = SmallVec::new(&mut ck);
            v.fill(&n.key);
            let len = v.len;
            &ck[..len]
        } else {
            hex_to_compact_into(&n.key, &mut tmp);
            &tmp
        };
        push_string(buf, compact);
        match &n.val {
            None => buf.push(0xc0), // nil interface encodes as an empty list
            Some(v) => self.push_child(buf, Some(v)),
        }
        finish_list(buf)
    }

    fn encode_full(&mut self, n: &FullNode, buf: &mut Vec<u8>) -> usize {
        for i in 0..16 {
            self.push_child(buf, n.children[i].as_ref());
        }
        match &n.children[16] {
            None => buf.push(0x80),
            Some(Node::Value(v)) => push_string(buf, v),
            Some(Node::Hash(h)) => push_hash(buf, h),
            Some(other) => {
                // Not a valid trie, mirror Go which encodes whatever node sits there.
                self.push_child(buf, Some(other))
            }
        }
        finish_list(buf)
    }

    /// Go `hasher.hash`: collapses a node down into a hash node (or its embedded encoding when
    /// shorter than 32 bytes and not `force`d), caching the computed hash inside the node.
    pub fn hash(&mut self, n: &Node, force: bool) -> HashRef {
        match n {
            Node::Full(f) => {
                if let Some(h) = f.flags.hash.get() {
                    return HashRef::Hash(*h);
                }
                let mut buf = self.take();
                let start = self.encode_full(f, &mut buf);
                let res = Self::finish(&buf[start..], force);
                if let HashRef::Hash(h) = res {
                    let _ = f.flags.hash.set(h);
                }
                self.give(buf);
                res
            }
            Node::Short(s) => {
                if let Some(h) = s.flags.hash.get() {
                    return HashRef::Hash(*h);
                }
                let mut buf = self.take();
                let start = self.encode_short(s, &mut buf);
                let res = Self::finish(&buf[start..], force);
                if let HashRef::Hash(h) = res {
                    let _ = s.flags.hash.set(h);
                }
                self.give(buf);
                res
            }
            // Value and hash nodes don't have children so they're left as were.
            Node::Hash(h) => HashRef::Hash(*h),
            Node::Value(_) => panic!("hash called on a value node"),
        }
    }

    fn finish(enc: &[u8], force: bool) -> HashRef {
        if enc.len() < 32 && !force {
            HashRef::Embedded(Embedded::new(enc)) // Nodes smaller than 32 bytes are stored inside their parent
        } else {
            HashRef::Hash(keccak256(enc))
        }
    }

    /// Hash of the trie root (always forced); `None` is the empty trie.
    pub fn hash_root(&mut self, root: Option<&Node>) -> Hash {
        match root {
            None => quorum_common::EMPTY_ROOT_HASH,
            Some(n) => match self.hash(n, true) {
                HashRef::Hash(h) => h,
                HashRef::Embedded(_) => unreachable!("forced hash"),
            },
        }
    }

    /// Go `hasher.proofHash`: returns the RLP of the collapsed node and, if that encoding is
    /// 32 bytes or longer, its hash (otherwise the node is embedded in its parent).
    /// Value and hash nodes are passed through.
    pub fn proof_hash(&mut self, n: &Node) -> (Vec<u8>, Option<Hash>) {
        let mut buf = self.take();
        let start = match n {
            Node::Short(s) => self.encode_short(s, &mut buf),
            Node::Full(f) => self.encode_full(f, &mut buf),
            Node::Hash(h) => {
                self.give(buf);
                let mut enc = Vec::with_capacity(33);
                push_hash(&mut enc, h);
                return (enc, Some(*h));
            }
            Node::Value(v) => {
                self.give(buf);
                let mut enc = Vec::with_capacity(v.len() + 9);
                push_string(&mut enc, v);
                return (enc, None);
            }
        };
        let enc = buf[start..].to_vec();
        self.give(buf);
        let hashed = if enc.len() < 32 { None } else { Some(keccak256(&enc)) };
        (enc, hashed)
    }
}

/// Fixed size compact key builder (hex keys longer than 64 nibbles fall back to the heap).
struct SmallVec<'a> {
    buf: &'a mut [u8; 40],
    len: usize,
}

impl<'a> SmallVec<'a> {
    fn new(buf: &'a mut [u8; 40]) -> Self {
        SmallVec { buf, len: 0 }
    }

    fn fill(&mut self, hex: &[u8]) {
        let mut hex = hex;
        let mut first = 0u8;
        if crate::encoding::has_term(hex) {
            first = 1 << 5;
            hex = &hex[..hex.len() - 1];
        }
        if hex.len() & 1 == 1 {
            first |= 1 << 4;
            first |= hex[0];
            hex = &hex[1..];
        }
        self.buf[0] = first;
        let mut bi = 1;
        let mut i = 0;
        while i < hex.len() {
            self.buf[bi] = hex[i] << 4 | hex[i + 1];
            bi += 1;
            i += 2;
        }
        self.len = bi;
    }
}

/// Convenience: embedded/hashed reference of a node used by callers that only need the hash.
#[allow(dead_code)]
pub(crate) fn node_arc_ptr_eq(a: &Option<Node>, b: &Option<Node>) -> bool {
    match (a, b) {
        (Some(Node::Full(x)), Some(Node::Full(y))) => Arc::ptr_eq(x, y),
        (Some(Node::Short(x)), Some(Node::Short(y))) => Arc::ptr_eq(x, y),
        _ => false,
    }
}
