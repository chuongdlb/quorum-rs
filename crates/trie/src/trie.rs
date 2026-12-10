//! Port of `trie/trie.go`: Merkle Patricia Trie.

use std::fmt;
use std::sync::Arc;

use quorum_common::{Hash, EMPTY_CODE_HASH, EMPTY_ROOT_HASH};

use crate::committer::Committer;
use crate::database::Database;
use crate::encoding::{compact_to_hex, keybytes_to_hex, prefix_len};
use crate::errors::MissingNodeError;
use crate::hasher::Hasher;
use crate::node::{FullNode, Node, NodeFlag, ShortNode};

/// Go `emptyRoot`: the known root hash of an empty trie.
pub const EMPTY_ROOT: Hash = EMPTY_ROOT_HASH;

/// Go `emptyState`: the known hash of an empty state trie entry (`keccak256(nil)`).
pub const EMPTY_STATE: Hash = EMPTY_CODE_HASH;

/// Error type returned by a [`LeafCallback`].
pub type LeafError = Box<dyn std::error::Error + Send + Sync>;

/// Go `LeafCallback`: a callback type invoked when a trie operation reaches a leaf node.
///
/// The paths is a path tuple identifying a particular trie node either in a single trie
/// (account) or a layered trie (account -> storage). Each path in the tuple is in the raw
/// format (32 bytes).
///
/// The hexpath is a composite hexary path identifying the trie node. All the key bytes are
/// converted to the hexary nibbles and composited with the parent path if the trie node is in
/// a layered trie.
///
/// It's used by state sync and commit to allow handling external references between account
/// and storage tries. And also it's used in the state healing for extracting the raw
/// states (leaf nodes) with corresponding paths.
pub type LeafCallback<'a> = dyn FnMut(&[Vec<u8>], &[u8], &[u8], Hash) -> Result<(), LeafError> + 'a;

/// Errors of [`Trie::try_get_node`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GetNodeError {
    Missing(MissingNodeError),
    /// Go `errors.New("non-consensus node")`
    NonConsensus,
    /// Go `errors.New("not found")` from `Database.Node`
    NotFound,
}

impl fmt::Display for GetNodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GetNodeError::Missing(e) => e.fmt(f),
            GetNodeError::NonConsensus => f.write_str("non-consensus node"),
            GetNodeError::NotFound => f.write_str("not found"),
        }
    }
}

impl std::error::Error for GetNodeError {}

/// Go `Trie`: a Merkle Patricia Trie.
///
/// Trie is not safe for concurrent use.
#[derive(Clone)]
pub struct Trie {
    /// `None` for the Go zero value `Trie`, "an empty trie with no database".
    db: Option<Arc<Database>>,
    root: Option<Node>,
    /// Keep track of the number leafs which have been inserted since the last hashing
    /// operation. This number will not directly map to the number of actually unhashed nodes.
    unhashed: usize,
}

type Res<T> = Result<T, MissingNodeError>;

fn concat(s1: &[u8], s2: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(s1.len() + s2.len());
    r.extend_from_slice(s1);
    r.extend_from_slice(s2);
    r
}

impl Default for Trie {
    /// The Go zero value: an empty trie with no database.
    fn default() -> Trie {
        Trie { db: None, root: None, unhashed: 0 }
    }
}

impl Trie {
    /// Go `New`: creates a trie with an existing root node from db.
    ///
    /// If root is the zero hash or the sha3 hash of an empty string, the trie is initially
    /// empty. Otherwise, a `MissingNodeError` is returned if root does not exist in the
    /// database. Accessing the trie loads nodes from db on demand.
    pub fn new(root: Hash, db: Arc<Database>) -> Result<Trie, MissingNodeError> {
        let mut trie = Trie { db: Some(db), root: None, unhashed: 0 };
        if root != Hash::ZERO && root != EMPTY_ROOT {
            let rootnode = trie.resolve_hash(&root, &[])?;
            trie.root = Some(rootnode);
        }
        Ok(trie)
    }

    /// A trie with the given root node (used by range proof verification).
    pub(crate) fn from_root(root: Option<Node>, db: Arc<Database>) -> Trie {
        Trie { db: Some(db), root, unhashed: 0 }
    }

    /// The database the trie sits on top of. Panics (like the Go nil dereference) for a trie
    /// created with `Trie::default()`.
    pub fn db(&self) -> &Arc<Database> {
        self.db.as_ref().expect("invalid memory address or nil pointer dereference")
    }

    pub(crate) fn root_node(&self) -> Option<&Node> {
        self.root.as_ref()
    }

    /// Go `Get`: returns the value for key stored in the trie. Errors are logged.
    pub fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        match self.try_get(key) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("ERROR Unhandled trie error: {e}");
                None
            }
        }
    }

    /// Go `TryGet`: returns the value for key stored in the trie. If a node was not found in
    /// the database, a `MissingNodeError` is returned.
    pub fn try_get(&mut self, key: &[u8]) -> Res<Option<Vec<u8>>> {
        let (value, newroot, did_resolve) = self.try_get_inner(&self.root, &keybytes_to_hex(key), 0)?;
        if did_resolve {
            self.root = newroot;
        }
        Ok(value.map(|v| v.to_vec()))
    }

    #[allow(clippy::type_complexity)]
    fn try_get_inner(
        &self,
        orig: &Option<Node>,
        key: &[u8],
        pos: usize,
    ) -> Res<(Option<Arc<[u8]>>, Option<Node>, bool)> {
        match orig {
            None => Ok((None, None, false)),
            Some(Node::Value(v)) => Ok((Some(v.clone()), orig.clone(), false)),
            Some(Node::Short(n)) => {
                if key.len() - pos < n.key.len() || n.key[..] != key[pos..pos + n.key.len()] {
                    // key not found in trie
                    return Ok((None, orig.clone(), false));
                }
                let (value, newnode, did_resolve) = self.try_get_inner(&n.val, key, pos + n.key.len())?;
                if did_resolve {
                    let mut c = (**n).clone();
                    c.val = newnode;
                    return Ok((value, Some(Node::Short(Arc::new(c))), true));
                }
                Ok((value, orig.clone(), false))
            }
            Some(Node::Full(n)) => {
                let idx = key[pos] as usize;
                let (value, newnode, did_resolve) = self.try_get_inner(&n.child(idx), key, pos + 1)?;
                if did_resolve {
                    let mut c = (**n).clone();
                    c.set(idx, newnode);
                    return Ok((value, Some(Node::Full(Arc::new(c))), true));
                }
                Ok((value, orig.clone(), false))
            }
            Some(Node::Hash(h)) => {
                let child = self.resolve_hash(h, &key[..pos])?;
                let (value, newnode, _) = self.try_get_inner(&Some(child), key, pos)?;
                Ok((value, newnode, true))
            }
        }
    }

    /// Go `TryGetNode`: attempts to retrieve a trie node by compact-encoded path. It is not
    /// possible to use keybyte-encoding as the path might contain odd nibbles.
    ///
    /// On success returns the node encoding (if any) and the number of resolved hash nodes; on
    /// failure the error together with the number of nodes resolved so far.
    #[allow(clippy::type_complexity)]
    pub fn try_get_node(&mut self, path: &[u8]) -> Result<(Option<Vec<u8>>, usize), (usize, GetNodeError)> {
        let (item, newroot, resolved) = self.try_get_node_inner(&self.root, &compact_to_hex(path), 0)?;
        if resolved > 0 {
            self.root = newroot;
        }
        Ok((item, resolved))
    }

    #[allow(clippy::type_complexity)]
    fn try_get_node_inner(
        &self,
        orig: &Option<Node>,
        path: &[u8],
        pos: usize,
    ) -> Result<(Option<Vec<u8>>, Option<Node>, usize), (usize, GetNodeError)> {
        // If we reached the requested path, return the current node
        if pos >= path.len() {
            // Although we most probably have the original node expanded, encoding that into
            // consensus form can be nasty (needs to cascade down) and time consuming. Instead,
            // just pull the hash up from disk directly.
            let hash = match orig {
                Some(Node::Hash(h)) => Some(*h),
                Some(n) => n.cache().0,
                None => panic!("nil pointer dereference: origNode.cache() on a nil node"),
            };
            let Some(hash) = hash else {
                return Err((0, GetNodeError::NonConsensus));
            };
            return match self.db().node(&hash) {
                Ok(blob) => Ok((Some(blob), orig.clone(), 1)),
                Err(_) => Err((1, GetNodeError::NotFound)),
            };
        }
        // Path still needs to be traversed, descend into children
        match orig {
            // Non-existent path requested, abort
            None => Ok((None, None, 0)),
            // Path prematurely ended, abort
            Some(Node::Value(_)) => Ok((None, None, 0)),
            Some(Node::Short(n)) => {
                if path.len() - pos < n.key.len() || n.key[..] != path[pos..pos + n.key.len()] {
                    // Path branches off from short node
                    return Ok((None, orig.clone(), 0));
                }
                let (item, newnode, resolved) = self.try_get_node_inner(&n.val, path, pos + n.key.len())?;
                if resolved > 0 {
                    let mut c = (**n).clone();
                    c.val = newnode;
                    return Ok((item, Some(Node::Short(Arc::new(c))), resolved));
                }
                Ok((item, orig.clone(), resolved))
            }
            Some(Node::Full(n)) => {
                let idx = path[pos] as usize;
                let (item, newnode, resolved) = self.try_get_node_inner(&n.child(idx), path, pos + 1)?;
                if resolved > 0 {
                    let mut c = (**n).clone();
                    c.set(idx, newnode);
                    return Ok((item, Some(Node::Full(Arc::new(c))), resolved));
                }
                Ok((item, orig.clone(), resolved))
            }
            Some(Node::Hash(h)) => {
                let child = self.resolve_hash(h, &path[..pos]).map_err(|e| (1, GetNodeError::Missing(e)))?;
                match self.try_get_node_inner(&Some(child), path, pos) {
                    Ok((item, newnode, resolved)) => Ok((item, newnode, resolved + 1)),
                    Err((resolved, e)) => Err((resolved + 1, e)),
                }
            }
        }
    }

    /// Go `Update`: associates key with value in the trie. Subsequent calls to `get` will
    /// return value. If value has length zero, any existing value is deleted from the trie
    /// and calls to `get` will return nothing. Errors are logged.
    pub fn update(&mut self, key: &[u8], value: &[u8]) {
        if let Err(e) = self.try_update(key, value) {
            eprintln!("ERROR Unhandled trie error: {e}");
        }
    }

    /// Go `TryUpdate`. If a node was not found in the database, a `MissingNodeError` is returned.
    pub fn try_update(&mut self, key: &[u8], value: &[u8]) -> Res<()> {
        self.unhashed += 1;
        let k = keybytes_to_hex(key);
        if !value.is_empty() {
            let mut root = self.root.take();
            let r = self.insert(&mut root, &mut Vec::new(), &k, &Some(Node::new_value(value)));
            self.root = root;
            r?;
        } else {
            let (_, n) = self.delete(&self.root, &mut Vec::new(), &k)?;
            self.root = n;
        }
        Ok(())
    }

    /// Go `insert`, in place: inserts `value` under `key` into the subtrie `n` and returns whether
    /// the subtrie changed. Go builds a new node for every node on the path (its nodes are
    /// shared with committed tries and iterators). Nodes nobody else references are modified in
    /// place here, which yields the same trie and cached state (a modified node loses its
    /// cached hash and is marked dirty) without the copy; shared nodes are copied as in Go. On
    /// error the trie is unchanged.
    fn insert(&self, n: &mut Option<Node>, prefix: &mut Vec<u8>, key: &[u8], value: &Option<Node>) -> Res<bool> {
        if key.is_empty() {
            if let Some(Node::Value(v)) = n {
                let Some(Node::Value(nv)) = value else { panic!("interface conversion: node is not valueNode") };
                if v[..] == nv[..] {
                    return Ok(false);
                }
            }
            *n = value.clone();
            return Ok(true);
        }
        match n {
            Some(Node::Short(sn)) => {
                let matchlen = prefix_len(key, &sn.key);
                // If the whole key matches, keep this short node as is and only update the value.
                if matchlen == sn.key.len() {
                    let plen = prefix.len();
                    prefix.extend_from_slice(&key[..matchlen]);
                    let r = if let Some(sm) = Arc::get_mut(sn) {
                        let r = self.insert(&mut sm.val, prefix, &key[matchlen..], value);
                        if let Ok(true) = r {
                            sm.flags = NodeFlag::new_dirty();
                        }
                        r
                    } else {
                        let mut val = sn.val.clone();
                        let r = self.insert(&mut val, prefix, &key[matchlen..], value);
                        if let Ok(true) = r {
                            *sn = Arc::new(ShortNode { key: sn.key.clone(), val, flags: NodeFlag::new_dirty() });
                        }
                        r
                    };
                    prefix.truncate(plen);
                    return r;
                }
                // Otherwise branch out at the index where they differ.
                let mut branch = FullNode::new(NodeFlag::new_dirty());
                let plen = prefix.len();
                prefix.extend_from_slice(&sn.key[..matchlen + 1]);
                let mut c = None;
                let r = self.insert(&mut c, prefix, &sn.key[matchlen + 1..], &sn.val);
                prefix.truncate(plen);
                r?;
                branch.set(sn.key[matchlen] as usize, c);
                prefix.extend_from_slice(&key[..matchlen + 1]);
                let mut c = None;
                let r = self.insert(&mut c, prefix, &key[matchlen + 1..], value);
                prefix.truncate(plen);
                r?;
                branch.set(key[matchlen] as usize, c);
                let branch = Node::Full(Arc::new(branch));
                // Replace this shortNode with the branch if it occurs at index 0.
                if matchlen == 0 {
                    *n = Some(branch);
                } else {
                    // Otherwise, replace it with a short node leading up to the branch.
                    *n = Some(Node::Short(Arc::new(ShortNode {
                        key: key[..matchlen].to_vec(),
                        val: Some(branch),
                        flags: NodeFlag::new_dirty(),
                    })));
                }
                Ok(true)
            }
            Some(Node::Full(fnode)) => {
                let idx = key[0] as usize;
                prefix.push(key[0]);
                let r = if let Some(fm) = Arc::get_mut(fnode) {
                    let r = fm.with_slot(idx, |slot| self.insert(slot, prefix, &key[1..], value));
                    if let Ok(true) = r {
                        fm.flags = NodeFlag::new_dirty();
                    }
                    r
                } else {
                    let mut child = fnode.child(idx);
                    let r = self.insert(&mut child, prefix, &key[1..], value);
                    if let Ok(true) = r {
                        let mut c = (**fnode).clone();
                        c.flags = NodeFlag::new_dirty();
                        c.set(idx, child);
                        *fnode = Arc::new(c);
                    }
                    r
                };
                prefix.pop();
                r
            }
            None => {
                *n = Some(Node::Short(Arc::new(ShortNode {
                    key: key.to_vec(),
                    val: value.clone(),
                    flags: NodeFlag::new_dirty(),
                })));
                Ok(true)
            }
            Some(Node::Hash(h)) => {
                // We've hit a part of the trie that isn't loaded yet. Load the node and insert
                // into it. This leaves all child nodes on the path to the value in the trie.
                let rn = self.resolve_hash(h, prefix)?;
                *n = Some(rn);
                self.insert(n, prefix, key, value)
            }
            Some(other) => panic!("{}: invalid node: {:?}", node_type(other), other),
        }
    }

    /// Go `Delete`: removes any existing value for key from the trie. Errors are logged.
    pub fn delete_key(&mut self, key: &[u8]) {
        if let Err(e) = self.try_delete(key) {
            eprintln!("ERROR Unhandled trie error: {e}");
        }
    }

    /// Go `TryDelete`: removes any existing value for key from the trie. If a node was not
    /// found in the database, a `MissingNodeError` is returned.
    pub fn try_delete(&mut self, key: &[u8]) -> Res<()> {
        self.unhashed += 1;
        let k = keybytes_to_hex(key);
        let (_, n) = self.delete(&self.root, &mut Vec::new(), &k)?;
        self.root = n;
        Ok(())
    }

    /// Go `delete`: returns the new root of the trie with key deleted. It reduces the trie to
    /// minimal form by simplifying nodes on the way up after deleting recursively.
    fn delete(&self, n: &Option<Node>, prefix: &mut Vec<u8>, key: &[u8]) -> Res<(bool, Option<Node>)> {
        match n {
            Some(Node::Short(sn)) => {
                let matchlen = prefix_len(key, &sn.key);
                if matchlen < sn.key.len() {
                    return Ok((false, n.clone())); // don't replace n on mismatch
                }
                if matchlen == key.len() {
                    return Ok((true, None)); // remove n entirely for whole matches
                }
                // The key is longer than n.Key. Remove the remaining suffix from the subtrie.
                // Child can never be nil here since the subtrie must contain at least two other
                // values with keys longer than n.Key.
                let plen = prefix.len();
                prefix.extend_from_slice(&key[..sn.key.len()]);
                let r = self.delete(&sn.val, prefix, &key[sn.key.len()..]);
                prefix.truncate(plen);
                let (dirty, child) = r?;
                if !dirty {
                    return Ok((false, n.clone()));
                }
                match child {
                    // Deleting from the subtrie reduced it to another short node. Merge the
                    // nodes to avoid creating a shortNode{..., shortNode{...}}.
                    Some(Node::Short(c)) => Ok((
                        true,
                        Some(Node::Short(Arc::new(ShortNode {
                            key: concat(&sn.key, &c.key),
                            val: c.val.clone(),
                            flags: NodeFlag::new_dirty(),
                        }))),
                    )),
                    child => Ok((
                        true,
                        Some(Node::Short(Arc::new(ShortNode {
                            key: sn.key.clone(),
                            val: child,
                            flags: NodeFlag::new_dirty(),
                        }))),
                    )),
                }
            }
            Some(Node::Full(fnode)) => {
                let idx = key[0] as usize;
                prefix.push(key[0]);
                let r = self.delete(&fnode.child(idx), prefix, &key[1..]);
                prefix.pop();
                let (dirty, nn) = r?;
                if !dirty {
                    return Ok((false, n.clone()));
                }
                let mut c = (**fnode).clone();
                c.flags = NodeFlag::new_dirty();
                c.set(idx, nn);

                // Check how many non-nil entries are left after deleting and reduce the full
                // node to a short node if only one entry is left. Since n must've contained at
                // least two children before deletion (otherwise it would not be a full node) n
                // can never be reduced to nil.
                //
                // When the loop is done, pos contains the index of the single value that is
                // left in n or -2 if n contains at least two values.
                let mut pos: i32 = -1;
                for (i, _) in c.iter() {
                    if pos == -1 {
                        pos = i as i32;
                    } else {
                        pos = -2;
                        break;
                    }
                }
                if pos >= 0 {
                    let pos = pos as usize;
                    if pos != 16 {
                        // If the remaining entry is a short node, it replaces n and its key
                        // gets the missing nibble tacked to the front. This avoids creating an
                        // invalid shortNode{..., shortNode{...}}. Since the entry might not be
                        // loaded yet, resolve it just for this check.
                        let cnode = self.resolve(&c.child(pos), prefix)?;
                        if let Some(Node::Short(cn)) = cnode {
                            let mut k = Vec::with_capacity(1 + cn.key.len());
                            k.push(pos as u8);
                            k.extend_from_slice(&cn.key);
                            return Ok((
                                true,
                                Some(Node::Short(Arc::new(ShortNode {
                                    key: k,
                                    val: cn.val.clone(),
                                    flags: NodeFlag::new_dirty(),
                                }))),
                            ));
                        }
                    }
                    // Otherwise, n is replaced by a one-nibble short node containing the child.
                    return Ok((
                        true,
                        Some(Node::Short(Arc::new(ShortNode {
                            key: vec![pos as u8],
                            val: c.child(pos),
                            flags: NodeFlag::new_dirty(),
                        }))),
                    ));
                }
                // n still contains at least two values and cannot be reduced.
                Ok((true, Some(Node::Full(Arc::new(c)))))
            }
            Some(Node::Value(_)) => Ok((true, None)),
            None => Ok((false, None)),
            Some(Node::Hash(h)) => {
                // We've hit a part of the trie that isn't loaded yet. Load the node and delete
                // from it. This leaves all child nodes on the path to the value in the trie.
                let rn = Some(self.resolve_hash(h, prefix)?);
                let (dirty, nn) = self.delete(&rn, prefix, key)?;
                if !dirty {
                    return Ok((false, rn));
                }
                Ok((true, nn))
            }
        }
    }

    fn resolve(&self, n: &Option<Node>, prefix: &[u8]) -> Res<Option<Node>> {
        if let Some(Node::Hash(h)) = n {
            return self.resolve_hash(h, prefix).map(Some);
        }
        Ok(n.clone())
    }

    /// Go `resolveHash`.
    pub(crate) fn resolve_hash(&self, hash: &Hash, prefix: &[u8]) -> Res<Node> {
        if let Some(node) = self.db().resolve(hash) {
            return Ok(node);
        }
        Err(MissingNodeError { node_hash: *hash, path: prefix.to_vec() })
    }

    /// Go `Hash`: returns the root hash of the trie. It does not write to the database and can
    /// be used even if the trie doesn't have one.
    pub fn hash(&mut self) -> Hash {
        // Hashes are cached inside the (shared) nodes, so the root does not need replacing.
        let h = Hasher::new().hash_root(self.root.as_ref());
        self.unhashed = 0;
        h
    }

    /// Go `Commit`: writes all nodes to the trie's memory database, tracking the internal and
    /// external (for account tries) references.
    pub fn commit(&mut self, onleaf: Option<&mut LeafCallback<'_>>) -> Hash {
        let Some(db) = self.db.clone() else { panic!("commit called on trie with nil database") };
        if self.root.is_none() {
            return EMPTY_ROOT;
        }
        // Derive the hash for all dirty nodes first. We hold the assumption in the following
        // procedure that all nodes are hashed.
        let root_hash = self.hash();
        // Do a quick check if we really need to commit, before we spin up goroutines. This can
        // happen e.g. if we load a trie for reading storage values, but don't write to it.
        if !self.root.as_ref().unwrap().cache().1 {
            return root_hash;
        }
        let mut h = Committer::new(onleaf);
        let mut root = self.root.take().unwrap();
        let new_root = h.commit(&mut root, &db);
        drop(root);
        self.root = Some(Node::Hash(new_root));
        root_hash
    }

    /// Go `Reset`: drops the referenced root node and cleans all internal state.
    pub fn reset(&mut self) {
        self.root = None;
        self.unhashed = 0;
    }
}

fn node_type(n: &Node) -> &'static str {
    match n {
        Node::Full(_) => "*trie.fullNode",
        Node::Short(_) => "*trie.shortNode",
        Node::Hash(_) => "trie.hashNode",
        Node::Value(_) => "trie.valueNode",
    }
}
