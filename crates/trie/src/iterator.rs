//! Port of `trie/iterator.go`: key-value and node iterators over tries.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::KeyValueStore;

use crate::encoding::{has_term, hex_to_keybytes, keybytes_to_hex};
use crate::errors::MissingNodeError;
use crate::hasher::Hasher;
use crate::node::{decode_node, FullNode, Node};
use crate::trie::{Trie, EMPTY_ROOT, EMPTY_STATE};

/// Go `Iterator`: a key-value trie iterator that traverses a Trie.
pub struct Iterator {
    node_it: Box<dyn NodeIterator>,
    /// Current data key on which the iterator is positioned on
    pub key: Vec<u8>,
    /// Current data value on which the iterator is positioned on
    pub value: Vec<u8>,
    pub err: Option<MissingNodeError>,
}

impl Iterator {
    /// Go `NewIterator`: creates a new key-value iterator from a node iterator. Note that the
    /// value returned by the iterator is raw. If the content is encoded (e.g. storage value
    /// is RLP-encoded), it's caller's duty to decode it.
    pub fn new(it: Box<dyn NodeIterator>) -> Iterator {
        Iterator { node_it: it, key: Vec::new(), value: Vec::new(), err: None }
    }

    /// Go `Iterator.Next`: moves the iterator forward one key-value entry.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> bool {
        while self.node_it.next(true) {
            if self.node_it.leaf() {
                self.key = self.node_it.leaf_key();
                self.value = self.node_it.leaf_blob().to_vec();
                return true;
            }
        }
        self.key = Vec::new();
        self.value = Vec::new();
        self.err = self.node_it.error();
        false
    }

    /// Go `Iterator.Prove`: generates the Merkle proof for the leaf node the iterator is
    /// currently positioned on.
    pub fn prove(&self) -> Vec<Vec<u8>> {
        self.node_it.leaf_proof()
    }
}

/// Go `NodeIterator`: an iterator to traverse the trie pre-order.
pub trait NodeIterator {
    /// Moves the iterator to the next node. If the parameter is false, any child nodes will
    /// be skipped.
    fn next(&mut self, descend: bool) -> bool;

    /// The error status of the iterator.
    fn error(&self) -> Option<MissingNodeError>;

    /// The hash of the current node.
    fn hash(&self) -> Hash;

    /// The hash of the parent of the current node. The hash may be the one grandparent if the
    /// immediate parent is an internal node with no hash.
    fn parent(&self) -> Hash;

    /// The hex-encoded path to the current node. Callers must not retain references to the
    /// return value after calling `next`. For leaf nodes, the last element of the path is the
    /// 'terminator symbol' 0x10.
    fn path(&self) -> &[u8];

    /// Whether the current node is a leaf node.
    fn leaf(&self) -> bool;

    /// The key of the leaf. Panics if the iterator is not positioned at a leaf.
    fn leaf_key(&self) -> Vec<u8>;

    /// The content of the leaf. Panics if the iterator is not positioned at a leaf.
    fn leaf_blob(&self) -> &[u8];

    /// The Merkle proof of the leaf. Panics if the iterator is not positioned at a leaf.
    fn leaf_proof(&self) -> Vec<Vec<u8>>;

    /// Sets an intermediate database to use for looking up trie nodes before reaching into
    /// the real persistent layer.
    ///
    /// This is not required for normal operation, rather is an optimization for cases where
    /// trie nodes can be recovered from some external mechanism without reading from disk. In
    /// those cases, this resolver allows short circuiting accesses and returning them from
    /// memory.
    fn add_resolver(&mut self, resolver: Arc<dyn KeyValueStore>);
}

/// Go `nodeIteratorState`: the iteration state at one particular node of the trie, which can
/// be resumed at a later invocation.
struct State {
    /// Hash of the node being iterated (zero if not standalone)
    hash: Hash,
    /// Trie node being iterated
    node: Option<Node>,
    /// Hash of the first full ancestor node (zero if current is the root)
    parent: Hash,
    /// Child to be processed next
    index: isize,
    /// Length of the path to this node
    pathlen: usize,
}

/// `nodeIterator.err`.
enum IterErr {
    None,
    /// Go `errIteratorEnd`
    End,
    /// Go `seekError`
    Seek { key: Vec<u8>, err: MissingNodeError },
    Missing(MissingNodeError),
}

/// Failure of a `peek`.
enum PeekErr {
    End,
    Missing(MissingNodeError),
}

struct Step {
    state: State,
    /// Whether the parent's (current stack top) child index has to be incremented on push
    incr_parent: bool,
    path: Vec<u8>,
}

/// Go `nodeIterator`.
struct NodeIter {
    /// Trie being iterated (`None` for the zero value iterator Go returns for `emptyState`)
    trie: Option<Trie>,
    stack: Vec<State>,
    path: Vec<u8>,
    err: IterErr,
    resolver: Option<Arc<dyn KeyValueStore>>,
}

impl Trie {
    /// Go `NodeIterator`: returns an iterator that returns nodes of the trie. Iteration starts
    /// at the key after the given start key.
    pub fn node_iterator(&mut self, start: &[u8]) -> Box<dyn NodeIterator> {
        if self.hash() == EMPTY_STATE {
            return Box::new(NodeIter { trie: None, stack: Vec::new(), path: Vec::new(), err: IterErr::None, resolver: None });
        }
        let mut it = NodeIter { trie: Some(self.clone()), stack: Vec::new(), path: Vec::new(), err: IterErr::None, resolver: None };
        it.err = it.seek(start);
        Box::new(it)
    }
}

impl NodeIter {
    fn trie(&mut self) -> &mut Trie {
        self.trie.as_mut().expect("invalid memory address or nil pointer dereference")
    }

    fn top(&self) -> Option<&State> {
        self.stack.last()
    }

    fn seek(&mut self, prefix: &[u8]) -> IterErr {
        // The path we're looking for is the hex encoded key without terminator.
        let mut key = keybytes_to_hex(prefix);
        key.pop();
        // Move forward until we're just before the closest match to key.
        loop {
            match self.peek_seek(&key) {
                Err(PeekErr::End) => return IterErr::End,
                Err(PeekErr::Missing(e)) => return IterErr::Seek { key: prefix.to_vec(), err: e },
                Ok(step) => {
                    if step.path[..] >= key[..] {
                        return IterErr::None;
                    }
                    self.push(step);
                }
            }
        }
    }

    /// Go `init`: initializes the iterator.
    fn init(&mut self) -> Result<State, PeekErr> {
        let root = self.trie().hash();
        let mut state =
            State { hash: Hash::ZERO, node: self.trie().root_node().cloned(), parent: Hash::ZERO, index: -1, pathlen: 0 };
        if root != EMPTY_ROOT {
            state.hash = root;
        }
        self.resolve_state(&mut state, &[]).map_err(PeekErr::Missing)?;
        Ok(state)
    }

    /// Go `peek`: creates the next state of the iterator.
    fn peek(&mut self, descend: bool) -> Result<Step, PeekErr> {
        // Initialize the iterator if we've just started.
        if self.stack.is_empty() {
            let state = self.init()?;
            return Ok(Step { state, incr_parent: false, path: Vec::new() });
        }
        if !descend {
            // If we're skipping children, pop the current node first
            self.pop();
        }
        // Continue iteration to the next child
        while let Some(parent) = self.stack.last() {
            let mut ancestor = parent.hash;
            if ancestor == Hash::ZERO {
                ancestor = parent.parent;
            }
            if let Some((mut state, path)) = self.next_child(ancestor) {
                self.resolve_state(&mut state, &path).map_err(PeekErr::Missing)?;
                return Ok(Step { state, incr_parent: true, path });
            }
            // No more child nodes, move back up.
            self.pop();
        }
        Err(PeekErr::End)
    }

    /// Go `peekSeek`: like peek, but it also tries to skip resolving hashes by skipping over
    /// the siblings that do not lead towards the desired seek position.
    fn peek_seek(&mut self, seek_key: &[u8]) -> Result<Step, PeekErr> {
        // Initialize the iterator if we've just started.
        if self.stack.is_empty() {
            let state = self.init()?;
            return Ok(Step { state, incr_parent: false, path: Vec::new() });
        }
        if !seek_key.starts_with(&self.path) {
            // If we're skipping children, pop the current node first
            self.pop();
        }
        // Continue iteration to the next child
        while let Some(parent) = self.stack.last() {
            let mut ancestor = parent.hash;
            if ancestor == Hash::ZERO {
                ancestor = parent.parent;
            }
            if let Some((mut state, path)) = self.next_child_at(ancestor, seek_key) {
                self.resolve_state(&mut state, &path).map_err(PeekErr::Missing)?;
                return Ok(Step { state, incr_parent: true, path });
            }
            // No more child nodes, move back up.
            self.pop();
        }
        Err(PeekErr::End)
    }

    fn resolve_hash(&mut self, hash: &Hash, path: &[u8]) -> Result<Node, MissingNodeError> {
        if let Some(r) = &self.resolver {
            if let Ok(blob) = r.get(&hash.0) {
                if !blob.is_empty() {
                    if let Ok(resolved) = decode_node(Some(hash), &blob) {
                        return Ok(resolved);
                    }
                }
            }
        }
        self.trie().resolve_hash(hash, path)
    }

    fn resolve_state(&mut self, st: &mut State, path: &[u8]) -> Result<(), MissingNodeError> {
        if let Some(Node::Hash(h)) = &st.node {
            let h = *h;
            let resolved = self.resolve_hash(&h, path)?;
            st.node = Some(resolved);
            st.hash = h;
        }
        Ok(())
    }

    fn next_child(&mut self, ancestor: Hash) -> Option<(State, Vec<u8>)> {
        let top = self.stack.len() - 1;
        match self.stack[top].node.clone() {
            Some(Node::Full(n)) => {
                // Full node, move to the first non-nil child.
                if let Some((state, path, index)) = find_child(&n, self.stack[top].index + 1, &self.path, ancestor) {
                    self.stack[top].index = index as isize - 1;
                    return Some((state, path));
                }
            }
            Some(Node::Short(n)) => {
                // Short node, return the pointer singleton child
                if self.stack[top].index < 0 {
                    let hash = n.val.as_ref().map_or(None, |v| v.cache().0).unwrap_or(Hash::ZERO);
                    let state =
                        State { hash, node: n.val.clone(), parent: ancestor, index: -1, pathlen: self.path.len() };
                    let mut path = self.path.clone();
                    path.extend_from_slice(&n.key);
                    return Some((state, path));
                }
            }
            _ => {}
        }
        None
    }

    /// Go `nextChildAt`: similar to nextChild, except that it targets a child as close to the
    /// target key as possible, thus skipping siblings.
    fn next_child_at(&mut self, ancestor: Hash, key: &[u8]) -> Option<(State, Vec<u8>)> {
        let top = self.stack.len() - 1;
        match self.stack[top].node.clone() {
            Some(Node::Full(n)) => {
                // Full node, move to the first non-nil child before the desired key position
                let (mut state, mut path, mut index) =
                    find_child(&n, self.stack[top].index + 1, &self.path, ancestor)?; // No more children in this fullnode
                // If the child we found is already past the seek position, just return it.
                if path[..] >= *key {
                    self.stack[top].index = index as isize - 1;
                    return Some((state, path));
                }
                // The child is before the seek position. Try advancing
                loop {
                    let next = find_child(&n, index as isize + 1, &self.path, ancestor);
                    // If we run out of children, or skipped past the target, return the previous one
                    match next {
                        Some((ns, np, ni)) if np[..] < *key => {
                            // We found a better child closer to the target
                            state = ns;
                            path = np;
                            index = ni;
                        }
                        _ => {
                            self.stack[top].index = index as isize - 1;
                            return Some((state, path));
                        }
                    }
                }
            }
            Some(Node::Short(n)) => {
                // Short node, return the pointer singleton child
                if self.stack[top].index < 0 {
                    let hash = n.val.as_ref().map_or(None, |v| v.cache().0).unwrap_or(Hash::ZERO);
                    let state =
                        State { hash, node: n.val.clone(), parent: ancestor, index: -1, pathlen: self.path.len() };
                    let mut path = self.path.clone();
                    path.extend_from_slice(&n.key);
                    return Some((state, path));
                }
            }
            _ => {}
        }
        None
    }

    fn push(&mut self, step: Step) {
        self.path = step.path;
        if step.incr_parent {
            if let Some(parent) = self.stack.last_mut() {
                parent.index += 1;
            }
        }
        self.stack.push(step.state);
    }

    fn pop(&mut self) {
        let parent = self.stack.pop().expect("pop of empty iterator stack");
        self.path.truncate(parent.pathlen);
    }
}

/// Go `findChild`.
fn find_child(n: &FullNode, index: isize, path: &[u8], ancestor: Hash) -> Option<(State, Vec<u8>, usize)> {
    let mut i = index.max(0) as usize;
    while i < n.children.len() {
        if let Some(child) = &n.children[i] {
            let hash = child.cache().0.unwrap_or(Hash::ZERO);
            let state = State { hash, node: Some(child.clone()), parent: ancestor, index: -1, pathlen: path.len() };
            let mut child_path = Vec::with_capacity(path.len() + 1);
            child_path.extend_from_slice(path);
            child_path.push(i as u8);
            return Some((state, child_path, i));
        }
        i += 1;
    }
    None
}

impl NodeIterator for NodeIter {
    fn hash(&self) -> Hash {
        self.top().map_or(Hash::ZERO, |s| s.hash)
    }

    fn parent(&self) -> Hash {
        self.top().map_or(Hash::ZERO, |s| s.parent)
    }

    fn leaf(&self) -> bool {
        has_term(&self.path)
    }

    fn leaf_key(&self) -> Vec<u8> {
        if let Some(Some(Node::Value(_))) = self.top().map(|s| &s.node) {
            return hex_to_keybytes(&self.path);
        }
        panic!("not at leaf")
    }

    fn leaf_blob(&self) -> &[u8] {
        if let Some(Some(Node::Value(v))) = self.top().map(|s| &s.node) {
            return v;
        }
        panic!("not at leaf")
    }

    fn leaf_proof(&self) -> Vec<Vec<u8>> {
        if let Some(Some(Node::Value(_))) = self.top().map(|s| &s.node) {
            let mut hasher = Hasher::new();
            let mut proofs = Vec::with_capacity(self.stack.len());
            for (i, item) in self.stack[..self.stack.len() - 1].iter().enumerate() {
                // Gather nodes that end up as hash nodes (or the root)
                let node = item.node.as_ref().expect("nil node in iterator stack");
                let (enc, hashed) = hasher.proof_hash(node);
                if hashed.is_some() || i == 0 {
                    proofs.push(enc);
                }
            }
            return proofs;
        }
        panic!("not at leaf")
    }

    fn path(&self) -> &[u8] {
        &self.path
    }

    fn error(&self) -> Option<MissingNodeError> {
        match &self.err {
            IterErr::None | IterErr::End => None,
            IterErr::Seek { err, .. } => Some(err.clone()),
            IterErr::Missing(e) => Some(e.clone()),
        }
    }

    /// Go `Next`: moves the iterator to the next node, returning whether there are any further
    /// nodes. In case of an internal error this method returns false and sets the error to the
    /// encountered failure. If `descend` is false, skips iterating over any subnodes of the
    /// current node.
    fn next(&mut self, descend: bool) -> bool {
        if let IterErr::End = self.err {
            return false;
        }
        if let IterErr::Seek { key, .. } = &self.err {
            let key = key.clone();
            self.err = self.seek(&key);
            if !matches!(self.err, IterErr::None) {
                return false;
            }
        }
        // Otherwise step forward with the iterator and report any errors.
        match self.peek(descend) {
            Err(PeekErr::End) => {
                self.err = IterErr::End;
                false
            }
            Err(PeekErr::Missing(e)) => {
                self.err = IterErr::Missing(e);
                false
            }
            Ok(step) => {
                self.err = IterErr::None;
                self.push(step);
                true
            }
        }
    }

    fn add_resolver(&mut self, resolver: Arc<dyn KeyValueStore>) {
        self.resolver = Some(resolver);
    }
}

/// Go `compareNodes`.
fn compare_nodes(a: &dyn NodeIterator, b: &dyn NodeIterator) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match a.path().cmp(b.path()) {
        Equal => {}
        o => return o,
    }
    if a.leaf() && !b.leaf() {
        return Less;
    } else if b.leaf() && !a.leaf() {
        return Greater;
    }
    match a.hash().0.cmp(&b.hash().0) {
        Equal => {}
        o => return o,
    }
    if a.leaf() && b.leaf() {
        return a.leaf_blob().cmp(b.leaf_blob());
    }
    Equal
}

/// Go `differenceIterator`.
struct DifferenceIterator {
    /// Nodes returned are those in b - a.
    a: Box<dyn NodeIterator>,
    b: Box<dyn NodeIterator>,
    /// Indicates a has run out of elements
    eof: bool,
    /// Number of nodes scanned on either trie
    count: Arc<AtomicUsize>,
}

/// Go `NewDifferenceIterator`: constructs a NodeIterator that iterates over elements in b that
/// are not in a. Returns the iterator, and a counter recording the number of nodes seen.
pub fn new_difference_iterator(
    mut a: Box<dyn NodeIterator>,
    b: Box<dyn NodeIterator>,
) -> (Box<dyn NodeIterator>, Arc<AtomicUsize>) {
    a.next(true);
    let count = Arc::new(AtomicUsize::new(0));
    (Box::new(DifferenceIterator { a, b, eof: false, count: count.clone() }), count)
}

impl NodeIterator for DifferenceIterator {
    fn hash(&self) -> Hash {
        self.b.hash()
    }
    fn parent(&self) -> Hash {
        self.b.parent()
    }
    fn leaf(&self) -> bool {
        self.b.leaf()
    }
    fn leaf_key(&self) -> Vec<u8> {
        self.b.leaf_key()
    }
    fn leaf_blob(&self) -> &[u8] {
        self.b.leaf_blob()
    }
    fn leaf_proof(&self) -> Vec<Vec<u8>> {
        self.b.leaf_proof()
    }
    fn path(&self) -> &[u8] {
        self.b.path()
    }
    fn add_resolver(&mut self, _resolver: Arc<dyn KeyValueStore>) {
        panic!("not implemented")
    }

    fn next(&mut self, _descend: bool) -> bool {
        // Invariants:
        // - We always advance at least one element in b.
        // - At the start of this function, a's path is lexically greater than b's.
        if !self.b.next(true) {
            return false;
        }
        self.count.fetch_add(1, Ordering::Relaxed);

        if self.eof {
            // a has reached eof, so we just return all elements from b
            return true;
        }

        loop {
            match compare_nodes(&*self.a, &*self.b) {
                std::cmp::Ordering::Less => {
                    // b jumped past a; advance a
                    if !self.a.next(true) {
                        self.eof = true;
                        return true;
                    }
                    self.count.fetch_add(1, Ordering::Relaxed);
                }
                std::cmp::Ordering::Greater => {
                    // b is before a
                    return true;
                }
                std::cmp::Ordering::Equal => {
                    // a and b are identical; skip this whole subtree if the nodes have hashes
                    let has_hash = self.a.hash() == Hash::ZERO;
                    if !self.b.next(has_hash) {
                        return false;
                    }
                    self.count.fetch_add(1, Ordering::Relaxed);
                    if !self.a.next(has_hash) {
                        self.eof = true;
                        return true;
                    }
                    self.count.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn error(&self) -> Option<MissingNodeError> {
        self.a.error().or_else(|| self.b.error())
    }
}

/// Go `unionIterator`.
struct UnionIterator {
    /// Nodes returned are the union of the ones in these iterators (a `container/heap`)
    items: Vec<Box<dyn NodeIterator>>,
    /// Number of nodes scanned across all tries
    count: Arc<AtomicUsize>,
}

/// Go `container/heap` over `nodeIteratorHeap`.
fn heap_less(h: &[Box<dyn NodeIterator>], i: usize, j: usize) -> bool {
    compare_nodes(&*h[i], &*h[j]) == std::cmp::Ordering::Less
}

fn heap_up(h: &mut [Box<dyn NodeIterator>], mut j: usize) {
    loop {
        if j == 0 {
            break;
        }
        let i = (j - 1) / 2; // parent
        if i == j || !heap_less(h, j, i) {
            break;
        }
        h.swap(i, j);
        j = i;
    }
}

fn heap_down(h: &mut [Box<dyn NodeIterator>], i0: usize, n: usize) -> bool {
    let mut i = i0;
    loop {
        let j1 = 2 * i + 1;
        if j1 >= n {
            break;
        }
        let mut j = j1; // left child
        let j2 = j1 + 1;
        if j2 < n && heap_less(h, j2, j1) {
            j = j2; // = 2*i + 2  // right child
        }
        if !heap_less(h, j, i) {
            break;
        }
        h.swap(i, j);
        i = j;
    }
    i > i0
}

fn heap_push(h: &mut Vec<Box<dyn NodeIterator>>, x: Box<dyn NodeIterator>) {
    h.push(x);
    let n = h.len() - 1;
    heap_up(h, n);
}

fn heap_pop(h: &mut Vec<Box<dyn NodeIterator>>) -> Box<dyn NodeIterator> {
    let n = h.len() - 1;
    h.swap(0, n);
    heap_down(h, 0, n);
    h.pop().unwrap()
}

/// Go `NewUnionIterator`: constructs a NodeIterator that iterates over elements in the union of
/// the provided NodeIterators. Returns the iterator, and a counter recording the number of
/// nodes visited.
pub fn new_union_iterator(iters: Vec<Box<dyn NodeIterator>>) -> (Box<dyn NodeIterator>, Arc<AtomicUsize>) {
    let mut h = iters;
    let n = h.len();
    // heap.Init
    let mut i = n as isize / 2 - 1;
    while i >= 0 {
        heap_down(&mut h, i as usize, n);
        i -= 1;
    }
    let count = Arc::new(AtomicUsize::new(0));
    (Box::new(UnionIterator { items: h, count: count.clone() }), count)
}

impl NodeIterator for UnionIterator {
    fn hash(&self) -> Hash {
        self.items[0].hash()
    }
    fn parent(&self) -> Hash {
        self.items[0].parent()
    }
    fn leaf(&self) -> bool {
        self.items[0].leaf()
    }
    fn leaf_key(&self) -> Vec<u8> {
        self.items[0].leaf_key()
    }
    fn leaf_blob(&self) -> &[u8] {
        self.items[0].leaf_blob()
    }
    fn leaf_proof(&self) -> Vec<Vec<u8>> {
        self.items[0].leaf_proof()
    }
    fn path(&self) -> &[u8] {
        self.items[0].path()
    }
    fn add_resolver(&mut self, _resolver: Arc<dyn KeyValueStore>) {
        panic!("not implemented")
    }

    /// Go `unionIterator.Next`: returns the next node in the union of tries being iterated
    /// over.
    ///
    /// It does this by maintaining a heap of iterators, sorted by the iteration order of their
    /// next elements, with one entry for each source trie. Each time Next() is called, it
    /// takes the least element from the heap to return, advancing any other iterators that
    /// also point to that same element. These iterators are called with descend=false, since
    /// we know that any nodes under these nodes will also be duplicates, found in the
    /// currently selected iterator. Whenever an iterator is advanced, it is pushed back into
    /// the heap if it still has elements remaining.
    ///
    /// In the case that descend=false - eg, we're asked to ignore all subnodes of the current
    /// node - we also advance any iterators in the heap that have the current path as a prefix.
    fn next(&mut self, descend: bool) -> bool {
        if self.items.is_empty() {
            return false;
        }
        // Get the next key from the union
        let mut least = heap_pop(&mut self.items);

        // Skip over other nodes as long as they're identical, or, if we're not descending, as
        // long as they have the same prefix as the current node.
        while !self.items.is_empty()
            && ((!descend && self.items[0].path().starts_with(least.path()))
                || compare_nodes(&*least, &*self.items[0]) == std::cmp::Ordering::Equal)
        {
            let mut skipped = heap_pop(&mut self.items);
            // Skip the whole subtree if the nodes have hashes; otherwise just skip this node
            let skip_descend = skipped.hash() == Hash::ZERO;
            if skipped.next(skip_descend) {
                self.count.fetch_add(1, Ordering::Relaxed);
                // If there are more elements, push the iterator back on the heap
                heap_push(&mut self.items, skipped);
            }
        }
        if least.next(descend) {
            self.count.fetch_add(1, Ordering::Relaxed);
            heap_push(&mut self.items, least);
        }
        !self.items.is_empty()
    }

    fn error(&self) -> Option<MissingNodeError> {
        for it in &self.items {
            if let Some(e) = it.error() {
                return Some(e);
            }
        }
        None
    }
}
