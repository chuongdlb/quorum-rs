//! Port of `core/state/snapshot/wipe.go`: wiping the snapshot data out of the database.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use quorum_common::format::PrettyDuration;
use quorum_ethdb::rawdb;
use quorum_ethdb::KeyValueStore;

use crate::disklayer::Pending;
use crate::error::{Error, Result};
use crate::metrics::{self as m, Meter};

pub(crate) fn pretty(d: Duration) -> PrettyDuration {
    PrettyDuration(quorum_common::duration::Duration(d.as_nanos().min(i64::MAX as u128) as i64))
}

/// Go `wipeSnapshot`: starts a goroutine to wipe out all snapshot database entries, returning
/// a channel that is closed when it finishes. If `full` is set the snapshot root marker is
/// removed first (to signal that the snapshot is invalid).
#[allow(dead_code)]
pub(crate) fn wipe_snapshot(db: Arc<dyn KeyValueStore>, full: bool) -> Arc<Pending> {
    // Wipe the snapshot root marker synchronously
    if full {
        rawdb::delete_snapshot_root(&*db);
    }
    // Wipe everything else asynchronously
    let wiper = Pending::new();
    let w = wiper.clone();
    thread::spawn(move || {
        if let Err(e) = wipe_content(&*db) {
            log::error!("Failed to wipe state snapshot err={e}"); // Database close will trigger this
            return;
        }
        w.close();
    });
    wiper
}

/// Go `wipeContent`: iterates over the entire key-value database and deletes all the data
/// associated with the snapshot (accounts, storage), compacting the removed ranges afterwards.
pub(crate) fn wipe_content(db: &dyn KeyValueStore) -> Result<()> {
    wipe_key_range(
        db,
        "accounts",
        rawdb::SNAPSHOT_ACCOUNT_PREFIX,
        None,
        None,
        rawdb::SNAPSHOT_ACCOUNT_PREFIX.len() + 32,
        Some(&m::WIPED_ACCOUNT),
        true,
    )?;
    wipe_key_range(
        db,
        "storage",
        rawdb::SNAPSHOT_STORAGE_PREFIX,
        None,
        None,
        rawdb::SNAPSHOT_STORAGE_PREFIX.len() + 2 * 32,
        Some(&m::WIPED_STORAGE),
        true,
    )?;
    // Compact the snapshot section of the database to get rid of unused space
    let start = Instant::now();

    log::info!("Compacting snapshot account area ");
    let mut end = rawdb::SNAPSHOT_ACCOUNT_PREFIX.to_vec();
    *end.last_mut().unwrap() += 1;
    db.compact(rawdb::SNAPSHOT_ACCOUNT_PREFIX, &end)?;

    log::info!("Compacting snapshot storage area ");
    let mut end = rawdb::SNAPSHOT_STORAGE_PREFIX.to_vec();
    *end.last_mut().unwrap() += 1;
    db.compact(rawdb::SNAPSHOT_STORAGE_PREFIX, &end)?;

    log::info!("Compacted snapshot area in database elapsed={}", pretty(start.elapsed()));
    Ok(())
}

/// Go `wipeKeyRange`: deletes a range of keys from the database starting with prefix and having
/// a specific total key length. The start and limit is optional for specifying a particular
/// key range for deletion.
///
/// Origin is included for wiping and limit is excluded if they are specified.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wipe_key_range(
    db: &dyn KeyValueStore,
    kind: &str,
    prefix: &[u8],
    origin: Option<&[u8]>,
    limit: Option<&[u8]>,
    keylen: usize,
    meter: Option<&Meter>,
    report: bool,
) -> Result<()> {
    // Batch deletions together to avoid holding an iterator for too long
    let batch = db.new_batch();
    let mut items: usize = 0;

    // Iterate over the key-range and delete all of them
    let (start, mut logged) = (Instant::now(), Instant::now());

    let mut it = db.new_iterator(prefix, origin.unwrap_or(&[]));
    let stop: Option<Vec<u8>> = limit.map(|l| [prefix, l].concat());
    while it.next() {
        // Skip any keys with the correct prefix but wrong length (trie nodes)
        let key = it.key().to_vec();
        if !key.starts_with(prefix) {
            break;
        }
        if key.len() != keylen {
            continue;
        }
        if let Some(stop) = &stop {
            if key[..] >= stop[..] {
                break;
            }
        }
        // Delete the key and periodically recreate the batch and iterator
        let _ = batch.delete(&key);
        items += 1;

        if items % 10000 == 0 {
            // Batch too large (or iterator too long lived, flush and recreate model)
            it.release();
            batch.write()?;
            batch.reset();

            let seek_pos = key[prefix.len()..].to_vec();
            it = db.new_iterator(prefix, &seek_pos);

            if logged.elapsed() > Duration::from_secs(8) && report {
                log::info!("Deleting state snapshot leftovers kind={kind} wiped={items} elapsed={}", pretty(start.elapsed()));
                logged = Instant::now();
            }
        }
    }
    it.release();
    batch.write().map_err(Error::from)?;
    if let Some(meter) = meter {
        meter.mark(items as i64);
    }
    if report {
        log::info!("Deleted state snapshot leftovers kind={kind} wiped={items} elapsed={}", pretty(start.elapsed()));
    }
    Ok(())
}
