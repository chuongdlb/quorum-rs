//! The dirty node table of the trie database (Go `Database.dirties`, a `map[Hash]*cachedNode`).
//!
//! A hash map from the 32 byte node hash to the whole cached node costs about 170 bytes of table
//! per node (key, value and the slack of a power-of-two table), which is more than the average
//! node itself. Here the nodes live in fixed size pages of slots (the hash is stored once, in the
//! slot) and the hash index only holds 4 byte slot numbers. The flush list of the database links
//! nodes by slot number as well.
//!
//! Pages without live nodes are released by [`Dirties::shrink`], so a database that flushed
//! everything gives its memory back.

use std::ops::Index;

use hashbrown::HashTable;
use quorum_common::Hash;

use crate::database::CachedNode;

/// "No slot": the end of the flush list (Go's zero hash).
pub(crate) const NIL: u32 = u32::MAX;

const PAGE_BITS: u32 = 12;
const PAGE: usize = 1 << PAGE_BITS;

struct Slot {
    hash: Hash,
    node: Option<CachedNode>,
}

pub(crate) struct Dirties {
    pages: Vec<Option<Box<[Slot]>>>,
    /// live nodes per page
    live: Vec<u16>,
    /// free slots of the allocated pages
    free: Vec<u32>,
    /// released page numbers, reused before the table grows
    free_pages: Vec<usize>,
    /// page being filled and the next unused offset in it
    cur_page: usize,
    cur_off: usize,
    index: HashTable<u32>,
    count: usize,
}

#[inline]
fn h64(h: &Hash) -> u64 {
    u64::from_le_bytes(h.0[..8].try_into().unwrap())
}

impl Dirties {
    pub fn new() -> Dirties {
        Dirties {
            pages: Vec::new(),
            live: Vec::new(),
            free: Vec::new(),
            free_pages: Vec::new(),
            cur_page: 0,
            cur_off: PAGE,
            index: HashTable::new(),
            count: 0,
        }
    }

    #[inline]
    fn slot(&self, idx: u32) -> &Slot {
        &self.pages[(idx >> PAGE_BITS) as usize].as_ref().expect("released page")[idx as usize & (PAGE - 1)]
    }

    #[inline]
    fn slot_mut(&mut self, idx: u32) -> &mut Slot {
        &mut self.pages[(idx >> PAGE_BITS) as usize].as_mut().expect("released page")[idx as usize & (PAGE - 1)]
    }

    fn find(&self, h: &Hash) -> Option<u32> {
        let pages = &self.pages;
        self.index
            .find(h64(h), |&i| {
                pages[(i >> PAGE_BITS) as usize].as_ref().unwrap()[i as usize & (PAGE - 1)].hash == *h
            })
            .copied()
    }

    /// The slot number of a node.
    pub fn idx(&self, h: &Hash) -> Option<u32> {
        self.find(h)
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn contains_key(&self, h: &Hash) -> bool {
        self.find(h).is_some()
    }

    pub fn get(&self, h: &Hash) -> Option<&CachedNode> {
        self.find(h).map(|i| self.slot(i).node.as_ref().unwrap())
    }

    pub fn get_mut(&mut self, h: &Hash) -> Option<&mut CachedNode> {
        self.find(h).map(move |i| self.slot_mut(i).node.as_mut().unwrap())
    }

    pub fn at(&self, idx: u32) -> &CachedNode {
        self.slot(idx).node.as_ref().expect("free slot")
    }

    pub fn at_mut(&mut self, idx: u32) -> &mut CachedNode {
        self.slot_mut(idx).node.as_mut().expect("free slot")
    }

    pub fn hash_at(&self, idx: u32) -> Hash {
        self.slot(idx).hash
    }

    fn alloc_slot(&mut self) -> u32 {
        if let Some(i) = self.free.pop() {
            return i;
        }
        if self.cur_off == PAGE {
            let p = match self.free_pages.pop() {
                Some(p) => p,
                None => {
                    self.pages.push(None);
                    self.live.push(0);
                    self.pages.len() - 1
                }
            };
            let page: Vec<Slot> = (0..PAGE).map(|_| Slot { hash: Hash::ZERO, node: None }).collect();
            self.pages[p] = Some(page.into_boxed_slice());
            self.cur_page = p;
            self.cur_off = 0;
        }
        let idx = ((self.cur_page << PAGE_BITS) + self.cur_off) as u32;
        self.cur_off += 1;
        idx
    }

    /// Inserts a node, returning its slot (an existing node of the same hash is replaced).
    pub fn insert_idx(&mut self, h: Hash, node: CachedNode) -> u32 {
        if let Some(i) = self.find(&h) {
            self.slot_mut(i).node = Some(node);
            return i;
        }
        self.insert_new(h, node)
    }

    /// Inserts a node whose hash is known to be absent (the caller just looked it up).
    pub fn insert_new(&mut self, h: Hash, node: CachedNode) -> u32 {
        debug_assert!(self.find(&h).is_none());
        let idx = self.alloc_slot();
        {
            let s = self.slot_mut(idx);
            s.hash = h;
            s.node = Some(node);
        }
        self.live[(idx >> PAGE_BITS) as usize] += 1;
        let pages = &self.pages;
        self.index.insert_unique(h64(&h), idx, |&i| {
            h64(&pages[(i >> PAGE_BITS) as usize].as_ref().unwrap()[i as usize & (PAGE - 1)].hash)
        });
        self.count += 1;
        idx
    }

    pub fn insert(&mut self, h: Hash, node: CachedNode) {
        self.insert_idx(h, node);
    }

    /// Removes the node in a slot.
    pub fn remove_at(&mut self, idx: u32) -> CachedNode {
        let h = self.slot(idx).hash;
        let pages = &self.pages;
        let entry = self
            .index
            .find_entry(h64(&h), |&i| i == idx)
            .unwrap_or_else(|_| panic!("dirty node index inconsistent"));
        entry.remove();
        let _ = pages;
        let node = self.slot_mut(idx).node.take().expect("free slot");
        self.live[(idx >> PAGE_BITS) as usize] -= 1;
        self.free.push(idx);
        self.count -= 1;
        node
    }

    pub fn remove(&mut self, h: &Hash) -> Option<CachedNode> {
        let idx = self.find(h)?;
        Some(self.remove_at(idx))
    }

    /// The hashes of all nodes.
    pub fn keys(&self) -> impl Iterator<Item = &Hash> + '_ {
        self.pages.iter().flatten().flat_map(|p| p.iter()).filter(|s| s.node.is_some()).map(|s| &s.hash)
    }

    /// Releases the memory of pages and index slots that are no longer needed.
    pub fn shrink(&mut self) {
        let mut released = false;
        for p in 0..self.pages.len() {
            if self.pages[p].is_some() && self.live[p] == 0 && !(p == self.cur_page && self.cur_off < PAGE) {
                self.pages[p] = None;
                self.free_pages.push(p);
                released = true;
            }
        }
        if released {
            let pages = &self.pages;
            self.free.retain(|&i| pages[(i >> PAGE_BITS) as usize].is_some());
        }
        let pages = &self.pages;
        self.index.shrink_to_fit(|&i| {
            h64(&pages[(i >> PAGE_BITS) as usize].as_ref().unwrap()[i as usize & (PAGE - 1)].hash)
        });
    }
}

impl Index<&Hash> for Dirties {
    type Output = CachedNode;
    fn index(&self, h: &Hash) -> &CachedNode {
        self.get(h).expect("dirty node not found")
    }
}
