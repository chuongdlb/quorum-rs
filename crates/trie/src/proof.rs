//! Port of `trie/proof.go`: Merkle proofs and range proofs.

use std::fmt;
use std::sync::Arc;

use quorum_common::{keccak256, Hash};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{KeyValueReader, KeyValueWriter};

use crate::database::Database;
use crate::encoding::{keybytes_to_hex, prefix_len};
use crate::errors::MissingNodeError;
use crate::hasher::Hasher;
use crate::node::{decode_node, Node, NodeFlag};
use crate::secure_trie::SecureTrie;
use crate::stacktrie::StackTrie;
use crate::trie::Trie;

/// Error of the proof verification functions (Go `fmt.Errorf`/`errors.New` strings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofError(pub String);

impl fmt::Display for ProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProofError {}

fn perr(s: impl Into<String>) -> ProofError {
    ProofError(s.into())
}

impl Trie {
    /// Go `Prove`: constructs a merkle proof for key. The result contains all encoded nodes on
    /// the path to the value at key. The value itself is also included in the last node and
    /// can be retrieved by verifying the proof.
    ///
    /// If the trie does not contain a value for key, the returned proof contains all nodes of
    /// the longest existing prefix of the key (at least the root node), ending with the node
    /// that proves the absence of the key.
    pub fn prove(
        &self,
        key: &[u8],
        mut from_level: u32,
        proof_db: &dyn KeyValueWriter,
    ) -> Result<(), MissingNodeError> {
        // Collect all nodes on the path to key.
        let hexkey = keybytes_to_hex(key);
        let mut key: &[u8] = &hexkey;
        let mut nodes: Vec<Node> = Vec::new();
        let mut tn = self.root_node().cloned();
        while !key.is_empty() && tn.is_some() {
            match tn.take().unwrap() {
                Node::Short(n) => {
                    if key.len() < n.key.len() || n.key[..] != key[..n.key.len()] {
                        // The trie doesn't contain the key.
                        tn = None;
                    } else {
                        tn = n.val.clone();
                        key = &key[n.key.len()..];
                    }
                    nodes.push(Node::Short(n));
                }
                Node::Full(n) => {
                    tn = n.children[key[0] as usize].clone();
                    key = &key[1..];
                    nodes.push(Node::Full(n));
                }
                Node::Hash(h) => match self.resolve_hash(&h, &[]) {
                    Ok(r) => tn = Some(r),
                    Err(e) => {
                        eprintln!("ERROR Unhandled trie error: {e}");
                        return Err(e);
                    }
                },
                other => panic!("invalid node: {:?}", other),
            }
        }
        let mut hasher = Hasher::new();
        for (i, n) in nodes.iter().enumerate() {
            if from_level > 0 {
                from_level -= 1;
                continue;
            }
            let (enc, hashed) = hasher.proof_hash(n);
            if hashed.is_some() || i == 0 {
                // If the node's database encoding is a hash (or is the root node), it becomes
                // a proof element.
                let hash = hashed.unwrap_or_else(|| keccak256(&enc));
                let _ = proof_db.put(&hash.0, &enc);
            }
        }
        Ok(())
    }
}

impl SecureTrie {
    /// Go `SecureTrie.Prove`.
    pub fn prove(&mut self, key: &[u8], from_level: u32, proof_db: &dyn KeyValueWriter) -> Result<(), MissingNodeError> {
        self.trie().prove(key, from_level, proof_db)
    }
}

/// Go `get`: returns the child of the given node. Returns nil if the node with specified key
/// doesn't exist at all.
///
/// There is an additional flag `skip_resolved`. If it's set then all resolved nodes won't be
/// returned.
fn get<'k>(mut tn: Option<Node>, mut key: &'k [u8], skip_resolved: bool) -> (&'k [u8], Option<Node>) {
    loop {
        match tn {
            Some(Node::Short(n)) => {
                if key.len() < n.key.len() || n.key[..] != key[..n.key.len()] {
                    return (&[], None);
                }
                tn = n.val.clone();
                key = &key[n.key.len()..];
                if !skip_resolved {
                    return (key, tn);
                }
            }
            Some(Node::Full(n)) => {
                tn = n.children[key[0] as usize].clone();
                key = &key[1..];
                if !skip_resolved {
                    return (key, tn);
                }
            }
            Some(Node::Hash(h)) => return (key, Some(Node::Hash(h))),
            None => return (key, None),
            Some(Node::Value(v)) => return (&[], Some(Node::Value(v))),
        }
    }
}

/// Go `VerifyProof`: checks merkle proofs. The given proof must contain the value for key in a
/// trie with the given root hash. Returns an error if the proof contains invalid trie nodes or
/// the wrong value. `Ok(None)` means the proof shows the key is absent.
pub fn verify_proof(
    root_hash: Hash,
    key: &[u8],
    proof_db: &dyn KeyValueReader,
) -> Result<Option<Vec<u8>>, ProofError> {
    let mut key = keybytes_to_hex(key);
    let mut want_hash = root_hash;
    let mut i = 0usize;
    loop {
        let Ok(buf) = proof_db.get(&want_hash.0) else {
            return Err(perr(format!("proof node {} (hash {}) missing", i, hex::encode(want_hash.0))));
        };
        let n = decode_node(Some(&want_hash), &buf).map_err(|e| perr(format!("bad proof node {}: {}", i, e)))?;
        let (keyrest, cld) = get(Some(n), &key, true);
        match cld {
            // The trie doesn't contain the key.
            None => return Ok(None),
            Some(Node::Hash(h)) => {
                key = keyrest.to_vec();
                want_hash = h;
            }
            Some(Node::Value(v)) => return Ok(Some(v.to_vec())),
            Some(_) => unreachable!(),
        }
        i += 1;
    }
}

enum End {
    /// The trie doesn't contain the key.
    NilChild,
    Value(Vec<u8>),
}

/// Go `proofToPath`: converts a merkle proof to trie node path. The main purpose of this
/// function is recovering a node path from the merkle proof stream. All necessary nodes will
/// be resolved and leave the remaining as hashnode.
///
/// The given edge proof is allowed to be an existent or non-existent proof.
fn proof_to_path(
    root_hash: &Hash,
    root: Option<Node>,
    key: &[u8],
    proof_db: &dyn KeyValueReader,
    allow_non_existent: bool,
) -> Result<(Option<Node>, Option<Vec<u8>>), ProofError> {
    // resolveNode retrieves and resolves trie node from merkle proof stream
    let resolve_node = |hash: &Hash| -> Result<Node, ProofError> {
        let Ok(buf) = proof_db.get(&hash.0) else {
            return Err(perr(format!("proof node (hash {}) missing", hex::encode(hash.0))));
        };
        decode_node(Some(hash), &buf).map_err(|e| perr(format!("bad proof node {}", e)))
    };
    // If the root node is empty, resolve it first. Root node must be included in the proof.
    let mut root = match root {
        Some(r) => r,
        None => resolve_node(root_hash)?,
    };
    let hexkey = keybytes_to_hex(key);
    match walk(&mut root, &hexkey, &resolve_node)? {
        End::NilChild => {
            // The trie doesn't contain the key. It's possible the proof is a non-existing
            // proof, but at least we can prove all resolved nodes are correct, it's enough
            // for us to prove range.
            if allow_non_existent {
                return Ok((Some(root), None));
            }
            Err(perr("the node is not contained in trie"))
        }
        End::Value(v) => Ok((Some(root), Some(v))), // The whole path is resolved
    }
}

/// The loop of `proofToPath`, expressed over the (uniquely owned) node tree: resolves the hash
/// nodes along the key path and links them into their parents.
fn walk(
    parent: &mut Node,
    key: &[u8],
    resolve: &dyn Fn(&Hash) -> Result<Node, ProofError>,
) -> Result<End, ProofError> {
    // (keyrest, child) = get(parent, key, false)
    let (slot, used): (&mut Option<Node>, usize) = match parent {
        Node::Short(arc) => {
            if key.len() < arc.key.len() || arc.key[..] != key[..arc.key.len()] {
                return Ok(End::NilChild);
            }
            let n = Arc::make_mut(arc);
            let used = n.key.len();
            (&mut n.val, used)
        }
        Node::Full(arc) => {
            let n = Arc::make_mut(arc);
            (&mut n.children[key[0] as usize], 1)
        }
        other => panic!("invalid node: {:?}", other),
    };
    let keyrest = &key[used..];
    match slot {
        None => Ok(End::NilChild),
        // Already resolved
        Some(Node::Short(_)) | Some(Node::Full(_)) => walk(slot.as_mut().unwrap(), keyrest, resolve),
        Some(Node::Hash(h)) => {
            let child = resolve(h)?;
            *slot = Some(child);
            walk(slot.as_mut().unwrap(), keyrest, resolve)
        }
        Some(Node::Value(v)) => {
            if v.is_empty() {
                // Go keeps walking with the empty value node as the parent and panics there.
                panic!("trie.valueNode: invalid node: ");
            }
            Ok(End::Value(v.to_vec()))
        }
    }
}

/// Go `unsetInternal`: removes all internal node references (hashnode, embedded node). It
/// should be called after a trie is constructed with two edge paths. Also the given boundary
/// keys must be the one used to construct the edge paths.
///
/// It's the key step for range proof. All visited nodes should be marked dirty since the node
/// content might be modified. Besides it can happen that some fullnodes only have one child
/// which is disallowed. But if the proof is valid, the missing children will be filled,
/// otherwise it will be thrown anyway.
///
/// Note we have the assumption here the given boundary keys are different and right is larger
/// than left.
///
/// Returns whether the entire trie must be unset.
fn unset_internal(root: &mut Option<Node>, left: &[u8], right: &[u8]) -> Result<bool, ProofError> {
    let (left, right) = (keybytes_to_hex(left), keybytes_to_hex(right));
    find_fork(root, &left, &right, 0, false)
}

fn cmp_i(a: &[u8], b: &[u8]) -> i32 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// `has_parent` tells whether `slot` is a child of a full node (the Go `parent` variable).
fn find_fork(
    slot: &mut Option<Node>,
    left: &[u8],
    right: &[u8],
    pos: usize,
    has_parent: bool,
) -> Result<bool, ProofError> {
    // Step down to the fork point. There are two scenarios can happen:
    // - the fork point is a shortnode: either the key of left proof or right proof doesn't
    //   match with shortnode's key.
    // - the fork point is a fullnode: both two edge proofs are allowed to point to a
    //   non-existent key.
    match slot {
        Some(Node::Short(arc)) => {
            let rn = Arc::make_mut(arc);
            rn.flags = NodeFlag::new_dirty();

            // If either the key of left proof or right proof doesn't match with shortnode,
            // stop here and the forkpoint is the shortnode.
            let klen = rn.key.len();
            let fork_left = if left.len() - pos < klen {
                cmp_i(&left[pos..], &rn.key)
            } else {
                cmp_i(&left[pos..pos + klen], &rn.key)
            };
            let fork_right = if right.len() - pos < klen {
                cmp_i(&right[pos..], &rn.key)
            } else {
                cmp_i(&right[pos..pos + klen], &rn.key)
            };
            if fork_left == 0 && fork_right == 0 {
                return find_fork(&mut rn.val, left, right, pos + klen, true);
            }
            // There can have these five scenarios:
            // - both proofs are less than the trie path => no valid range
            // - both proofs are greater than the trie path => no valid range
            // - left proof is less and right proof is greater => valid range, unset the shortnode entirely
            // - left proof points to the shortnode, but right proof is greater
            // - right proof points to the shortnode, but left proof is less
            if fork_left == -1 && fork_right == -1 {
                return Err(perr("empty range"));
            }
            if fork_left == 1 && fork_right == 1 {
                return Err(perr("empty range"));
            }
            if fork_left != 0 && fork_right != 0 {
                // The fork point is root node, unset the entire trie
                if !has_parent {
                    return Ok(true);
                }
                *slot = None;
                return Ok(false);
            }
            // Only one proof points to non-existent key.
            if fork_right != 0 {
                if let Some(Node::Value(_)) = rn.val {
                    // The fork point is root node, unset the entire trie
                    if !has_parent {
                        return Ok(true);
                    }
                    *slot = None;
                    return Ok(false);
                }
                unset(&mut rn.val, &left[pos..], klen, false);
                return Ok(false);
            }
            // fork_left != 0
            if let Some(Node::Value(_)) = rn.val {
                // The fork point is root node, unset the entire trie
                if !has_parent {
                    return Ok(true);
                }
                *slot = None;
                return Ok(false);
            }
            unset(&mut rn.val, &right[pos..], klen, true);
            Ok(false)
        }
        Some(Node::Full(arc)) => {
            let rn = Arc::make_mut(arc);
            rn.flags = NodeFlag::new_dirty();

            // If the node pointed by left proof or right proof is nil, stop here and the
            // forkpoint is the fullnode.
            let (li, ri) = (left[pos] as usize, right[pos] as usize);
            if rn.children[li].is_none() || rn.children[ri].is_none() || li != ri {
                // unset all internal nodes in the forkpoint
                for i in (li + 1)..ri {
                    rn.children[i] = None;
                }
                unset(&mut rn.children[li], &left[pos..], 1, false);
                unset(&mut rn.children[ri], &right[pos..], 1, true);
                return Ok(false);
            }
            find_fork(&mut rn.children[li], left, right, pos + 1, true)
        }
        other => panic!("invalid node: {:?}", other),
    }
}

/// Go `unset`: removes all internal node references either the left most or right most. It can
/// meet these scenarios:
///
///   - The given path is existent in the trie, unset the associated nodes with the specific
///     direction
///   - The given path is non-existent in the trie
///   - the fork point is a fullnode, the corresponding child pointed by path is nil, return
///   - the fork point is a shortnode, the shortnode is included in the range, keep the entire
///     branch and return.
///   - the fork point is a shortnode, the shortnode is excluded in the range, unset the entire
///     branch.
///
/// `slot` is the child slot of its (full node) parent; setting it to `None` is Go's
/// `parent.Children[key[pos-1]] = nil`.
fn unset(slot: &mut Option<Node>, key: &[u8], pos: usize, remove_left: bool) {
    match slot {
        Some(Node::Full(arc)) => {
            let cld = Arc::make_mut(arc);
            if remove_left {
                for i in 0..key[pos] as usize {
                    cld.children[i] = None;
                }
            } else {
                for i in (key[pos] as usize + 1)..16 {
                    cld.children[i] = None;
                }
            }
            cld.flags = NodeFlag::new_dirty();
            unset(&mut cld.children[key[pos] as usize], key, pos + 1, remove_left);
        }
        Some(Node::Short(arc)) => {
            let klen = arc.key.len();
            if key.len() - pos < klen || arc.key[..] != key[pos..pos + klen] {
                // Find the fork point, it's an non-existent branch.
                if remove_left {
                    if arc.key[..] < key[pos..] {
                        // The key of fork shortnode is less than the path (it belongs to the
                        // range), unset the entire branch. The parent must be a fullnode.
                        *slot = None;
                    }
                    // else: The key of fork shortnode is greater than the path (it doesn't
                    // belong to the range), keep it with the cached hash available.
                } else if arc.key[..] > key[pos..] {
                    // The key of fork shortnode is greater than the path (it belongs to the
                    // range), unset the entire branch. The parent must be a fullnode.
                    *slot = None;
                }
                // else: The key of fork shortnode is less than the path (it doesn't belong to
                // the range), keep it with the cached hash available.
                return;
            }
            if let Some(Node::Value(_)) = arc.val {
                *slot = None;
                return;
            }
            let cld = Arc::make_mut(arc);
            cld.flags = NodeFlag::new_dirty();
            unset(&mut cld.val, key, pos + klen, remove_left);
        }
        // If the node is nil, then it's a child of the fork point fullnode (it's a
        // non-existent branch).
        None => {}
        _ => panic!("it shouldn't happen"), // hashNode, valueNode
    }
}

/// Go `hasRightElement`: returns the indicator whether there exists more elements in the right
/// side of the given path. The given path can point to an existent key or a non-existent one.
/// This function has the assumption that the whole path should already be resolved.
fn has_right_element(node: Option<&Node>, key: &[u8]) -> bool {
    let key = keybytes_to_hex(key);
    let mut pos = 0;
    let mut node = node.cloned();
    while let Some(n) = node {
        match n {
            Node::Full(rn) => {
                for i in (key[pos] as usize + 1)..16 {
                    if rn.children[i].is_some() {
                        return true;
                    }
                }
                node = rn.children[key[pos] as usize].clone();
                pos += 1;
            }
            Node::Short(rn) => {
                if key.len() - pos < rn.key.len() || rn.key[..] != key[pos..pos + rn.key.len()] {
                    return rn.key[..] > key[pos..];
                }
                pos += rn.key.len();
                node = rn.val.clone();
            }
            Node::Value(_) => return false, // We have resolved the whole path
            other => panic!("invalid node: {:?}", other), // hashnode
        }
    }
    false
}

/// Go `VerifyRangeProof`: checks whether the given leaf nodes and edge proof can prove the
/// given trie leaves range is matched with the specific root. Besides, the range should be
/// consecutive (no gap inside) and monotonic increasing.
///
/// Note the given proof actually contains two edge proofs. Both of them can be non-existent
/// proofs. For example the first proof is for a non-existent key 0x03, the last proof is for a
/// non-existent key 0x10. The given batch leaves are [0x04, 0x05, .. 0x09]. It's still feasible
/// to prove the given batch is valid.
///
/// The first_key is paired with the first edge proof, not necessarily the same as keys[0]
/// (unless the proof is an existent proof). Similarly, last_key and the last proof are paired.
///
/// Expect the normal case, this function can also be used to verify the following range proofs:
///
///   - All elements proof. In this case the proof can be `None`, but the range should be all
///     the leaves in the trie.
///   - One element proof. In this case no matter the edge proof is a non-existent proof or not,
///     we can always verify the correctness of the proof.
///   - Zero element proof. In this case a single non-existent proof is enough to prove.
///     Besides, if there are still some other leaves available on the right side, then an error
///     will be returned.
///
/// Except returning the error to indicate the proof is valid or not, the function will also
/// return a flag to indicate whether there exists more accounts/slots in the trie.
///
/// Note: This method does not verify that the proof is of minimal form. If the input proofs
/// are 'bloated' with neighbour leaves or random data, aside from the 'useful' data, then the
/// proof will still be accepted.
pub fn verify_range_proof(
    root_hash: Hash,
    first_key: &[u8],
    last_key: &[u8],
    keys: &[Vec<u8>],
    values: &[Vec<u8>],
    proof: Option<&dyn KeyValueReader>,
) -> Result<bool, ProofError> {
    if keys.len() != values.len() {
        return Err(perr(format!("inconsistent proof data, keys: {}, values: {}", keys.len(), values.len())));
    }
    // Ensure the received batch is monotonic increasing.
    for i in 0..keys.len().saturating_sub(1) {
        if keys[i] >= keys[i + 1] {
            return Err(perr("range is not monotonically increasing"));
        }
    }
    // Special case, there is no edge proof at all. The given range is expected to be the whole
    // leaf-set in the trie.
    let Some(proof) = proof else {
        let mut tr = StackTrie::new(None);
        for (index, key) in keys.iter().enumerate() {
            tr.try_update(key, &values[index]);
        }
        let (have, want) = (tr.hash(), root_hash);
        if have != want {
            return Err(perr(format!(
                "invalid proof, want hash {}, got {}",
                hex::encode(want.0),
                hex::encode(have.0)
            )));
        }
        return Ok(false); // No more elements
    };
    // Special case, there is a provided edge proof but zero key/value pairs, ensure there are
    // no more accounts / slots in the trie.
    if keys.is_empty() {
        let (root, val) = proof_to_path(&root_hash, None, first_key, proof, true)?;
        if val.is_some() || has_right_element(root.as_ref(), first_key) {
            return Err(perr("more entries available"));
        }
        return Ok(has_right_element(root.as_ref(), first_key));
    }
    // Special case, there is only one element and two edge keys are same. In this case, we
    // can't construct two edge paths. So handle it here.
    if keys.len() == 1 && first_key == last_key {
        let (root, val) = proof_to_path(&root_hash, None, first_key, proof, false)?;
        if first_key != keys[0].as_slice() {
            return Err(perr("correct proof but invalid key"));
        }
        if val.as_deref().unwrap_or(&[]) != values[0].as_slice() {
            return Err(perr("correct proof but invalid data"));
        }
        return Ok(has_right_element(root.as_ref(), first_key));
    }
    // Ok, in all other cases, we require two edge paths available. First check the validity of
    // edge keys.
    if first_key >= last_key {
        return Err(perr("invalid edge keys"));
    }
    // todo(rjl493456442) different length edge keys should be supported
    if first_key.len() != last_key.len() {
        return Err(perr("inconsistent edge keys"));
    }
    // Convert the edge proofs to edge trie paths. Then we can have the same tree architecture
    // with the original one. For the first edge proof, non-existent proof is allowed.
    let (root, _) = proof_to_path(&root_hash, None, first_key, proof, true)?;
    // Pass the root node here, the second path will be merged with the first one. For the last
    // edge proof, non-existent proof is also allowed.
    let (mut root, _) = proof_to_path(&root_hash, root, last_key, proof, true)?;
    // Remove all internal references. All the removed parts should be re-filled (or
    // re-constructed) by the given leaves range.
    let empty = unset_internal(&mut root, first_key, last_key)?;
    // Rebuild the trie with the leaf stream, the shape of trie should be same with the
    // original one.
    let db = Database::new(Arc::new(MemoryDb::new()));
    let mut tr = Trie::from_root(root.clone(), db);
    if empty {
        tr = Trie::from_root(None, tr.db().clone());
    }
    for (index, key) in keys.iter().enumerate() {
        let _ = tr.try_update(key, &values[index]);
    }
    let have = tr.hash();
    if have != root_hash {
        return Err(perr(format!(
            "invalid proof, want hash {}, got {}",
            hex::encode(root_hash.0),
            hex::encode(have.0)
        )));
    }
    Ok(has_right_element(root.as_ref(), &keys[keys.len() - 1]))
}

#[allow(dead_code)]
fn _unused(a: &[u8], b: &[u8]) -> usize {
    prefix_len(a, b)
}
