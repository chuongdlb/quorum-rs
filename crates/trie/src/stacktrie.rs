//! Port of `trie/stacktrie.go`.

use std::fmt;
use std::sync::Arc;

use quorum_common::{Hash, EMPTY_ROOT_HASH};
use crate::keccak::keccak256;
use quorum_ethdb::KeyValueWriter;

use crate::encoding::{hex_to_compact, hex_to_compact_in_place, keybytes_to_hex};
use crate::hasher::{begin, finish_list, push_string, LIST_GAP};

/// Database handle of a stack trie (Go `ethdb.KeyValueWriter`).
pub type StackDb = Arc<dyn KeyValueWriter + Send + Sync>;

/// Go `ErrCommitDisabled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitDisabled;

impl fmt::Display for CommitDisabled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("no database for committing")
    }
}

impl std::error::Error for CommitDisabled {}

// List all values that StackTrie#nodeType can hold
const EMPTY_NODE: u8 = 0;
const BRANCH_NODE: u8 = 1;
const EXT_NODE: u8 = 2;
const LEAF_NODE: u8 = 3;
const HASHED_NODE: u8 = 4;

/// Go `StackTrie`: a trie implementation that expects keys to be inserted in order. Once it
/// determines that a subtree will no longer be inserted into, it will hash it and free up the
/// memory it uses.
pub struct StackTrie {
    /// node type (as in branch, ext, leaf)
    node_type: u8,
    /// value contained by this node if it's a leaf
    val: Vec<u8>,
    /// key chunk covered by this (full|ext) node
    key: Vec<u8>,
    /// offset of the key chunk inside a full key
    key_offset: usize,
    /// list of children (for fullnodes and exts)
    children: [Option<Box<StackTrie>>; 16],
    /// Pointer to the commit db, can be nil
    db: Option<StackDb>,
}

impl StackTrie {
    /// Go `NewStackTrie`: allocates and initializes an empty trie.
    pub fn new(db: Option<StackDb>) -> StackTrie {
        StackTrie {
            node_type: EMPTY_NODE,
            val: Vec::new(),
            key: Vec::new(),
            key_offset: 0,
            children: Default::default(),
            db,
        }
    }

    /// Go `NewFromBinary`: initialises a serialized stacktrie with the given db.
    pub fn new_from_binary(data: &[u8], db: Option<StackDb>) -> Result<StackTrie, String> {
        let mut st = StackTrie::new(None);
        let mut r = Reader { data, pos: 0 };
        st.unmarshal_binary(&mut r)?;
        // If a database is used, we need to recursively add it to every child
        if db.is_some() {
            st.set_db(db);
        }
        Ok(st)
    }

    /// Go `MarshalBinary`.
    pub fn marshal_binary(&self) -> Vec<u8> {
        let mut out = gob_encode(self.node_type, &self.val, &self.key, self.key_offset as u8);
        for child in &self.children {
            match child {
                None => out.push(0),
                Some(c) => {
                    out.push(1);
                    out.extend_from_slice(&c.marshal_binary());
                }
            }
        }
        out
    }

    /// Go `UnmarshalBinary`.
    pub fn unmarshal_binary(&mut self, r: &mut Reader<'_>) -> Result<(), String> {
        // The Go code ignores the gob decoding error
        let dec = gob_decode(r).unwrap_or((0, Vec::new(), Vec::new(), 0));
        self.node_type = dec.0;
        self.val = dec.1;
        self.key = dec.2;
        self.key_offset = dec.3 as usize;
        for i in 0..16 {
            let Some(has_child) = r.read_byte() else { return Err("EOF".to_string()) };
            if has_child == 0 {
                continue;
            }
            let mut child = StackTrie::new(None);
            let _ = child.unmarshal_binary(r);
            self.children[i] = Some(Box::new(child));
        }
        Ok(())
    }

    fn set_db(&mut self, db: Option<StackDb>) {
        self.db = db.clone();
        for child in self.children.iter_mut().flatten() {
            child.set_db(db.clone());
        }
    }

    fn from_pool(db: &Option<StackDb>) -> StackTrie {
        StackTrie::new(db.clone())
    }

    fn new_leaf(ko: usize, key: &[u8], val: &[u8], db: &Option<StackDb>) -> StackTrie {
        let mut st = StackTrie::from_pool(db);
        st.node_type = LEAF_NODE;
        st.key_offset = ko;
        st.key.extend_from_slice(&key[ko..]);
        st.val = val.to_vec();
        st
    }

    fn new_ext(ko: usize, key: &[u8], child: Box<StackTrie>, db: &Option<StackDb>) -> StackTrie {
        let mut st = StackTrie::from_pool(db);
        st.node_type = EXT_NODE;
        st.key_offset = ko;
        st.key.extend_from_slice(&key[ko..]);
        st.children[0] = Some(child);
        st
    }

    /// Go `TryUpdate`: inserts a (key, value) pair into the stack trie.
    pub fn try_update(&mut self, key: &[u8], value: &[u8]) {
        let k = keybytes_to_hex(key);
        if value.is_empty() {
            panic!("deletion not supported");
        }
        self.insert(&k[..k.len() - 1], value);
    }

    /// Go `Update`.
    pub fn update(&mut self, key: &[u8], value: &[u8]) {
        self.try_update(key, value)
    }

    /// Go `Reset`.
    pub fn reset(&mut self) {
        self.db = None;
        self.key.clear();
        self.val = Vec::new();
        for c in self.children.iter_mut() {
            *c = None;
        }
        self.node_type = EMPTY_NODE;
        self.key_offset = 0;
    }

    /// Go `getDiffIndex`: given a full key, determines the index at which the chunk pointed by
    /// key_offset is different from the same chunk in the full key.
    fn get_diff_index(&self, key: &[u8]) -> usize {
        let mut diffindex = 0;
        while diffindex < self.key.len() && self.key[diffindex] == key[self.key_offset + diffindex] {
            diffindex += 1;
        }
        diffindex
    }

    /// Go `insert`: inserts a (key, value) pair into the trie.
    fn insert(&mut self, key: &[u8], value: &[u8]) {
        match self.node_type {
            BRANCH_NODE => {
                let idx = key[self.key_offset] as usize;
                // Unresolve elder siblings
                for i in (0..idx).rev() {
                    if let Some(c) = self.children[i].as_mut() {
                        if c.node_type != HASHED_NODE {
                            c.hash_inner();
                        }
                        break;
                    }
                }
                // Add new child
                if self.children[idx].is_none() {
                    let mut c = StackTrie::from_pool(&self.db);
                    c.key_offset = self.key_offset + 1;
                    self.children[idx] = Some(Box::new(c));
                }
                self.children[idx].as_mut().unwrap().insert(key, value);
            }
            EXT_NODE => {
                // Compare both key chunks and see where they differ
                let diffidx = self.get_diff_index(key);

                // Check if chunks are identical. If so, recurse into the child node.
                // Otherwise, the key has to be split into 1) an optional common prefix,
                // 2) the fullnode representing the two differing path, and 3) a leaf for each
                // of the differentiated subtrees.
                if diffidx == self.key.len() {
                    // Ext key and key segment are identical, recurse into the child node.
                    self.children[0].as_mut().unwrap().insert(key, value);
                    return;
                }
                // Save the original part. Depending if the break is at the extension's last
                // byte or not, create an intermediate extension or use the extension's child
                // node directly.
                let child0 = self.children[0].take().unwrap();
                let mut n: Box<StackTrie> = if diffidx < self.key.len() - 1 {
                    Box::new(StackTrie::new_ext(diffidx + 1, &self.key, child0, &self.db))
                } else {
                    // Break on the last byte, no need to insert an extension node: reuse the
                    // current node
                    child0
                };
                // Convert to hash
                n.hash_inner();
                let ko = self.key_offset;
                let orig_idx = self.key[diffidx] as usize;
                let new_idx = key[diffidx + ko] as usize;
                // Create a leaf for the inserted part
                let o = StackTrie::new_leaf(ko + diffidx + 1, key, value, &self.db);
                if diffidx == 0 {
                    // the break is on the first byte, so the current node is converted into a
                    // branch node.
                    self.children[0] = None;
                    self.node_type = BRANCH_NODE;
                    self.children[orig_idx] = Some(n);
                    self.children[new_idx] = Some(Box::new(o));
                } else {
                    // the common prefix is at least one byte long, insert a new intermediate
                    // branch node.
                    let mut p = StackTrie::from_pool(&self.db);
                    p.node_type = BRANCH_NODE;
                    p.key_offset = ko + diffidx;
                    p.children[orig_idx] = Some(n);
                    p.children[new_idx] = Some(Box::new(o));
                    self.children[0] = Some(Box::new(p));
                }
                self.key.truncate(diffidx);
            }
            LEAF_NODE => {
                // Compare both key chunks and see where they differ
                let diffidx = self.get_diff_index(key);

                // Overwriting a key isn't supported, which means that the current leaf is
                // expected to be split into 1) an optional extension for the common prefix of
                // these 2 keys, 2) a fullnode selecting the path on which the keys differ, and
                // 3) one leaf for the differentiated component of each key.
                if diffidx >= self.key.len() {
                    panic!("Trying to insert into existing key");
                }
                let ko = self.key_offset;
                let orig_idx = self.key[diffidx] as usize;
                let new_idx = key[diffidx + ko] as usize;
                // Create the two child leaves: the one containing the original value and the
                // one containing the new value. The child leave will be hashed directly in
                // order to free up some memory.
                let mut orig_leaf = StackTrie::new_leaf(diffidx + 1, &self.key, &self.val, &self.db);
                orig_leaf.hash_inner();
                // Check if the split occurs at the first nibble of the chunk. In that case, no
                // prefix extnode is necessary. Otherwise, create that
                if diffidx == 0 {
                    // Convert current leaf into a branch
                    self.node_type = BRANCH_NODE;
                    self.children[0] = None;
                    let new_leaf = StackTrie::new_leaf(self.key_offset + 1, key, value, &self.db);
                    self.children[orig_idx] = Some(Box::new(orig_leaf));
                    self.children[new_idx] = Some(Box::new(new_leaf));
                } else {
                    // Convert current node into an ext, and insert a child branch node.
                    self.node_type = EXT_NODE;
                    let mut p = StackTrie::new(self.db.clone());
                    p.node_type = BRANCH_NODE;
                    p.key_offset = ko + diffidx;
                    let new_leaf = StackTrie::new_leaf(p.key_offset + 1, key, value, &self.db);
                    p.children[orig_idx] = Some(Box::new(orig_leaf));
                    p.children[new_idx] = Some(Box::new(new_leaf));
                    self.children[0] = Some(Box::new(p));
                }
                // Finally, cut off the key part that has been passed over to the children.
                self.key.truncate(diffidx);
                self.val = Vec::new();
            }
            EMPTY_NODE => {
                self.node_type = LEAF_NODE;
                self.key = key[self.key_offset..].to_vec();
                self.val = value.to_vec();
            }
            HASHED_NODE => panic!("trying to insert into hash"),
            _ => panic!("invalid type"),
        }
    }

    /// Go `hash`: hashes the node and converts it into `hashedNode`, if possible. Possible
    /// outcomes:
    /// 1. The rlp-encoded value was >= 32 bytes: the 32-byte hash is in `val` and the type is
    ///    `hashedNode`.
    /// 2. The rlp-encoded value was < 32 bytes: the <32 byte rlp-encoded value is in `val` and
    ///    the type is `hashedNode` AGAIN.
    ///
    /// This method will also set the type to `hashedNode` and clear `key`.
    fn hash_inner(&mut self) {
        // Shortcut if node is already hashed
        if self.node_type == HASHED_NODE {
            return;
        }
        let mut buf: Vec<u8> = Vec::with_capacity(LIST_GAP + 560);
        begin(&mut buf);
        match self.node_type {
            BRANCH_NODE => {
                for child in self.children.iter_mut() {
                    match child.take() {
                        None => buf.push(0x80),
                        Some(mut c) => {
                            c.hash_inner();
                            if c.val.len() < 32 {
                                // rawNode: embedded RLP
                                buf.extend_from_slice(&c.val);
                            } else {
                                push_string(&mut buf, &c.val);
                            }
                        }
                    }
                }
                buf.push(0x80); // nodes[16] = nilValueNode
            }
            EXT_NODE => {
                let mut c = self.children[0].take().unwrap();
                c.hash_inner();
                push_string(&mut buf, &hex_to_compact(&self.key));
                if c.val.len() < 32 {
                    buf.extend_from_slice(&c.val);
                } else {
                    push_string(&mut buf, &c.val);
                }
            }
            LEAF_NODE => {
                self.key.push(16);
                let sz = hex_to_compact_in_place(&mut self.key);
                push_string(&mut buf, &self.key[..sz]);
                push_string(&mut buf, &self.val);
            }
            EMPTY_NODE => {
                self.val = EMPTY_ROOT_HASH.0.to_vec();
                self.key.clear();
                self.node_type = HASHED_NODE;
                return;
            }
            _ => panic!("Invalid node type"),
        }
        let start = finish_list(&mut buf);
        let enc = &buf[start..];
        self.key.clear();
        self.node_type = HASHED_NODE;
        if enc.len() < 32 {
            self.val = enc.to_vec();
            return;
        }
        // Write the hash to the 'val'. We allocate a new val here to not mutate input values
        let h = keccak256(enc);
        self.val = h.0.to_vec();
        if let Some(db) = &self.db {
            let _ = db.put(&self.val, enc);
        }
    }

    /// Go `Hash`: returns the hash of the current node.
    pub fn hash(&mut self) -> Hash {
        self.hash_inner();
        if self.val.len() != 32 {
            // If the node's RLP isn't 32 bytes long, the node will not be hashed, and instead
            // contain the rlp-encoding of the node. For the top level node, we need to force
            // the hashing.
            return keccak256(&self.val);
        }
        Hash::from_slice(&self.val)
    }

    /// Go `Commit`: will firstly hash the entire trie if it's still not hashed and then commit
    /// all nodes to the associated database. Actually most of the trie nodes MAY have been
    /// committed already. The main purpose here is to commit the root node.
    ///
    /// The associated database is expected, otherwise the whole commit functionality should be
    /// disabled.
    pub fn commit(&mut self) -> Result<Hash, CommitDisabled> {
        let Some(db) = self.db.clone() else { return Err(CommitDisabled) };
        self.hash_inner();
        if self.val.len() != 32 {
            // If the node's RLP isn't 32 bytes long, the node will not be hashed (and
            // committed), and instead contain the rlp-encoding of the node. For the top level
            // node, we need to force the hashing+commit.
            let ret = keccak256(&self.val);
            let _ = db.put(&ret.0, &self.val);
            return Ok(ret);
        }
        Ok(Hash::from_slice(&self.val))
    }
}

/// Reader over serialized stack trie data.
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn read_byte(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.data.len() - self.pos < n {
            return None;
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Some(s)
    }

    /// gob unsigned integer
    fn read_uint(&mut self) -> Option<u64> {
        let b = self.read_byte()?;
        if b < 128 {
            return Some(b as u64);
        }
        let n = (!b as usize).wrapping_add(1) & 0xff; // -int8(b)
        if n == 0 || n > 8 {
            return None;
        }
        let mut v = 0u64;
        for &x in self.read_bytes(n)? {
            v = v << 8 | x as u64;
        }
        Some(v)
    }
}

fn gob_put_uint(out: &mut Vec<u8>, v: u64) {
    if v < 128 {
        out.push(v as u8);
        return;
    }
    let be = v.to_be_bytes();
    let skip = be.iter().take_while(|b| **b == 0).count();
    out.push((!((8 - skip) as u8)).wrapping_add(1)); // -byteCount
    out.extend_from_slice(&be[skip..]);
}

/// The gob type definition message of
/// `struct { Nodetype uint8; Val []byte; Key []byte; KeyOffset uint8 }` (constant).
const GOB_TYPE_DEF: [u8; 56] = [0x37, 0xff, 0x81, 0x03, 0x01, 0x02, 0xff, 0x82, 0x00, 0x01, 0x04, 0x01, 0x08, 0x4e, 0x6f, 0x64, 0x65, 0x74, 0x79, 0x70, 0x65, 0x01, 0x06, 0x00, 0x01, 0x03, 0x56, 0x61, 0x6c, 0x01, 0x0a, 0x00, 0x01, 0x03, 0x4b, 0x65, 0x79, 0x01, 0x0a, 0x00, 0x01, 0x09, 0x4b, 0x65, 0x79, 0x4f, 0x66, 0x66, 0x73, 0x65, 0x74, 0x01, 0x06, 0x00, 0x00, 0x00];

/// `gob.NewEncoder(w).Encode(struct{...})` for the stack trie node header.
fn gob_encode(node_type: u8, val: &[u8], key: &[u8], key_offset: u8) -> Vec<u8> {
    let mut body = vec![0xff, 0x82]; // type id 65
    let mut last = -1i32;
    let mut field = |body: &mut Vec<u8>, idx: i32, f: &dyn Fn(&mut Vec<u8>)| {
        gob_put_uint(body, (idx - last) as u64);
        last = idx;
        f(body);
    };
    if node_type != 0 {
        field(&mut body, 0, &|b| gob_put_uint(b, node_type as u64));
    }
    if !val.is_empty() {
        field(&mut body, 1, &|b| {
            gob_put_uint(b, val.len() as u64);
            b.extend_from_slice(val);
        });
    }
    if !key.is_empty() {
        field(&mut body, 2, &|b| {
            gob_put_uint(b, key.len() as u64);
            b.extend_from_slice(key);
        });
    }
    if key_offset != 0 {
        field(&mut body, 3, &|b| gob_put_uint(b, key_offset as u64));
    }
    body.push(0);
    let mut out = GOB_TYPE_DEF.to_vec();
    gob_put_uint(&mut out, body.len() as u64);
    out.extend_from_slice(&body);
    out
}

type Header = (u8, Vec<u8>, Vec<u8>, u8);

/// `gob.NewDecoder(r).Decode(&dec)` for the stack trie node header.
fn gob_decode(r: &mut Reader<'_>) -> Option<Header> {
    // type definition message(s) (negative type id), then the value message
    loop {
        let len = r.read_uint()? as usize;
        let msg = r.read_bytes(len)?;
        let mut m = Reader { data: msg, pos: 0 };
        let id = m.read_uint()?;
        if id & 1 == 1 {
            continue; // negative id: type definition
        }
        let mut out: Header = (0, Vec::new(), Vec::new(), 0);
        let mut field: i64 = -1;
        loop {
            let delta = m.read_uint()?;
            if delta == 0 {
                break;
            }
            field += delta as i64;
            match field {
                0 => out.0 = m.read_uint()? as u8,
                1 | 2 => {
                    let n = m.read_uint()? as usize;
                    let v = m.read_bytes(n)?.to_vec();
                    if field == 1 {
                        out.1 = v
                    } else {
                        out.2 = v
                    }
                }
                3 => out.3 = m.read_uint()? as u8,
                _ => return None,
            }
        }
        return Some(out);
    }
}

/// Go `types.TrieHasher` (the interface `StackTrie` is passed as to `types.DeriveSha` and
/// `types.NewBlock`).
impl quorum_types::TrieHasher for StackTrie {
    fn reset(&mut self) {
        StackTrie::reset(self)
    }
    fn update(&mut self, key: &[u8], value: &[u8]) {
        StackTrie::update(self, key, value)
    }
    fn hash(&mut self) -> Hash {
        StackTrie::hash(self)
    }
}
