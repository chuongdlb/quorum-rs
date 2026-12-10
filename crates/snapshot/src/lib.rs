//! Port of `core/state/snapshot` and `core/state/pruner`: the flat state snapshot (a persistent
//! disk layer plus in-memory diff layers) and the state pruner built on top of it.
//!
//! The on-disk formats (snapshot key schema in the key-value store, the generator marker, the
//! diff layer journal and the pruner's state bloom file) are the Go ones, see the tests with
//! Go oracle programs.
//!
//! # Use from `quorum-state`
//!
//! The state database holds an `Option<Arc<Tree>>` and, per state object lookup, the
//! `Arc<dyn Snapshot>` of its root:
//!
//! - `Tree::snapshot(root)` -> `Option<Arc<dyn Snapshot>>` at `StateDB::New`/`Reset`;
//! - `Snapshot::account(hash)` / `account_rlp(hash)` / `storage(account, slot)` for the
//!   reads (errors: `Error::SnapshotStale`, `Error::NotCoveredYet`, others);
//! - `Tree::update(root, parent_root, destructs, accounts, storage)` followed by
//!   `Tree::cap(root, 128)` in `StateDB::Commit`;
//! - `Tree::journal(root)` on shutdown, `Tree::disable()` / `Tree::rebuild(root)` for
//!   syncing and recovery.
//!
//! `slim_account_rlp` is the encoding of the accounts handed to `update`.

mod account;
mod bloom;
mod conversion;
mod difflayer;
mod disklayer;
mod error;
mod generate;
mod iterator;
mod iterator_binary;
mod iterator_fast;
mod journal;
mod kv;
pub mod metrics;
pub mod pruner;
mod snapshot;
mod wipe;

pub use account::{full_account, full_account_rlp, slim_account, slim_account_rlp, Account};
pub use bloom::Filter as BloomFilter;
pub use conversion::{generate_account_trie_root, generate_storage_trie_root, generate_trie, GenerateStats};
pub use difflayer::{DiffLayer, AGGREGATOR_MEMORY_LIMIT};
pub use disklayer::{DiskLayer, Pending};
pub use error::{Error, Result};
pub use generate::GeneratorStats;
pub use iterator::{AccountIterator, SnapIterator, StorageIterator};
pub use kv::KvAdapter;
pub use snapshot::{Accounts, Destructs, Snapshot, StorageMap, Tree};

#[cfg(test)]
mod tests;
