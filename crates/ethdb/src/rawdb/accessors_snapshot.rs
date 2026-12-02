//! Port of `core/rawdb/accessors_snapshot.go`: the persisted snapshot markers and the
//! account/storage snapshot entries.

use quorum_common::Hash;

use super::accessors_chain::bytes_to_hash;
use super::crit;
use super::schema::*;
use crate::{DbIterator, Iteratee, KeyValueReader, KeyValueWriter};

/// Go `ReadSnapshotDisabled`: whether the snapshot maintenance is disabled.
pub fn read_snapshot_disabled(db: &dyn KeyValueReader) -> bool {
    db.has(SNAPSHOT_DISABLED_KEY).unwrap_or(false)
}

/// Go `WriteSnapshotDisabled`: stores the snapshot pause flag.
pub fn write_snapshot_disabled(db: &dyn KeyValueWriter) {
    if let Err(e) = db.put(SNAPSHOT_DISABLED_KEY, b"42") {
        crit("Failed to store snapshot disabled flag", &e);
    }
}

/// Go `DeleteSnapshotDisabled`: deletes the flag keeping the snapshot maintenance disabled.
pub fn delete_snapshot_disabled(db: &dyn KeyValueWriter) {
    if let Err(e) = db.delete(SNAPSHOT_DISABLED_KEY) {
        crit("Failed to remove snapshot disabled flag", &e);
    }
}

/// Go `ReadSnapshotRoot`: the root of the block whose state is contained in the persisted
/// snapshot (the zero hash when unset or malformed).
pub fn read_snapshot_root(db: &dyn KeyValueReader) -> Hash {
    let data = db.get(SNAPSHOT_ROOT_KEY).unwrap_or_default();
    if data.len() != 32 {
        return Hash::default();
    }
    bytes_to_hash(&data)
}

/// Go `WriteSnapshotRoot`.
pub fn write_snapshot_root(db: &dyn KeyValueWriter, root: &Hash) {
    if let Err(e) = db.put(SNAPSHOT_ROOT_KEY, root.as_bytes()) {
        crit("Failed to store snapshot root", &e);
    }
}

/// Go `DeleteSnapshotRoot`: since snapshots are not immutable, this can be used during
/// updates, so a crash or failure marks the entire snapshot invalid.
pub fn delete_snapshot_root(db: &dyn KeyValueWriter) {
    if let Err(e) = db.delete(SNAPSHOT_ROOT_KEY) {
        crit("Failed to remove snapshot root", &e);
    }
}

/// Go `ReadAccountSnapshot`: the snapshot entry of an account trie leaf.
pub fn read_account_snapshot(db: &dyn KeyValueReader, hash: &Hash) -> Vec<u8> {
    db.get(&account_snapshot_key(hash)).unwrap_or_default()
}

/// Go `WriteAccountSnapshot`.
pub fn write_account_snapshot(db: &dyn KeyValueWriter, hash: &Hash, entry: &[u8]) {
    if let Err(e) = db.put(&account_snapshot_key(hash), entry) {
        crit("Failed to store account snapshot", &e);
    }
}

/// Go `DeleteAccountSnapshot`.
pub fn delete_account_snapshot(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.delete(&account_snapshot_key(hash)) {
        crit("Failed to delete account snapshot", &e);
    }
}

/// Go `ReadStorageSnapshot`: the snapshot entry of a storage trie leaf.
pub fn read_storage_snapshot(db: &dyn KeyValueReader, account_hash: &Hash, storage_hash: &Hash) -> Vec<u8> {
    db.get(&storage_snapshot_key(account_hash, storage_hash)).unwrap_or_default()
}

/// Go `WriteStorageSnapshot`.
pub fn write_storage_snapshot(db: &dyn KeyValueWriter, account_hash: &Hash, storage_hash: &Hash, entry: &[u8]) {
    if let Err(e) = db.put(&storage_snapshot_key(account_hash, storage_hash), entry) {
        crit("Failed to store storage snapshot", &e);
    }
}

/// Go `DeleteStorageSnapshot`.
pub fn delete_storage_snapshot(db: &dyn KeyValueWriter, account_hash: &Hash, storage_hash: &Hash) {
    if let Err(e) = db.delete(&storage_snapshot_key(account_hash, storage_hash)) {
        crit("Failed to delete storage snapshot", &e);
    }
}

/// Go `IterateStorageSnapshots`: an iterator walking the entire storage space of an account.
pub fn iterate_storage_snapshots(db: &dyn Iteratee, account_hash: &Hash) -> Box<dyn DbIterator> {
    db.new_iterator(&storage_snapshots_key(account_hash), &[])
}

/// Go `ReadSnapshotJournal`: the serialized in-memory diff layers saved at the last shutdown.
pub fn read_snapshot_journal(db: &dyn KeyValueReader) -> Vec<u8> {
    db.get(SNAPSHOT_JOURNAL_KEY).unwrap_or_default()
}

/// Go `WriteSnapshotJournal`.
pub fn write_snapshot_journal(db: &dyn KeyValueWriter, journal: &[u8]) {
    if let Err(e) = db.put(SNAPSHOT_JOURNAL_KEY, journal) {
        crit("Failed to store snapshot journal", &e);
    }
}

/// Go `DeleteSnapshotJournal`.
pub fn delete_snapshot_journal(db: &dyn KeyValueWriter) {
    if let Err(e) = db.delete(SNAPSHOT_JOURNAL_KEY) {
        crit("Failed to remove snapshot journal", &e);
    }
}

/// Go `ReadSnapshotGenerator`: the serialized snapshot generator saved at the last shutdown.
pub fn read_snapshot_generator(db: &dyn KeyValueReader) -> Vec<u8> {
    db.get(SNAPSHOT_GENERATOR_KEY).unwrap_or_default()
}

/// Go `WriteSnapshotGenerator`.
pub fn write_snapshot_generator(db: &dyn KeyValueWriter, generator: &[u8]) {
    if let Err(e) = db.put(SNAPSHOT_GENERATOR_KEY, generator) {
        crit("Failed to store snapshot generator", &e);
    }
}

/// Go `DeleteSnapshotGenerator`.
pub fn delete_snapshot_generator(db: &dyn KeyValueWriter) {
    if let Err(e) = db.delete(SNAPSHOT_GENERATOR_KEY) {
        crit("Failed to remove snapshot generator", &e);
    }
}

/// Go `ReadSnapshotRecoveryNumber`: the block number of the last persisted snapshot layer.
pub fn read_snapshot_recovery_number(db: &dyn KeyValueReader) -> Option<u64> {
    let data = db.get(SNAPSHOT_RECOVERY_KEY).unwrap_or_default();
    if data.len() != 8 {
        return None;
    }
    Some(u64::from_be_bytes(data.try_into().unwrap()))
}

/// Go `WriteSnapshotRecoveryNumber`.
pub fn write_snapshot_recovery_number(db: &dyn KeyValueWriter, number: u64) {
    if let Err(e) = db.put(SNAPSHOT_RECOVERY_KEY, &number.to_be_bytes()) {
        crit("Failed to store snapshot recovery number", &e);
    }
}

/// Go `DeleteSnapshotRecoveryNumber`.
pub fn delete_snapshot_recovery_number(db: &dyn KeyValueWriter) {
    if let Err(e) = db.delete(SNAPSHOT_RECOVERY_KEY) {
        crit("Failed to remove snapshot recovery number", &e);
    }
}

/// Go `ReadSnapshotSyncStatus`: the serialized sync status saved at shutdown. Like Go this
/// logs an error when the key is missing.
pub fn read_snapshot_sync_status(db: &dyn KeyValueReader) -> Vec<u8> {
    match db.get(SNAPSHOT_SYNC_STATUS_KEY) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("ERROR Error reading snapshot sync status err={e}");
            Vec::new()
        }
    }
}

/// Go `WriteSnapshotSyncStatus`.
pub fn write_snapshot_sync_status(db: &dyn KeyValueWriter, status: &[u8]) {
    if let Err(e) = db.put(SNAPSHOT_SYNC_STATUS_KEY, status) {
        crit("Failed to store snapshot sync status", &e);
    }
}

/// Go `DeleteSnapshotSyncStatus`.
pub fn delete_snapshot_sync_status(db: &dyn KeyValueWriter) {
    if let Err(e) = db.delete(SNAPSHOT_SYNC_STATUS_KEY) {
        crit("Failed to remove snapshot sync status", &e);
    }
}
