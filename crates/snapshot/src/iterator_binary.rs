//! Port of `core/state/snapshot/iterator_binary.go`: a recursive binary merge iterator over a
//! stack of diff layers (the slow, simple reference of the fast iterator).

// Go only uses the binary iterators in tests and benchmarks (they are the simple reference
// the fast iterator is checked against); they are compiled here but unused outside the tests.
#![allow(dead_code)]

use std::sync::Arc;

use quorum_common::Hash;

use crate::difflayer::DiffLayer;
use crate::error::Error;
use crate::iterator::{AccountIterator, SnapIterator, StorageIterator};
use crate::snapshot::Layer;

/// The iterator a binary iterator merges: the account or the storage kind.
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
    fn release(&mut self) {
        match self {
            Sub::Account(i) => i.release(),
            Sub::Storage(i) => i.release(),
        }
    }
}

/// Go `binaryIterator`: a simplistic iterator to step over the accounts or storage slots in a
/// snapshot, which may or may not be composed of multiple layers. Performance wise this
/// iterator is slow, it's meant for cross validating the fast one.
pub(crate) struct BinaryIterator {
    a: Sub,
    b: Option<Sub>,
    a_done: bool,
    b_done: bool,
    account_iterator: bool,
    k: Hash,
    account: Hash,
    /// The layer `a` iterates (to retrieve the resolved values from)
    layer: Arc<DiffLayer>,
    fail: Option<Error>,
}

impl DiffLayer {
    /// Go `initBinaryAccountIterator`: creates a simplistic account iterator to step over all
    /// the accounts in a slow, but easily verifiable way. Note this function is used for
    /// initialization, use `new_binary_account_iterator` as the API.
    fn init_binary_account_iterator(self: &Arc<Self>) -> BinaryIterator {
        let parent = self.parent();
        let b = match &parent {
            Layer::Diff(p) => Sub::Account(Box::new(p.init_binary_account_iterator())),
            Layer::Disk(d) => Sub::Account(d.account_iterator(&Hash::ZERO)),
        };
        let mut l = BinaryIterator {
            a: Sub::Account(self.account_iterator(&Hash::ZERO)),
            b: Some(b),
            a_done: false,
            b_done: false,
            account_iterator: true,
            k: Hash::ZERO,
            account: Hash::ZERO,
            layer: self.clone(),
            fail: None,
        };
        l.a_done = !l.a.next();
        l.b_done = !l.b.as_mut().unwrap().next();
        l
    }

    /// Go `initBinaryStorageIterator`: creates a simplistic storage iterator to step over all
    /// the storage slots in a slow, but easily verifiable way. Note this function is used for
    /// initialization, use `new_binary_storage_iterator` as the API.
    fn init_binary_storage_iterator(self: &Arc<Self>, account: &Hash) -> BinaryIterator {
        let (a, destructed) = self.storage_iterator(account, &Hash::ZERO);
        let mut l = BinaryIterator {
            a: Sub::Storage(a),
            b: None,
            a_done: false,
            b_done: false,
            account_iterator: false,
            k: Hash::ZERO,
            account: *account,
            layer: self.clone(),
            fail: None,
        };
        if destructed {
            l.a_done = !l.a.next();
            l.b_done = true;
            return l;
        }
        let parent = self.parent();
        let b = match &parent {
            Layer::Diff(p) => Sub::Storage(Box::new(p.init_binary_storage_iterator(account))),
            Layer::Disk(d) => Sub::Storage(d.storage_iterator(account, &Hash::ZERO).0),
        };
        l.b = Some(b);
        l.a_done = !l.a.next();
        l.b_done = !l.b.as_mut().unwrap().next();
        l
    }

    /// Go `newBinaryAccountIterator`: creates a simplistic iterator to step over all the
    /// accounts in a slow, but easily verifiable way.
    pub(crate) fn new_binary_account_iterator(self: &Arc<Self>) -> Box<dyn AccountIterator> {
        Box::new(self.init_binary_account_iterator())
    }

    /// Go `newBinaryStorageIterator`: creates a simplistic iterator to step over all the
    /// storage slots in a slow, but easily verifiable way.
    pub(crate) fn new_binary_storage_iterator(self: &Arc<Self>, account: &Hash) -> Box<dyn StorageIterator> {
        Box::new(self.init_binary_storage_iterator(account))
    }
}

impl Sub {
    fn as_b(opt: &mut Option<Sub>) -> &mut Sub {
        opt.as_mut().expect("binary iterator without a second iterator")
    }
}

impl SnapIterator for BinaryIterator {
    /// Go `binaryIterator.Next`: advances the iterator by one, returning false if the iterator
    /// is exhausted.
    fn next(&mut self) -> bool {
        if self.a_done && self.b_done {
            return false;
        }
        loop {
            // first:
            if self.a_done {
                self.k = Sub::as_b(&mut self.b).hash();
                self.b_done = !Sub::as_b(&mut self.b).next();
                return true;
            }
            if self.b_done {
                self.k = self.a.hash();
                self.a_done = !self.a.next();
                return true;
            }
            let (next_a, next_b) = (self.a.hash(), Sub::as_b(&mut self.b).hash());
            match next_a.0.cmp(&next_b.0) {
                std::cmp::Ordering::Less => {
                    self.a_done = !self.a.next();
                    self.k = next_a;
                    return true;
                }
                std::cmp::Ordering::Equal => {
                    self.a_done = !self.a.next();
                    continue; // goto first
                }
                std::cmp::Ordering::Greater => {
                    self.b_done = !Sub::as_b(&mut self.b).next();
                    self.k = next_b;
                    return true;
                }
            }
        }
    }

    /// Go `binaryIterator.Error`: returns any failure that occurred during iteration, which
    /// might have caused a premature iteration exit (e.g. snapshot stack becoming stale).
    fn error(&self) -> Option<Error> {
        self.fail.clone()
    }

    /// Go `binaryIterator.Hash`: returns the hash of the account the iterator is currently at.
    fn hash(&self) -> Hash {
        self.k
    }

    /// Go `binaryIterator.Release`: terminates the iterator and releases all the resources.
    fn release(&mut self) {
        self.a.release();
        if let Some(b) = &mut self.b {
            b.release();
        }
    }
}

impl AccountIterator for BinaryIterator {
    /// Go `binaryIterator.Account`: returns the account data for the account the iterator is
    /// currently at.
    fn account(&mut self) -> Option<Vec<u8>> {
        if !self.account_iterator {
            return None;
        }
        match self.layer.account_rlp(&self.k) {
            Ok(blob) => Some(blob).filter(|b| !b.is_empty()),
            Err(e) => {
                self.fail = Some(e);
                None
            }
        }
    }
}

impl StorageIterator for BinaryIterator {
    /// Go `binaryIterator.Slot`: returns the storage slot the iterator is currently at.
    fn slot(&mut self) -> Option<Vec<u8>> {
        if self.account_iterator {
            return None;
        }
        match self.layer.storage(&self.account, &self.k) {
            Ok(blob) => Some(blob).filter(|b| !b.is_empty()),
            Err(e) => {
                self.fail = Some(e);
                None
            }
        }
    }
}
