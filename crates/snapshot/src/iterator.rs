//! Port of `core/state/snapshot/iterator.go`: the account and storage iterators of a single
//! layer (diff and disk).

use std::sync::Arc;

use quorum_common::bytes::trim_right_zeroes;
use quorum_common::Hash;
use quorum_ethdb::rawdb;
use quorum_ethdb::DbIterator;

use crate::difflayer::DiffLayer;
use crate::disklayer::DiskLayer;
use crate::error::Error;
use crate::snapshot::Layer;

/// Go `Iterator`: an iterator to step over all the accounts or the specific storage in a
/// snapshot which may or may not be composed of multiple layers.
pub trait SnapIterator: Send {
    /// Go `Next`: steps to the next account or storage slot, returning false if exhausted.
    fn next(&mut self) -> bool;

    /// Go `Error`: returns any failure that occurred during iteration, which might have caused
    /// a premature iteration exit (e.g. snapshot stack becoming stale).
    fn error(&self) -> Option<Error>;

    /// Go `Hash`: returns the hash of the account or storage slot the iterator is currently at.
    fn hash(&self) -> Hash;

    /// Go `Release`: frees up the underlying resources.
    fn release(&mut self);
}

/// Go `AccountIterator`: an iterator for an account trie.
pub trait AccountIterator: SnapIterator {
    /// Go `Account`: returns the RLP encoded slim account the iterator is currently at, `None`
    /// if the iterated snapshot layer is deleting it (diff layers only).
    fn account(&mut self) -> Option<Vec<u8>>;
}

/// Go `StorageIterator`: an iterator for the storage trie of an account.
pub trait StorageIterator: SnapIterator {
    /// Go `Slot`: returns the storage slot the iterator is currently at, `None` if the
    /// iterated snapshot layer is deleting it (diff layers only).
    fn slot(&mut self) -> Option<Vec<u8>>;
}

/// Go `sort.Search` for a sorted hash list: the index of the first hash `>= seek`.
fn seek_index(hashes: &[Hash], seek: &Hash) -> usize {
    hashes.partition_point(|h| h.0[..] < seek.0[..])
}

/// Go `diffAccountIterator`: an account iterator that steps over the accounts (both live and
/// deleted) contained within a single diff layer. Higher order iterators will use the deleted
/// accounts to skip deeper iterators.
pub(crate) struct DiffAccountIterator {
    /// Current hash
    cur_hash: Hash,
    /// Live layer to retrieve values from
    layer: Arc<DiffLayer>,
    /// Keys left in the layer to iterate
    keys: Arc<Vec<Hash>>,
    pos: usize,
    /// Any failures encountered (stale)
    fail: Option<Error>,
}

impl DiffLayer {
    /// Go `diffLayer.AccountIterator`: creates an account iterator over a single diff layer.
    pub(crate) fn account_iterator(self: &Arc<Self>, seek: &Hash) -> Box<dyn AccountIterator> {
        // Seek out the requested starting account
        let hashes = self.account_list();
        let index = seek_index(&hashes, seek);
        // Assemble and returned the already seeked iterator
        Box::new(DiffAccountIterator {
            cur_hash: Hash::ZERO,
            layer: self.clone(),
            keys: hashes,
            pos: index,
            fail: None,
        })
    }
}

impl SnapIterator for DiffAccountIterator {
    fn next(&mut self) -> bool {
        // If the iterator was already stale, consider it a programmer error. Although we could
        // just return false here, triggering this path would probably mean somebody forgot to
        // check for Error, so lets blow up instead of undefined behavior that will be hard to
        // debug.
        if let Some(e) = &self.fail {
            panic!("called Next of failed iterator: {e}");
        }
        // Stop iterating if all keys were exhausted
        if self.pos >= self.keys.len() {
            return false;
        }
        if self.layer.stale() {
            self.fail = Some(Error::SnapshotStale);
            self.pos = self.keys.len();
            return false;
        }
        // Iterator seems to be still alive, retrieve and cache the live hash
        self.cur_hash = self.keys[self.pos];
        // key cached, shift the iterator and notify the user of success
        self.pos += 1;
        true
    }

    fn error(&self) -> Option<Error> {
        self.fail.clone()
    }

    fn hash(&self) -> Hash {
        self.cur_hash
    }

    fn release(&mut self) {}
}

impl AccountIterator for DiffAccountIterator {
    fn account(&mut self) -> Option<Vec<u8>> {
        let blob = {
            let g = self.layer.inner.read().unwrap();
            match g.account_data.get(&self.cur_hash) {
                Some(b) => b.clone(),
                None => {
                    if g.destruct_set.contains(&self.cur_hash) {
                        return None;
                    }
                    if self.layer.stale() {
                        // The layer was flattened into (and its data moved away) meanwhile
                        drop(g);
                        self.fail = Some(Error::SnapshotStale);
                        self.pos = self.keys.len();
                        return None;
                    }
                    panic!("iterator referenced non-existent account: {:x?}", self.cur_hash.0);
                }
            }
        };
        // Account was found, but the layer might have gone stale since
        if self.layer.stale() {
            self.fail = Some(Error::SnapshotStale);
            self.pos = self.keys.len();
        }
        // Account was found: nil-ness is lost, an empty blob means deleted (as in the journal)
        if blob.is_empty() {
            None
        } else {
            Some(blob)
        }
    }
}

/// Go `diskAccountIterator`: an account iterator that steps over the accounts contained within
/// the disk layer.
pub(crate) struct DiskAccountIterator {
    it: Option<Box<dyn DbIterator>>,
}

impl DiskLayer {
    /// Go `diskLayer.AccountIterator`: creates an account iterator over a disk layer.
    pub(crate) fn account_iterator(self: &Arc<Self>, seek: &Hash) -> Box<dyn AccountIterator> {
        // TODO: Fix seek
        let pos = trim_right_zeroes(&seek.0);
        Box::new(DiskAccountIterator { it: Some(self.diskdb.new_iterator(rawdb::SNAPSHOT_ACCOUNT_PREFIX, pos)) })
    }
}

impl SnapIterator for DiskAccountIterator {
    fn next(&mut self) -> bool {
        // If the iterator was already exhausted, don't bother
        let Some(it) = self.it.as_mut() else { return false };
        // Try to advance the iterator and release it if we reached the end
        loop {
            if !it.next() {
                it.release();
                self.it = None;
                return false;
            }
            if it.key().len() == rawdb::SNAPSHOT_ACCOUNT_PREFIX.len() + 32 {
                break;
            }
        }
        true
    }

    fn error(&self) -> Option<Error> {
        match &self.it {
            None => None, // Iterator is exhausted and released
            Some(it) => it.error().err().map(Error::from),
        }
    }

    fn hash(&self) -> Hash {
        Hash::from_slice(self.it.as_ref().expect("exhausted iterator").key()) // The prefix will be truncated
    }

    fn release(&mut self) {
        if let Some(mut it) = self.it.take() {
            it.release();
        }
    }
}

impl AccountIterator for DiskAccountIterator {
    fn account(&mut self) -> Option<Vec<u8>> {
        Some(self.it.as_ref().expect("exhausted iterator").value().to_vec())
    }
}

/// Go `diffStorageIterator`: a storage iterator that steps over the specific storage (both
/// live and deleted) contained within a single diff layer. Higher order iterators will use the
/// deleted slot to skip deeper iterators.
///
/// This iterator could be created from the diff layer as well as the disk layer. Similar to
/// account iterator, the disk layer iterator is not wrapped with a diff layer, so it also needs
/// to be used as the base layer in the fast iterator.
pub(crate) struct DiffStorageIterator {
    cur_hash: Hash,
    account: Hash,
    layer: Arc<DiffLayer>,
    keys: Arc<Vec<Hash>>,
    pos: usize,
    fail: Option<Error>,
}

impl DiffLayer {
    /// Go `diffLayer.StorageIterator`: creates a storage iterator over a single diff layer.
    /// Except the storage iterator is returned, there is an additional flag "destructed"
    /// returned. If it's true then it means the whole storage is destructed in this layer. In
    /// this case the storage iterator can be used to iterate the storages in the same layer
    /// but it should not be used for the base layer. If the flag is false, then it's the
    /// storage in the layer or its parent layer.
    pub(crate) fn storage_iterator(self: &Arc<Self>, account: &Hash, seek: &Hash) -> (Box<dyn StorageIterator>, bool) {
        // Create the storage for this account even it's marked as destructed. The iterator is
        // for the new one which just has the same address as the deleted one.
        let (hashes, destructed) = self.storage_list(account);
        let hashes = hashes.unwrap_or_default();
        let index = seek_index(&hashes, seek);
        // Assemble and returned the already seeked iterator
        (
            Box::new(DiffStorageIterator {
                cur_hash: Hash::ZERO,
                account: *account,
                layer: self.clone(),
                keys: hashes,
                pos: index,
                fail: None,
            }),
            destructed,
        )
    }
}

impl SnapIterator for DiffStorageIterator {
    fn next(&mut self) -> bool {
        // If the iterator was already stale, consider it a programmer error. Although we could
        // just return false here, triggering this path would probably mean somebody forgot to
        // check for Error, so lets blow up instead of undefined behavior that will be hard to
        // debug.
        if let Some(e) = &self.fail {
            panic!("called Next of failed iterator: {e}");
        }
        // Stop iterating if all keys were exhausted
        if self.pos >= self.keys.len() {
            return false;
        }
        if self.layer.stale() {
            self.fail = Some(Error::SnapshotStale);
            self.pos = self.keys.len();
            return false;
        }
        // Iterator seems to be still alive, retrieve and cache the live hash
        self.cur_hash = self.keys[self.pos];
        // key cached, shift the iterator and notify the user of success
        self.pos += 1;
        true
    }

    fn error(&self) -> Option<Error> {
        self.fail.clone()
    }

    fn hash(&self) -> Hash {
        self.cur_hash
    }

    fn release(&mut self) {}
}

impl StorageIterator for DiffStorageIterator {
    fn slot(&mut self) -> Option<Vec<u8>> {
        let blob = {
            let g = self.layer.inner.read().unwrap();
            let found = g.storage_data.get(&self.account).and_then(|s| s.get(&self.cur_hash)).cloned();
            match found {
                Some(b) => b,
                None => {
                    if self.layer.stale() {
                        drop(g);
                        self.fail = Some(Error::SnapshotStale);
                        self.pos = self.keys.len();
                        return None;
                    }
                    panic!(
                        "iterator referenced non-existent storage slot: account {:x?} slot {:x?}",
                        self.account.0, self.cur_hash.0
                    );
                }
            }
        };
        if self.layer.stale() {
            self.fail = Some(Error::SnapshotStale);
            self.pos = self.keys.len();
        }
        if blob.is_empty() {
            None
        } else {
            Some(blob)
        }
    }
}

/// Go `diskStorageIterator`: a storage iterator that steps over the specific storage
/// (both live and deleted) contained within the disk layer.
pub(crate) struct DiskStorageIterator {
    it: Option<Box<dyn DbIterator>>,
}

impl DiskLayer {
    /// Go `diskLayer.StorageIterator`: creates a storage iterator over a disk layer. If the
    /// whole storage is destructed, then all entries in the disk layer are deleted already.
    /// So the "destructed" flag returned here is always false.
    pub(crate) fn storage_iterator(self: &Arc<Self>, account: &Hash, seek: &Hash) -> (Box<dyn StorageIterator>, bool) {
        let pos = trim_right_zeroes(&seek.0);
        let mut prefix = rawdb::SNAPSHOT_STORAGE_PREFIX.to_vec();
        prefix.extend_from_slice(&account.0);
        (Box::new(DiskStorageIterator { it: Some(self.diskdb.new_iterator(&prefix, pos)) }), false)
    }
}

impl SnapIterator for DiskStorageIterator {
    fn next(&mut self) -> bool {
        // If the iterator was already exhausted, don't bother
        let Some(it) = self.it.as_mut() else { return false };
        // Try to advance the iterator and release it if we reached the end
        loop {
            if !it.next() {
                it.release();
                self.it = None;
                return false;
            }
            if it.key().len() == rawdb::SNAPSHOT_STORAGE_PREFIX.len() + 32 + 32 {
                break;
            }
        }
        true
    }

    fn error(&self) -> Option<Error> {
        match &self.it {
            None => None, // Iterator is exhausted and released
            Some(it) => it.error().err().map(Error::from),
        }
    }

    fn hash(&self) -> Hash {
        Hash::from_slice(self.it.as_ref().expect("exhausted iterator").key()) // The prefix will be truncated
    }

    fn release(&mut self) {
        if let Some(mut it) = self.it.take() {
            it.release();
        }
    }
}

impl StorageIterator for DiskStorageIterator {
    fn slot(&mut self) -> Option<Vec<u8>> {
        Some(self.it.as_ref().expect("exhausted iterator").value().to_vec())
    }
}

impl Layer {
    /// Go `snapshot.AccountIterator`.
    pub(crate) fn account_iterator(&self, seek: &Hash) -> Box<dyn AccountIterator> {
        match self {
            Layer::Disk(d) => d.account_iterator(seek),
            Layer::Diff(d) => d.account_iterator(seek),
        }
    }

    /// Go `snapshot.StorageIterator`.
    pub(crate) fn storage_iterator(&self, account: &Hash, seek: &Hash) -> (Box<dyn StorageIterator>, bool) {
        match self {
            Layer::Disk(d) => d.storage_iterator(account, seek),
            Layer::Diff(d) => d.storage_iterator(account, seek),
        }
    }
}
