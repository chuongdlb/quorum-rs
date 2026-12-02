//! Port of `core/rawdb/freezer.go`: the chain freezer, an append-only database storing
//! immutable chain data into flat files (see [`FreezerTable`] for the on-disk layout), and
//! the background migration loop that moves old blocks out of the key-value store.

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use quorum_common::Hash;

use super::accessors_chain::*;
use super::crit;
use super::freezer_table::{FreezerMetrics, FreezerTable, ERR_NOT_SUPPORTED};
use super::schema::*;
use crate::error::{Error, Result};
use crate::{AncientReader, AncientWriter, Closer, KeyValueStore};

pub const ERR_READ_ONLY: &str = "read only";
pub const ERR_UNKNOWN_TABLE: &str = "unknown table";
pub const ERR_OUT_ORDER_INSERTION: &str = "the append operation is out-order";
pub const ERR_SYMLINK_DATADIR: &str = "symbolic link datadir is not supported";

/// Frequency to check the key-value database for chain progression that might permit new
/// blocks to be frozen into immutable storage.
pub const FREEZER_RECHECK_INTERVAL: Duration = Duration::from_secs(60);

/// Maximum number of blocks to freeze in one batch before doing an fsync and deleting it
/// from the key-value store.
pub const FREEZER_BATCH_LIMIT: u64 = 30000;

/// File-system lock preventing double opens (Go `fileutil.Flock`).
struct FileLock {
    file: File,
}

impl FileLock {
    fn acquire(path: &Path) -> Result<FileLock> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            return Err(match e.raw_os_error() {
                // Go prints the bare syscall.Errno text
                Some(libc::EWOULDBLOCK) => Error::Other("resource temporarily unavailable".into()),
                _ => Error::Io(e),
            });
        }
        Ok(FileLock { file })
    }

    fn release(self) -> Result<()> {
        let rc = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN | libc::LOCK_NB) };
        if rc != 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Ctl {
    quit: bool,
    trigger: Option<Sender<()>>,
}

/// Go `freezer`.
pub struct Freezer {
    /// Number of blocks already frozen.
    frozen: AtomicU64,
    /// Number of recent blocks not to freeze (`params.FullImmutabilityThreshold` apart
    /// from tests).
    threshold: AtomicU64,
    readonly: bool,
    /// Data tables for storing everything.
    tables: HashMap<String, FreezerTable>,
    instance_lock: Mutex<Option<FileLock>>,
    ctl: Mutex<Ctl>,
    ctl_cond: Condvar,
    closed: AtomicBool,
}

const TABLE_NAMES: [&str; 5] = [
    FREEZER_HEADER_TABLE,
    FREEZER_HASH_TABLE,
    FREEZER_BODIES_TABLE,
    FREEZER_RECEIPT_TABLE,
    FREEZER_DIFFICULTY_TABLE,
];

impl Freezer {
    /// Go `newFreezer`: creates a chain freezer that moves ancient chain data into
    /// append-only flat file containers. `namespace` names the metrics (`<namespace>ancient/read|write|size`).
    pub fn new(datadir: impl AsRef<Path>, namespace: &str, readonly: bool) -> Result<Freezer> {
        let datadir = datadir.as_ref();
        let metrics = Arc::new(FreezerMetrics::registered(namespace));
        // Ensure the datadir is not a symbolic link if it exists.
        if let Ok(info) = std::fs::symlink_metadata(datadir) {
            if info.file_type().is_symlink() {
                eprintln!("WARN  Symbolic link ancient database is not supported path={}", datadir.display());
                return Err(Error::Static(ERR_SYMLINK_DATADIR));
            }
        }
        // Leveldb uses LOCK as the filelock filename. To prevent the name collision, we
        // use FLOCK as the lock name.
        let lock = FileLock::acquire(&datadir.join("FLOCK"))?;
        // Open all the supported data tables
        let mut tables = HashMap::new();
        for name in TABLE_NAMES {
            let disable_snappy = freezer_no_snappy(name).unwrap();
            match FreezerTable::new_table(datadir, name, metrics.clone(), disable_snappy) {
                Ok(t) => {
                    tables.insert(name.to_string(), t);
                }
                Err(e) => {
                    for t in tables.values() {
                        let _ = t.close();
                    }
                    let _ = lock.release();
                    return Err(e);
                }
            }
        }
        let freezer = Freezer {
            frozen: AtomicU64::new(0),
            threshold: AtomicU64::new(quorum_params::FULL_IMMUTABILITY_THRESHOLD),
            readonly,
            tables,
            instance_lock: Mutex::new(Some(lock)),
            ctl: Mutex::new(Ctl::default()),
            ctl_cond: Condvar::new(),
            closed: AtomicBool::new(false),
        };
        if let Err(e) = freezer.repair() {
            for t in freezer.tables.values() {
                let _ = t.close();
            }
            if let Some(l) = freezer.instance_lock.lock().unwrap().take() {
                let _ = l.release();
            }
            return Err(e);
        }
        Ok(freezer)
    }

    pub fn is_readonly(&self) -> bool {
        self.readonly
    }

    /// The freezing threshold (number of recent blocks never frozen).
    pub fn threshold(&self) -> u64 {
        self.threshold.load(Ordering::SeqCst)
    }

    /// Overrides the freezing threshold (Go tests store it atomically).
    pub fn set_threshold(&self, threshold: u64) {
        self.threshold.store(threshold, Ordering::SeqCst);
    }

    fn table(&self, kind: &str) -> Option<&FreezerTable> {
        self.tables.get(kind)
    }

    /// Truncates all data tables to the same length.
    fn repair(&self) -> Result<()> {
        let min = self.tables.values().map(|t| t.items()).min().unwrap_or(u64::MAX);
        for t in self.tables.values() {
            t.truncate(min)?;
        }
        self.frozen.store(min, Ordering::SeqCst);
        Ok(())
    }

    /// Go `SyncRetry` (Quorum): sync with up to five retries and doubling delay.
    pub fn sync_retry(&self, retry: u8, delay: Duration) -> Result<()> {
        let mut retry = retry;
        let mut delay = delay;
        loop {
            let mut errs = Vec::new();
            for t in self.tables.values() {
                if let Err(e) = t.sync() {
                    errs.push(e.to_string());
                }
            }
            if errs.is_empty() {
                return Ok(());
            }
            if retry < 5 {
                eprintln!("INFO  sync retry={retry} errors=[{}]", errs.join(" "));
                std::thread::sleep(delay);
                retry += 1;
                delay *= 2;
                continue;
            }
            return Err(Error::Other(format!("[{}]", errs.join(" "))));
        }
    }

    /// Wakes the freeze loop and blocks until it completes a cycle (Go `freezerdb.Freeze`
    /// helper for tests), with a temporarily replaced threshold.
    pub fn freeze_with_threshold(&self, threshold: u64) -> Result<()> {
        if self.readonly {
            return Err(Error::Static(ERR_READ_ONLY));
        }
        let old = self.threshold.swap(threshold, Ordering::SeqCst);
        let (tx, rx): (Sender<()>, Receiver<()>) = channel();
        {
            let mut ctl = self.ctl.lock().unwrap();
            // the Go trigger channel is unbuffered: wait until the loop took the previous one
            while ctl.trigger.is_some() && !ctl.quit {
                ctl = self.ctl_cond.wait(ctl).unwrap();
            }
            ctl.trigger = Some(tx);
            self.ctl_cond.notify_all();
        }
        let _ = rx.recv();
        self.threshold.store(old, Ordering::SeqCst);
        Ok(())
    }

    /// Go `freezer.freeze`: the background thread that periodically checks the blockchain
    /// for any import progress and moves ancient data from the fast database into the
    /// freezer. Deliberately broken off from block importing to avoid incurring additional
    /// data shuffling delays on block propagation.
    pub fn freeze(self: &Arc<Self>, db: Arc<dyn KeyValueStore>) {
        let nfdb: &dyn KeyValueStore = &*db;
        let mut backoff = false;
        let mut triggered: Option<Sender<()>> = None;
        loop {
            if self.ctl.lock().unwrap().quit {
                return;
            }
            if backoff {
                // If we were doing a manual trigger, notify it
                if let Some(t) = triggered.take() {
                    let _ = t.send(());
                }
                // wait for the recheck timer, a manual trigger or shutdown
                let deadline = Instant::now() + FREEZER_RECHECK_INTERVAL;
                let mut ctl = self.ctl.lock().unwrap();
                loop {
                    if ctl.quit {
                        return;
                    }
                    if let Some(t) = ctl.trigger.take() {
                        triggered = Some(t);
                        self.ctl_cond.notify_all();
                        break;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    ctl = self.ctl_cond.wait_timeout(ctl, deadline - now).unwrap().0;
                }
                backoff = false;
            }
            // Retrieve the freezing threshold.
            let hash = read_head_block_hash(nfdb);
            if hash == Hash::default() {
                backoff = true; // new chain, empty database
                continue;
            }
            let number = read_header_number(nfdb, &hash);
            let threshold = self.threshold.load(Ordering::SeqCst);
            let immut = quorum_params::get_immutability_threshold_with_default(threshold);
            let number = match number {
                None => {
                    eprintln!("ERROR Current full block number unavailable hash={hash}");
                    backoff = true;
                    continue;
                }
                Some(n) if n < immut => {
                    backoff = true;
                    continue;
                }
                Some(n) if n - immut <= self.frozen.load(Ordering::SeqCst) => {
                    backoff = true;
                    continue;
                }
                Some(n) => n,
            };
            if read_header_parent_hash_kv(nfdb, &hash, number).is_none() {
                eprintln!("ERROR Current full block unavailable number={number} hash={hash}");
                backoff = true;
                continue;
            }
            // Seems we have data ready to be frozen, process in usable batches
            let mut frozen = self.frozen.load(Ordering::SeqCst);
            let mut limit = number - immut;
            if limit - frozen > FREEZER_BATCH_LIMIT {
                limit = frozen + FREEZER_BATCH_LIMIT;
            }
            let first = frozen;
            let mut ancients: Vec<Hash> = Vec::with_capacity((limit - frozen) as usize);
            while frozen <= limit {
                // Retrieves all the components of the canonical block
                let hash = read_canonical_hash_kv(nfdb, frozen);
                if hash == Hash::default() {
                    eprintln!("ERROR Canonical hash missing, can't freeze number={frozen}");
                    break;
                }
                let header = read_header_rlp_kv(nfdb, &hash, frozen);
                if header.is_empty() {
                    eprintln!("ERROR Block header missing, can't freeze number={frozen} hash={hash}");
                    break;
                }
                let body = read_body_rlp_kv(nfdb, &hash, frozen);
                if body.is_empty() {
                    eprintln!("ERROR Block body missing, can't freeze number={frozen} hash={hash}");
                    break;
                }
                let receipts = read_receipts_rlp_kv(nfdb, &hash, frozen);
                if receipts.is_empty() {
                    eprintln!("ERROR Block receipts missing, can't freeze number={frozen} hash={hash}");
                    break;
                }
                let td = read_td_rlp_kv(nfdb, &hash, frozen);
                if td.is_empty() {
                    eprintln!("ERROR Total difficulty missing, can't freeze number={frozen} hash={hash}");
                    break;
                }
                // Inject all the components into the relevant data tables
                if self.append_ancient(frozen, hash.as_bytes(), &header, &body, &receipts, &td).is_err() {
                    break;
                }
                frozen = self.frozen.load(Ordering::SeqCst);
                ancients.push(hash);
            }
            // Batch of blocks have been frozen, flush them before wiping from leveldb
            if let Err(e) = self.sync() {
                crit("Failed to flush frozen tables", &e);
            }
            // Wipe out all data from the active database
            let batch = db.new_batch();
            for (i, h) in ancients.iter().enumerate() {
                // Always keep the genesis block in active database
                if first + i as u64 != 0 {
                    delete_block_without_number(&*batch, h, first + i as u64);
                    delete_canonical_hash(&*batch, first + i as u64);
                }
            }
            if let Err(e) = batch.write() {
                crit("Failed to delete frozen canonical blocks", &e);
            }
            batch.reset();

            // Wipe out side chains also and track dangling side chians
            let mut dangling: Vec<Hash> = Vec::new();
            for number in first..frozen {
                // Always keep the genesis block in active database
                if number != 0 {
                    dangling = read_all_hashes(&*db, number);
                    for h in &dangling {
                        delete_block(&*batch, h, number);
                    }
                }
            }
            if let Err(e) = batch.write() {
                crit("Failed to delete frozen side blocks", &e);
            }
            batch.reset();

            // Step into the future and delete and dangling side chains
            if frozen > 0 {
                let mut tip = frozen;
                while !dangling.is_empty() {
                    let drop: std::collections::HashSet<Hash> = dangling.iter().copied().collect();
                    let mut children = read_all_hashes(&*db, tip);
                    let mut i = 0;
                    while i < children.len() {
                        // Dig up the child and ensure it's dangling
                        let Some(parent) = read_header_parent_hash_kv(nfdb, &children[i], tip) else {
                            eprintln!("ERROR Missing dangling header number={tip} hash={}", children[i]);
                            i += 1;
                            continue;
                        };
                        if !drop.contains(&parent) {
                            children.remove(i);
                            continue;
                        }
                        // Delete all block data associated with the child
                        delete_block(&*batch, &children[i], tip);
                        i += 1;
                    }
                    dangling = children;
                    tip += 1;
                }
                if let Err(e) = batch.write() {
                    crit("Failed to delete dangling side blocks", &e);
                }
            }
            // Avoid database thrashing with tiny writes
            if frozen - first < FREEZER_BATCH_LIMIT {
                backoff = true;
            }
        }
    }
}

impl Closer for Freezer {
    /// Terminates the chain freezer, closing all the data files. A second call is a no-op.
    fn close(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        {
            let mut ctl = self.ctl.lock().unwrap();
            ctl.quit = true;
            ctl.trigger = None;
            self.ctl_cond.notify_all();
        }
        let mut errs = Vec::new();
        for t in self.tables.values() {
            if let Err(e) = t.close() {
                errs.push(e.to_string());
            }
        }
        if let Some(l) = self.instance_lock.lock().unwrap().take() {
            if let Err(e) = l.release() {
                errs.push(e.to_string());
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(Error::Other(format!("[{}]", errs.join(" "))))
        }
    }
}

impl AncientReader for Freezer {
    fn has_ancient(&self, kind: &str, number: u64) -> Result<bool> {
        Ok(self.table(kind).map_or(false, |t| t.has(number)))
    }

    fn ancient(&self, kind: &str, number: u64) -> Result<Vec<u8>> {
        match self.table(kind) {
            Some(t) => t.retrieve(number),
            None => Err(Error::Static(ERR_UNKNOWN_TABLE)),
        }
    }

    fn ancients(&self) -> Result<u64> {
        Ok(self.frozen.load(Ordering::SeqCst))
    }

    fn ancient_size(&self, kind: &str) -> Result<u64> {
        match self.table(kind) {
            Some(t) => t.size(),
            None => Err(Error::Static(ERR_UNKNOWN_TABLE)),
        }
    }
}

impl Freezer {
    /// Go `AppendAncient`. Notably, this function is lock free but kind of thread-safe: all
    /// out-of-order injection will be rejected, but two injections with the same number at
    /// the same time can get into trouble.
    fn append_ancient(&self, number: u64, hash: &[u8], header: &[u8], body: &[u8], receipts: &[u8], td: &[u8]) -> Result<()> {
        if self.readonly {
            return Err(Error::Static(ERR_READ_ONLY));
        }
        // Ensure the binary blobs we are appending is continuous with freezer.
        if self.frozen.load(Ordering::SeqCst) != number {
            return Err(Error::Static(ERR_OUT_ORDER_INSERTION));
        }
        let frozen = number;
        let res = (|| -> Result<()> {
            let steps: [(&str, &[u8], &str); 5] = [
                (FREEZER_HASH_TABLE, hash, "hash"),
                (FREEZER_HEADER_TABLE, header, "header"),
                (FREEZER_BODIES_TABLE, body, "body"),
                (FREEZER_RECEIPT_TABLE, receipts, "receipts"),
                (FREEZER_DIFFICULTY_TABLE, td, "difficulty"),
            ];
            for (table, blob, what) in steps {
                // Inject all the components into the relevant data tables
                if let Err(e) = self.tables[table].append(frozen, blob) {
                    eprintln!("ERROR Failed to append ancient {what} number={frozen} err={e}");
                    return Err(e);
                }
            }
            self.frozen.fetch_add(1, Ordering::SeqCst); // Only modify atomically
            Ok(())
        })();
        // Rollback all inserted data if any insertion below failed to ensure the tables
        // won't out of sync.
        if let Err(e) = &res {
            if let Err(rerr) = self.repair() {
                crit("Failed to repair freezer", &rerr);
            }
            eprintln!("INFO  Append ancient failed number={number} err={e}");
        }
        res
    }
}

impl AncientWriter for Freezer {
    fn append_ancient(&self, number: u64, hash: &[u8], header: &[u8], body: &[u8], receipt: &[u8], td: &[u8]) -> Result<()> {
        Freezer::append_ancient(self, number, hash, header, body, receipt, td)
    }

    /// Discards any recent data above the provided threshold number.
    fn truncate_ancients(&self, items: u64) -> Result<()> {
        if self.readonly {
            return Err(Error::Static(ERR_READ_ONLY));
        }
        if self.frozen.load(Ordering::SeqCst) <= items {
            return Ok(());
        }
        for t in self.tables.values() {
            t.truncate(items)?;
        }
        self.frozen.store(items, Ordering::SeqCst);
        Ok(())
    }

    /// Flushes all data tables to disk.
    fn sync(&self) -> Result<()> {
        self.sync_retry(1, Duration::from_secs(1))
    }
}

/// Error returned by every ancient operation of a store without a freezer.
pub fn err_not_supported() -> Error {
    Error::Static(ERR_NOT_SUPPORTED)
}
