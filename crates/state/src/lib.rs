//! Port of GoQuorum's `core/state`: the caching layer atop the state trie.
//!
//! Hook points for the (separately ported) snapshot layer are marked `SNAPSHOT HOOK`; in this
//! crate the snapshot tree is always absent (Go's `snaps == nil` path).

/// Footprint: the hot state maps use a fast (randomly seeded) hasher instead of SipHash.
pub(crate) type FastMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::RandomState>;
pub(crate) type FastSet<K> = std::collections::HashSet<K, foldhash::fast::RandomState>;

mod access_list;
mod account;
mod database;
mod dump;
mod extra_data;
mod iterator;
mod journal;
mod state_object;
mod statedb;
mod sync;
mod vm_impl;

pub use access_list::AccessList as StateAccessList;
pub use account::Account;
pub use database::{CodeCache, StateDatabase, CODE_CACHE_SIZE, CODE_SIZE_CACHE_SIZE};
pub use dump::{go_html_escape, go_json_indent, go_json_indent_with, go_json_line, Dump, DumpAccount, DumpCollector, IteratorDump, IterativeDump};
pub use extra_data::{AccountExtraData, PrivacyMetadata, new_state_privacy_metadata};
pub use iterator::NodeIterator;
pub use statedb::{StateDb, EMPTY_ROOT};
pub use sync::new_state_sync;

#[cfg(test)]
mod tests;
