//! Port of `trie/committer.go`.
//!
//! Go's committer collapses a node (compact key, children replaced by their hash or embedded
//! collapsed node), stores the collapsed node in the trie database and reports leaves to the
//! optional callback. Here the collapsed node is represented by its RLP encoding, which is
//! exactly what the database keeps. The leaf callback of Go runs on a second goroutine fed by
//! a channel; it only ever sees leaves in commit order, so it is invoked inline here.

use quorum_common::Hash;

use crate::database::Database;
use crate::encoding::hex_to_compact_into;
use crate::hasher::{finish_list, push_hash, push_string, Embedded, HashRef, Hasher};
use std::sync::Arc;

use crate::node::{FullNode, Node, ShortNode};
use crate::trie::LeafCallback;

/// Go `committer`.
pub(crate) struct Committer<'a, 'b> {
    onleaf: Option<&'a mut LeafCallback<'b>>,
    hasher: Hasher,
}

/// Size estimate (Go `estimateSize`) of a hash node: `1 + len(hash)`.
const HASH_NODE_SIZE: usize = 33;

impl<'a, 'b> Committer<'a, 'b> {
    pub fn new(onleaf: Option<&'a mut LeafCallback<'b>>) -> Self {
        Committer { onleaf, hasher: Hasher::new() }
    }

    /// Go `committer.Commit`: collapses the root node down into a hash node and inserts it
    /// (and all dirty nodes below it) into the database.
    ///
    /// The nodes of `n` that nobody else references are consumed: they are released as soon as
    /// they have been written to the database, which keeps the peak memory of a commit close to
    /// the size of the trie instead of trie plus database.
    pub fn commit(&mut self, n: &mut Node, db: &Database) -> Hash {
        match self.commit_node(n, db).0 {
            HashRef::Hash(h) => h,
            HashRef::Embedded(_) => panic!("root node is not hashed"),
        }
    }

    /// Go `committer.commit`: returns the reference a parent embeds for the node together with
    /// Go's size estimate of the (collapsed) node.
    fn commit_node(&mut self, n: &mut Node, db: &Database) -> (HashRef, usize) {
        // if this path is clean, use available cached data
        let (hash, dirty) = n.cache();
        if let Some(h) = hash {
            if !dirty {
                return (HashRef::Hash(h), HASH_NODE_SIZE);
            }
        }
        // Commit children, then parent, and remove the dirty flag.
        match n {
            Node::Short(arc) => {
                // an unshared node hands its child over; a shared one lends a reference
                let mut child = match Arc::get_mut(arc) {
                    Some(sm) if matches!(sm.val, Some(Node::Full(_))) => sm.val.take(),
                    _ => None,
                };
                let s: &ShortNode = &*arc;
                let mut buf = self.hasher.take();
                let mut compact = Vec::with_capacity(s.key.len() / 2 + 1);
                hex_to_compact_into(&s.key, &mut compact);
                push_string(&mut buf, &compact);
                let val_size = match &s.val {
                    // If the child is fullnode, recursively commit. Otherwise it can only be
                    // hashNode or valueNode.
                    Some(Node::Full(_)) | None if child.is_some() => {
                        let (r, size) = self.commit_node(child.as_mut().unwrap(), db);
                        push_ref(&mut buf, &r);
                        size
                    }
                    Some(c @ Node::Full(_)) => {
                        let mut c = c.clone();
                        let (r, size) = self.commit_node(&mut c, db);
                        push_ref(&mut buf, &r);
                        size
                    }
                    Some(Node::Hash(h)) => {
                        push_hash(&mut buf, h);
                        HASH_NODE_SIZE
                    }
                    Some(Node::Value(v)) => {
                        push_string(&mut buf, v);
                        1 + v.len()
                    }
                    Some(c @ Node::Short(_)) => {
                        // Never built by the trie (short nodes are merged); Go leaves the
                        // expanded node in place, hash it the way the hasher does.
                        match self.hasher.hash(c, false) {
                            HashRef::Hash(h) => push_hash(&mut buf, &h),
                            HashRef::Embedded(e) => buf.extend_from_slice(e.as_slice()),
                        }
                        HASH_NODE_SIZE
                    }
                    None => {
                        buf.push(0xc0);
                        0
                    }
                };
                let size = 3 + compact.len() + val_size;
                let start = finish_list(&mut buf);
                let out = self.store(&*n, hash, &buf[start..], size, db);
                self.hasher.give(buf);
                // A parent only sees the hash node (Go `estimateSize(hashNode)`) of a stored
                // child; an embedded child is estimated recursively.
                let reported = if matches!(out, HashRef::Hash(_)) { HASH_NODE_SIZE } else { size };
                (out, reported)
            }
            Node::Full(arc) => {
                // an unshared node hands its children over, a shared one lends references
                let mut kids = match Arc::get_mut(arc) {
                    Some(fm) => fm.take_children(),
                    None => arc.clone_children(),
                };
                let f: &FullNode = &*arc;
                let mut buf = self.hasher.take();
                let mut size = 3;
                for i in 0..16 {
                    match kids[i].as_mut() {
                        None => {
                            buf.push(0x80);
                            size += 1;
                        }
                        // If it's the hashed child, save the hash value directly. Note: it's
                        // impossible that the child in range [0, 15] is a valuenode.
                        Some(Node::Hash(h)) => {
                            push_hash(&mut buf, h);
                            size += HASH_NODE_SIZE;
                        }
                        // Commit the child recursively and store the "hashed" value. Note the
                        // returned node can be some embedded nodes, so it's possible the type
                        // is not hashnode.
                        Some(c) => {
                            if let Node::Value(_) = c {
                                panic!("trie.valueNode: invalid node");
                            }
                            let (r, s) = self.commit_node(c, db);
                            push_ref(&mut buf, &r);
                            size += s;
                            // release the committed subtree right away
                            kids[i] = None;
                        }
                    }
                }
                // For the 17th child, it's possible the type is valuenode.
                match f.get(16) {
                    None => buf.push(0x80),
                    Some(Node::Value(v)) => push_string(&mut buf, v),
                    Some(Node::Hash(h)) => push_hash(&mut buf, h),
                    Some(_) => panic!("invalid 17th child of a full node"),
                }
                let start = finish_list(&mut buf);
                let out = self.store(&*n, hash, &buf[start..], size, db);
                self.hasher.give(buf);
                // A parent only sees the hash node (Go `estimateSize(hashNode)`) of a stored
                // child; an embedded child is estimated recursively.
                let reported = if matches!(out, HashRef::Hash(_)) { HASH_NODE_SIZE } else { size };
                (out, reported)
            }
            Node::Hash(h) => (HashRef::Hash(*h), HASH_NODE_SIZE),
            // nil, valuenode shouldn't be committed
            Node::Value(_) => panic!("trie.valueNode: invalid node"),
        }
    }

    /// Go `committer.store`: hashes the node n and if we have a storage layer specified, it
    /// writes the key/value pair to it and tracks any node->child references as well as any
    /// node->external trie references.
    fn store(&mut self, n: &Node, hash: Option<Hash>, enc: &[u8], size: usize, db: &Database) -> HashRef {
        let Some(hash) = hash else {
            // This was not generated - must be a small node stored in the parent. In theory we
            // should apply the leafCall here if it's not nil (embedded node usually contains
            // value). But small value (less than 32 bytes) is not our target.
            return HashRef::Embedded(Embedded::new(enc));
        };
        // We are pooling the trie nodes into an intermediate memory cache
        db.insert(hash, size, enc.to_vec());
        if let Some(cb) = self.onleaf.as_mut() {
            match n {
                Node::Short(s) => {
                    if let Some(Node::Value(v)) = &s.val {
                        let _ = cb(&[], &[], v, hash);
                    }
                }
                Node::Full(f) => {
                    // For children in range [0, 15], it's impossible to contain valuenode.
                    // Only check the 17th child.
                    if let Some(Node::Value(v)) = f.get(16) {
                        let _ = cb(&[], &[], v, hash);
                    }
                }
                _ => {}
            }
        }
        HashRef::Hash(hash)
    }
}

fn push_ref(buf: &mut Vec<u8>, r: &HashRef) {
    match r {
        HashRef::Hash(h) => push_hash(buf, h),
        HashRef::Embedded(e) => buf.extend_from_slice(e.as_slice()),
    }
}
