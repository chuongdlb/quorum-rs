//! Port of `core/state/snapshot/iterator_fast.go`: the fast merge iterator over all layers of
//! a snapshot stack.

use std::collections::HashMap;

use quorum_common::Hash;

use crate::error::{Error, Result};
use crate::iterator::{AccountIterator, SnapIterator, StorageIterator};
use crate::snapshot::{Layer, Tree};

/// The iterator a fast iterator merges: the account or the storage kind.
enum Sub {
    Account(Box<dyn AccountIterator>),
    Storage(Box<dyn StorageIterator>),
}

impl Sub {
    fn next(&mut self) -> bool {
        match self {
            Sub::Account(i) => i.next(),
            Sub::Storage(i) => i.next(),
        }
    }
    fn hash(&self) -> Hash {
        match self {
            Sub::Account(i) => i.hash(),
            Sub::Storage(i) => i.hash(),
        }
    }
    fn error(&self) -> Option<Error> {
        match self {
            Sub::Account(i) => i.error(),
            Sub::Storage(i) => i.error(),
        }
    }
    fn release(&mut self) {
        match self {
            Sub::Account(i) => i.release(),
            Sub::Storage(i) => i.release(),
        }
    }
    fn account(&mut self) -> Option<Vec<u8>> {
        match self {
            Sub::Account(i) => i.account(),
            Sub::Storage(_) => panic!("interface conversion: not an AccountIterator"),
        }
    }
    fn slot(&mut self) -> Option<Vec<u8>> {
        match self {
            Sub::Storage(i) => i.slot(),
            Sub::Account(_) => panic!("interface conversion: not a StorageIterator"),
        }
    }
}

/// Go `weightedIterator`: a iterator with an assigned weight. It is used to prioritise which
/// account or storage slot is the correct one if multiple iterators find the same one (modified
/// in multiple consecutive blocks).
struct WeightedIterator {
    it: Sub,
    priority: usize,
}

/// Go `fastIterator`: a more optimized multi-layer iterator which maintains a direct mapping of
/// all iterators leading down to the bottom layer.
pub(crate) struct FastIterator {
    /// The currently positioned account blob
    cur_account: Option<Vec<u8>>,
    /// The currently positioned storage slot
    cur_slot: Option<Vec<u8>>,
    iterators: Vec<WeightedIterator>,
    initiated: bool,
    account: bool,
    fail: Option<Error>,
}

/// Go `sort.Sort(weightedIterators)`.
fn sort_iterators(its: &mut [WeightedIterator]) {
    its.sort_by(|a, b| a.it.hash().0.cmp(&b.it.hash().0).then(a.priority.cmp(&b.priority)));
}

/// Go `newFastIterator`: creates a new hierarchical account or storage iterator with one
/// element per diff layer. The returned combo iterator can be used to walk over the entire
/// snapshot diff stack simultaneously.
pub(crate) fn new_fast_iterator(
    tree: &Tree,
    root: &Hash,
    account: &Hash,
    seek: &Hash,
    account_iterator: bool,
) -> Result<FastIterator> {
    let snap = tree.snapshot_layer(root).ok_or_else(|| Error::Other(format!("unknown snapshot: {}", hex_str(&root.0))))?;
    let mut fi = FastIterator {
        cur_account: None,
        cur_slot: None,
        iterators: Vec::new(),
        initiated: false,
        account: account_iterator,
        fail: None,
    };
    let mut current: Option<Layer> = Some(snap);
    let mut depth = 0;
    while let Some(layer) = current {
        if account_iterator {
            fi.iterators.push(WeightedIterator { it: Sub::Account(layer.account_iterator(seek)), priority: depth });
        } else {
            // If the whole storage is destructed in this layer, don't bother deeper layer anymore.
            // But we should still keep the iterator for this layer, since the iterator can contain
            // some valid slots which belongs to the re-created account.
            let (it, destructed) = layer.storage_iterator(account, seek);
            fi.iterators.push(WeightedIterator { it: Sub::Storage(it), priority: depth });
            if destructed {
                break;
            }
        }
        current = layer.parent_layer();
        depth += 1;
    }
    fi.init();
    Ok(fi)
}

fn hex_str(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl FastIterator {
    /// A fast iterator over hand-made storage iterators (the struct literal of Go
    /// `TestFastIteratorBasics`); `init` runs the positioning `newFastIterator` does.
    #[cfg(test)]
    pub(crate) fn for_test(iterators: Vec<(Box<dyn StorageIterator>, usize)>, init: bool) -> FastIterator {
        let mut fi = FastIterator {
            cur_account: None,
            cur_slot: None,
            iterators: iterators.into_iter().map(|(it, priority)| WeightedIterator { it: Sub::Storage(it), priority }).collect(),
            initiated: false,
            account: false,
            fail: None,
        };
        if init {
            fi.init();
        }
        fi
    }

    /// Go `init`: walks over all the iterators and resolves any clashes between them, after
    /// which it prepares the stack for step-by-step iteration.
    fn init(&mut self) {
        // Track which account hashes are iterators positioned on
        let mut positioned: HashMap<Hash, usize> = HashMap::new();

        // Position all iterators and track how many remain live
        let mut i: isize = 0;
        while (i as usize) < self.iterators.len() {
            let iu = i as usize;
            // Retrieve the first element and if it clashes with a previous iterator, advance
            // either the current one or the old one. Repeat until nothing is clashing any more.
            loop {
                // If the iterator is exhausted, drop it off the end
                if !self.iterators[iu].it.next() {
                    self.iterators[iu].it.release();
                    let last = self.iterators.len() - 1;
                    self.iterators.swap(iu, last);
                    self.iterators.pop();
                    i -= 1;
                    break;
                }
                // The iterator is still alive, check for collisions with previous ones
                let hash = self.iterators[iu].it.hash();
                match positioned.get(&hash) {
                    None => {
                        positioned.insert(hash, iu);
                        break;
                    }
                    Some(&other) => {
                        // Iterators collide, one needs to be progressed, use priority to
                        // determine which.
                        //
                        // This whole else-block can be avoided, if we instead do an initial
                        // priority-sort of the iterators. If we do that, then we'll only wind
                        // up here if a lower-priority (higher-priority-number) iterator has
                        // the same value, and then we will always just continue.
                        if self.iterators[other].priority < self.iterators[iu].priority {
                            continue;
                        }
                        // The old one has a lower priority: advance it instead (it takes the
                        // slot of the current one).
                        self.iterators.swap(other, iu);
                        continue;
                    }
                }
            }
            i += 1;
        }
        // Re-sort the entire list
        sort_iterators(&mut self.iterators);
        self.initiated = false;
    }

    fn load_current(&mut self) -> bool {
        if self.account {
            self.cur_account = self.iterators[0].it.account();
        } else {
            self.cur_slot = self.iterators[0].it.slot();
        }
        if let Some(inner_err) = self.iterators[0].it.error() {
            self.fail = Some(inner_err);
            return false;
        }
        true
    }

    /// Go `fastIterator.next`: advances an iterator at position idx, and the ones that follow
    /// it if they clash, returning false when all iterators are exhausted.
    fn next_at(&mut self, idx: usize) -> bool {
        // If this particular iterator got exhausted, remove it and return true (the next one
        // is surely not exhausted yet, otherwise it would have been removed already).
        if !self.iterators[idx].it.next() {
            self.iterators[idx].it.release();
            self.iterators.remove(idx);
            return !self.iterators.is_empty();
        }
        // If there's no one left to cascade into, return
        if idx == self.iterators.len() - 1 {
            return true;
        }
        // We next-ed the iterator at 'idx', now we may have to re-sort that element
        let cur_hash = self.iterators[idx].it.hash();
        let next_hash = self.iterators[idx + 1].it.hash();
        let cur_priority = self.iterators[idx].priority;
        let diff = cur_hash.0.cmp(&next_hash.0);
        if diff == std::cmp::Ordering::Less {
            // It is still in correct place
            return true;
        } else if diff == std::cmp::Ordering::Equal && cur_priority < self.iterators[idx + 1].priority {
            // So still in correct place, but we need to iterate on the next
            self.next_at(idx + 1);
            return true;
        }
        // At this point, the iterator is in the wrong location, but the remaining list is sorted.
        // Find out where to move the item.
        let mut clash: isize = -1;
        let len = self.iterators.len();
        // sort.Search(len, f)
        let (mut lo, mut hi) = (0usize, len);
        while lo < hi {
            let h = (lo + hi) >> 1;
            let pred = {
                if h < idx {
                    false
                } else if h == len - 1 {
                    true
                } else {
                    let nh = self.iterators[h + 1].it.hash();
                    match cur_hash.0.cmp(&nh.0) {
                        std::cmp::Ordering::Less => true,
                        std::cmp::Ordering::Greater => false,
                        std::cmp::Ordering::Equal => {
                            // Elements are equal, but priority decides which one to put first
                            clash = (h + 1) as isize;
                            cur_priority < self.iterators[h + 1].priority
                        }
                    }
                }
            };
            if !pred {
                lo = h + 1;
            } else {
                hi = h;
            }
        }
        let index = lo;
        self.move_item(idx, index);
        if clash != -1 {
            self.next_at(clash as usize);
        }
        true
    }

    /// Go `fastIterator.move`: advances an iterator to another position in the list.
    fn move_item(&mut self, index: usize, newpos: usize) {
        self.iterators[index..=newpos].rotate_left(1);
    }
}

impl SnapIterator for FastIterator {
    /// Go `fastIterator.Next`: steps to the next account or slot, returning false if exhausted.
    fn next(&mut self) -> bool {
        if self.iterators.is_empty() {
            return false;
        }
        if !self.initiated {
            // Don't forward first time -- we had to 'Next' once in order to do the sorting
            self.initiated = true;
            if !self.load_current() {
                return false;
            }
            if self.cur_account.is_some() || self.cur_slot.is_some() {
                return true;
            }
            // Implicit else: we've hit a nil-account or nil-slot, and need to fall through to
            // the loop below to land on something non-nil
        }
        // If an account or a slot is deleted in one of the layers, the key will still be there,
        // but the actual value will be nil. However, the iterator should not export nil-values
        // (but instead simply omit the key), so we need to loop here until we either
        //  - get a non-nil value,
        //  - hit an error,
        //  - or exhaust the iterator
        loop {
            if !self.next_at(0) {
                return false; // exhausted
            }
            if !self.load_current() {
                return false; // error
            }
            if self.cur_account.is_some() || self.cur_slot.is_some() {
                break; // non-nil value found
            }
        }
        true
    }

    fn error(&self) -> Option<Error> {
        self.fail.clone()
    }

    /// Go `fastIterator.Hash`: returns the current key.
    fn hash(&self) -> Hash {
        self.iterators[0].it.hash()
    }

    /// Go `fastIterator.Release`: iterates over all the remaining live layer iterators and
    /// releases each of them individually.
    fn release(&mut self) {
        for it in self.iterators.iter_mut() {
            it.it.release();
        }
        self.iterators.clear();
    }
}

impl AccountIterator for FastIterator {
    fn account(&mut self) -> Option<Vec<u8>> {
        self.cur_account.clone()
    }
}

impl StorageIterator for FastIterator {
    fn slot(&mut self) -> Option<Vec<u8>> {
        self.cur_slot.clone()
    }
}
