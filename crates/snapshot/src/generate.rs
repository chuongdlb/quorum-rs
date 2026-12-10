//! Port of `core/state/snapshot/generate.go`: the background generation of the flat snapshot
//! from the state trie.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use quorum_common::{Hash, EMPTY_CODE_HASH, EMPTY_ROOT_HASH};
use quorum_ethdb::rawdb;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{Batch, KeyValueStore, IDEAL_BATCH_SIZE};
use quorum_trie::{verify_range_proof, Database as TrieDatabase, FastCache, Iterator as TrieIterator, StackTrie, Trie};

use crate::account::{full_account_rlp, slim_account_rlp, Account};
use crate::disklayer::{AbortReply, DiskInner, DiskLayer, Pending};
use crate::error::{Error, Result};
use crate::journal::{journal_progress, Hex};
use crate::metrics as m;
use crate::wipe::{pretty, wipe_key_range};

/// Go `accountCheckRange`: the number of accounts to check for a single generator range proof.
pub(crate) static ACCOUNT_CHECK_RANGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(128);
/// Go `storageCheckRange`: the number of storage slots to check for a single range proof.
pub(crate) static STORAGE_CHECK_RANGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1024);

/// Go `generatorStats`: tracks the statistics of the generation.
#[derive(Clone, Debug)]
pub struct GeneratorStats {
    /// Origin prefix where generation started
    pub origin: u64,
    /// Timestamp when generation started
    pub start: Instant,
    /// Number of accounts indexed (generated or recovered)
    pub accounts: u64,
    /// Number of storage slots indexed (generated or recovered)
    pub slots: u64,
    /// Total account and storage slot size (generation or recovery)
    pub storage: u64,
}

impl GeneratorStats {
    pub(crate) fn new() -> GeneratorStats {
        GeneratorStats { origin: 0, start: Instant::now(), accounts: 0, slots: 0, storage: 0 }
    }

    /// Go `generatorStats.Log`: logs a progress message (with an ETA estimate) with the current
    /// generator progress marker.
    pub(crate) fn log(&self, msg: &str, root: &Hash, marker: Option<&[u8]>) {
        let marker = marker.unwrap_or(&[]);
        let mut ctx = String::new();
        if *root != Hash::ZERO {
            ctx.push_str(&format!(" root={:#x}", Hex(&root.0)));
        }
        match marker.len() {
            32 => ctx.push_str(&format!(" at={:#x}", Hex(marker))),
            64 => ctx.push_str(&format!(" in={:#x} at={:#x}", Hex(&marker[..32]), Hex(&marker[32..]))),
            _ => {}
        }
        ctx.push_str(&format!(
            " accounts={} slots={} storage={} elapsed={}",
            self.accounts,
            self.slots,
            quorum_common::format::StorageSize(self.storage as f64),
            pretty(self.start.elapsed()),
        ));
        // Calculate the estimated indexing time based on current stats
        if marker.len() >= 8 {
            let head = u64::from_be_bytes(marker[..8].try_into().unwrap());
            let done = head.wrapping_sub(self.origin);
            if done > 0 {
                let left = u64::MAX - head;
                let speed = done / (self.start.elapsed().as_millis() as u64 + 1) + 1; // +1s to avoid division by zero
                ctx.push_str(&format!(" eta={}", pretty(Duration::from_millis(left / speed))));
            }
        }
        log::info!("{msg}{ctx}");
    }
}

/// Go `generateSnapshot`: regenerates a brand new snapshot based on an existing state database
/// and head block asynchronously. The snapshot is returned immediately and generation is
/// continued in the background until done.
pub(crate) fn generate_snapshot(
    diskdb: Arc<dyn KeyValueStore>,
    triedb: Arc<TrieDatabase>,
    cache: usize,
    root: Hash,
) -> Arc<DiskLayer> {
    // Create a new disk layer with an initialized state marker at zero
    let stats = GeneratorStats::new();
    let gen_marker: Vec<u8> = Vec::new(); // Initialized but empty!

    let batch = diskdb.new_batch();
    rawdb::write_snapshot_root(&*batch, &root);
    journal_progress(&*batch, Some(&gen_marker), Some(&stats));
    if let Err(e) = batch.write() {
        panic!("Failed to write initialized state marker err={e}");
    }
    let (tx, rx) = channel();
    let base = Arc::new(DiskLayer {
        diskdb,
        triedb,
        root,
        cache: Arc::new(FastCache::new(cache * 1024 * 1024)),
        inner: RwLock::new(DiskInner { stale: false, gen_marker: Some(gen_marker) }),
        gen_pending: Some(Pending::new()),
        gen_abort: Some(tx),
    });
    spawn_generator(base.clone(), stats, rx);
    log::debug!("Start snapshot generation root={:#x}", Hex(&root.0));
    base
}

/// `go base.generate(stats)`.
pub(crate) fn spawn_generator(dl: Arc<DiskLayer>, stats: GeneratorStats, rx: Receiver<AbortReply>) {
    thread::Builder::new()
        .name("snapshot-generator".into())
        .spawn(move || generate(dl, stats, rx))
        .expect("failed to spawn the snapshot generator");
}

/// The result of proving (or failing to prove) a range (Go `proofResult`).
struct ProofResult {
    /// The key set of all elements being iterated, even proving is failed
    keys: Vec<Vec<u8>>,
    /// The val set of all elements being iterated, even proving is failed
    vals: Vec<Vec<u8>>,
    /// Set when the database has extra snapshot states since last iteration
    disk_more: bool,
    /// Set when the trie has extra snapshot states (only meaningful for successful proving)
    trie_more: bool,
    /// Indicator whether the given state range is valid or not
    proof_err: Option<String>,
    /// The trie, in case the trie was resolved by the prover (may be nil)
    tr: Option<Trie>,
}

impl ProofResult {
    /// Go `valid`: returns the indicator whether the state range is valid or not.
    fn valid(&self) -> bool {
        self.proof_err.is_none()
    }

    /// Go `last`: returns the last verified element key regardless of whether the range proof
    /// is successful or not. Nil if nothing was verified.
    fn last(&self) -> Option<Vec<u8>> {
        self.keys.last().cloned()
    }
}

/// The type of the account value converter of [`DiskLayer::prove_range`].
type ValueConvert<'a> = Option<&'a dyn Fn(&[u8]) -> std::result::Result<Vec<u8>, quorum_rlp::Error>>;

/// Go `onStateCallback`: a function type to invoke on the state. `(key, val, write, delete)`.
type OnState<'a> = &'a mut dyn FnMut(&[u8], &[u8], bool, bool) -> Result<()>;

impl DiskLayer {
    /// Go `proveRange`: proves the snapshot segment with particular prefix is "valid". The
    /// iteration start point will be assigned if the iterator is restored from the last
    /// interruption. Max will be assigned in order to limit the maximum amount of data involved
    /// in each iteration.
    ///
    /// The proof result will be returned if the range proving is finished, otherwise the error
    /// will be returned to abort the entire procedure.
    #[allow(clippy::too_many_arguments)]
    fn prove_range(
        &self,
        stats: &RefCell<GeneratorStats>,
        root: &Hash,
        prefix: &[u8],
        kind: &str,
        origin: Option<&[u8]>,
        max: usize,
        value_convert: ValueConvert<'_>,
    ) -> Result<ProofResult> {
        let proof = MemoryDb::new();
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut vals: Vec<Vec<u8>> = Vec::new();
        let mut disk_more = false;

        let mut iter = self.diskdb.new_iterator(prefix, origin.unwrap_or(&[]));
        let start = Instant::now();
        while iter.next() {
            let key = iter.key();
            if key.len() != prefix.len() + 32 {
                continue;
            }
            if keys.len() == max {
                // Break if we've reached the max size, and signal that we're not at the end yet
                disk_more = true;
                break;
            }
            keys.push(key[prefix.len()..].to_vec());

            match value_convert {
                None => vals.push(iter.value().to_vec()),
                Some(f) => match f(iter.value()) {
                    Ok(val) => vals.push(val),
                    Err(e) => {
                        // Special case, the state data is corrupted (invalid slim-format
                        // account), don't abort the entire procedure directly. Instead, let the
                        // fallback generation to heal the invalid data.
                        //
                        // Here append the original value to ensure that the number of key and
                        // value are the same.
                        vals.push(iter.value().to_vec());
                        log::error!("Failed to convert account state data err={e}");
                    }
                },
            }
        }
        iter.release();
        let ns = start.elapsed().as_nanos() as i64;
        if kind == "storage" {
            m::STORAGE_SNAP_READ_NANOS.inc(ns);
        } else {
            m::ACCOUNT_SNAP_READ_NANOS.inc(ns);
        }
        let prove_start = Instant::now();
        let _done = Defer(|| {
            let ns = prove_start.elapsed().as_nanos() as i64;
            if kind == "storage" {
                m::STORAGE_PROVE_NANOS.inc(ns);
            } else {
                m::ACCOUNT_PROVE_NANOS.inc(ns);
            }
        });
        // The snap state is exhausted, pass the entire key/val set for verification
        if origin.is_none() && !disk_more {
            let mut stack_tr = StackTrie::new(None);
            for (i, key) in keys.iter().enumerate() {
                stack_tr.try_update(key, &vals[i]);
            }
            let got_root = stack_tr.hash();
            if got_root != *root {
                return Ok(ProofResult {
                    keys,
                    vals,
                    disk_more: false,
                    trie_more: false,
                    proof_err: Some(format!("wrong root: have {:#x} want {:#x}", Hex(&got_root.0), Hex(&root.0))),
                    tr: None,
                });
            }
            return Ok(ProofResult { keys, vals, disk_more: false, trie_more: false, proof_err: None, tr: None });
        }
        // Snap state is chunked, generate edge proofs for verification.
        let tr = match Trie::new(*root, self.triedb.clone()) {
            Ok(t) => t,
            Err(_) => {
                stats.borrow().log("Trie missing, state snapshotting paused", &self.root, self.gen_marker().as_deref());
                return Err(Error::MissingTrie);
            }
        };
        // Firstly find out the key of last iterated element.
        let last = keys.last().cloned();

        // Generate the Merkle proofs for the first and last element
        let origin_owned: Vec<u8> = match origin {
            Some(o) => o.to_vec(),
            None => vec![0u8; 32],
        };
        if let Err(e) = tr.prove(&origin_owned, 0, &proof) {
            log::debug!("Failed to prove range kind={kind} origin={:#x} err={e}", Hex(&origin_owned));
            return Ok(ProofResult { keys, vals, disk_more, trie_more: false, proof_err: Some(e.to_string()), tr: Some(tr) });
        }
        if let Some(last) = &last {
            if let Err(e) = tr.prove(last, 0, &proof) {
                log::debug!("Failed to prove range kind={kind} last={:#x} err={e}", Hex(last));
                return Ok(ProofResult { keys, vals, disk_more, trie_more: false, proof_err: Some(e.to_string()), tr: Some(tr) });
            }
        }
        // Verify the snapshot segment with range prover, ensure that all flat states in this
        // range correspond to merkle trie.
        let r = verify_range_proof(*root, &origin_owned, last.as_deref().unwrap_or(&[]), &keys, &vals, Some(&proof));
        let (cont, err) = match r {
            Ok(c) => (c, None),
            Err(e) => (false, Some(e.to_string())),
        };
        Ok(ProofResult { keys, vals, disk_more, trie_more: cont, proof_err: err, tr: Some(tr) })
    }

    /// Go `generateRange`: generates the state segment with particular prefix. Generation can
    /// either verify the correctness of existing state through range-proof and skip generation,
    /// or iterate trie to regenerate state on demand.
    ///
    /// Returns whether the range is exhausted and the last key of the range.
    #[allow(clippy::too_many_arguments)]
    fn generate_range(
        &self,
        root: &Hash,
        prefix: &[u8],
        kind: &str,
        origin: Option<&[u8]>,
        max: usize,
        stats: &RefCell<GeneratorStats>,
        on_state: OnState<'_>,
        value_convert: ValueConvert<'_>,
    ) -> Result<(bool, Option<Vec<u8>>)> {
        // Use range prover to check the validity of the flat state in the range
        let mut result = self.prove_range(stats, root, prefix, kind, origin, max, value_convert)?;

        let last = result.last();
        log::trace!("generate_range kind={kind} prefix={:#x} origin={:?}", Hex(prefix), origin.map(Hex));

        // The range prover says the range is correct, skip trie iteration
        if result.valid() {
            m::SUCCESSFUL_RANGE_PROOF.mark(1);
            for (key, val) in result.keys.iter().zip(&result.vals) {
                on_state(key, val, false, false)?;
            }
            // Only abort the iteration when both database and trie are exhausted
            return Ok((!result.disk_more && !result.trie_more, last));
        }
        log::trace!("Detected outdated state range kind={kind} last={:?} err={:?}", last.as_deref().map(Hex), result.proof_err);
        m::FAILED_RANGE_PROOF.mark(1);

        // Special case, the entire trie is missing. In the original trie scheme all the duplicated
        // subtries will be filter out (only one copy of data will be stored). While in the snapshot
        // model, all the storage tries belong to different contracts will be kept even they are
        // duplicated. Track this case and report it as a metric for the later optimization.
        if origin.is_none() && last.is_none() {
            if kind == "storage" {
                m::MISSALL_STORAGE.mark(1);
            } else {
                m::MISSALL_ACCOUNT.mark(1);
            }
        }
        // We use the snap data to build up a cache which can be used by the main account trie as
        // a primary lookup when resolving hashes
        let mut snap_node_cache: Option<Arc<dyn KeyValueStore>> = None;
        if !result.keys.is_empty() {
            let cache: Arc<dyn KeyValueStore> = Arc::new(MemoryDb::new());
            let snap_trie_db = TrieDatabase::new(cache.clone());
            let mut snap_trie = Trie::new(Hash::ZERO, snap_trie_db.clone()).expect("empty trie");
            for (i, key) in result.keys.iter().enumerate() {
                snap_trie.update(key, &result.vals[i]);
            }
            let root = snap_trie.commit(None);
            let _ = snap_trie_db.commit(root, false, None);
            snap_node_cache = Some(cache);
        }
        let mut tr = match result.tr.take() {
            Some(t) => t,
            None => match Trie::new(*root, self.triedb.clone()) {
                Ok(t) => t,
                Err(_) => {
                    stats.borrow().log("Trie missing, state snapshotting paused", &self.root, self.gen_marker().as_deref());
                    return Err(Error::MissingTrie);
                }
            },
        };
        let mut trie_more = false;
        let mut node_it = tr.node_iterator(origin.unwrap_or(&[]));
        if let Some(c) = snap_node_cache {
            node_it.add_resolver(c);
        }
        let mut iter = TrieIterator::new(node_it);

        let (mut kvkeys, mut kvvals) = (result.keys.as_slice(), result.vals.as_slice());
        let (mut count, mut created, mut updated, mut deleted, mut untouched) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let start = Instant::now();
        let mut internal = Duration::ZERO;

        while iter.next() {
            // Break the loop if the range is exhausted: the key is beyond the last proved one
            if let Some(last) = &last {
                if iter.key[..] > last[..] {
                    trie_more = true;
                    break;
                }
            }
            count += 1;
            let mut write = true;
            created += 1;
            while !kvkeys.is_empty() {
                let cmp = kvkeys[0][..].cmp(&iter.key[..]);
                if cmp == std::cmp::Ordering::Less {
                    // delete the key
                    let istart = Instant::now();
                    on_state(&kvkeys[0], &[], false, true)?;
                    kvkeys = &kvkeys[1..];
                    kvvals = &kvvals[1..];
                    deleted += 1;
                    internal += istart.elapsed();
                    continue;
                } else if cmp == std::cmp::Ordering::Equal {
                    // the snapshot key can be overwritten
                    created -= 1;
                    write = kvvals[0] != iter.value;
                    if write {
                        updated += 1;
                    } else {
                        untouched += 1;
                    }
                    kvkeys = &kvkeys[1..];
                    kvvals = &kvvals[1..];
                }
                break;
            }
            let istart = Instant::now();
            on_state(&iter.key, &iter.value, write, false)?;
            internal += istart.elapsed();
        }
        if let Some(e) = &iter.err {
            return Err(Error::Other(e.to_string()));
        }
        // Delete all stale snap states remaining in the snapshot
        let istart = Instant::now();
        for key in kvkeys {
            on_state(key, &[], false, true)?;
            deleted += 1;
        }
        internal += istart.elapsed();

        let ns = (start.elapsed().saturating_sub(internal)).as_nanos() as i64;
        if kind == "storage" {
            m::STORAGE_TRIE_READ_NANOS.inc(ns);
        } else {
            m::ACCOUNT_TRIE_READ_NANOS.inc(ns);
        }
        log::debug!(
            "Regenerated state range kind={kind} root={:#x} last={:?} count={count} created={created} updated={updated} untouched={untouched} deleted={deleted}",
            Hex(&root.0),
            last.as_deref().map(Hex),
        );
        // If there are either more trie items, or there are more snap items (in the next segment),
        // then we need to keep working
        Ok((!trie_more && !result.disk_more, last))
    }
}

/// Runs the closure when dropped (Go `defer`).
struct Defer<F: FnMut()>(F);

impl<F: FnMut()> Drop for Defer<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// Go `increaseKey`: increases a bytes key by one bit (all the way to the left as a big endian
/// number). Returns `None` on overflow (the key was `0xffff...ff`).
pub(crate) fn increase_key(mut key: Vec<u8>) -> Option<Vec<u8>> {
    for i in (0..key.len()).rev() {
        key[i] = key[i].wrapping_add(1);
        if key[i] != 0 {
            return Some(key);
        }
    }
    None
}

/// The state of a running generator (the captured variables of the Go closures).
struct Generator {
    dl: Arc<DiskLayer>,
    rx: Option<Receiver<AbortReply>>,
    batch: Box<dyn Batch>,
    stats: Rc<RefCell<GeneratorStats>>,
    logged: Instant,
    abort: Option<AbortReply>,
    /// `accMarker`: the account the generation resumed at (nil once passed)
    acc_marker: Option<Vec<u8>>,
}

impl Generator {
    /// Go `checkAndFlush`: checks if an abort was requested and flushes the batch when it grew
    /// large enough.
    fn check_and_flush(&mut self, current_location: &[u8]) -> Result<()> {
        if let Ok(a) = self.rx.as_ref().expect("abort channel").try_recv() {
            self.abort = Some(a);
        }
        if self.batch.value_size() > IDEAL_BATCH_SIZE || self.abort.is_some() {
            // Flush out the batch anyway no matter it's empty or not. It's possible that all
            // the states are recovered and the generation indeed makes progress without adding
            // any new data.
            journal_progress(&*self.batch, Some(current_location), Some(&self.stats.borrow()));
            self.batch.write()?;
            self.batch.reset();

            self.dl.inner.write().unwrap().gen_marker = Some(current_location.to_vec());
            if self.abort.is_some() {
                self.stats.borrow().log("Aborting state snapshot generation", &self.dl.root, Some(current_location));
                return Err(Error::other("aborted"));
            }
        }
        if self.logged.elapsed() > Duration::from_secs(8) {
            self.stats.borrow().log("Generating state snapshot", &self.dl.root, Some(current_location));
            self.logged = Instant::now();
        }
        Ok(())
    }

    /// Go `onAccount`: called for every account of the generated range.
    fn on_account(&mut self, key: &[u8], val: &[u8], write: bool, delete: bool) -> Result<()> {
        let start = Instant::now();
        let account_hash = Hash::from_slice(key);
        let dl = self.dl.clone();
        let mut prefix = rawdb::SNAPSHOT_STORAGE_PREFIX.to_vec();
        prefix.extend_from_slice(&account_hash.0);
        let key_len = rawdb::SNAPSHOT_STORAGE_PREFIX.len() + 2 * 32;

        // Make sure to clear all dangling storages before this account
        if delete {
            rawdb::delete_account_snapshot(&*self.batch, &account_hash);
            m::WIPED_ACCOUNT.mark(1);

            // Wipe the storage of the deleted account
            wipe_key_range(&*dl.diskdb, "storage", &prefix, None, None, key_len, Some(&m::WIPED_STORAGE), false)?;
            m::ACCOUNT_WRITE_NANOS.inc(start.elapsed().as_nanos() as i64);
            return Ok(());
        }
        // Retrieve the current account and flatten it into the internal format
        let acc = match quorum_rlp::decode::<Account>(val) {
            Ok(a) if a.root.len() == 32 => a,
            Ok(_) => panic!("Invalid account encountered during snapshot creation err=rlp: input string too short for common.Hash, decoding into (snapshot.Account).Root"),
            Err(e) => panic!("Invalid account encountered during snapshot creation err={e}"),
        };
        let acc_root = Hash::from_slice(&acc.root);
        // If the account is not yet in-progress, write it out
        if self.acc_marker.as_deref() != Some(&account_hash.0[..]) {
            let mut data_len = val.len(); // Approximate size, saves us a round of RLP-encoding
            if !write {
                if acc.code_hash == EMPTY_CODE_HASH.0 {
                    data_len -= 32;
                }
                if acc_root == EMPTY_ROOT_HASH {
                    data_len -= 32;
                }
                m::RECOVERED_ACCOUNT.mark(1);
            } else {
                let data = slim_account_rlp(acc.nonce, acc.balance, &acc_root, &acc.code_hash);
                data_len = data.len();
                rawdb::write_account_snapshot(&*self.batch, &account_hash, &data);
                m::GENERATED_ACCOUNT.mark(1);
            }
            let mut st = self.stats.borrow_mut();
            st.storage += (1 + 32 + data_len) as u64;
            st.accounts += 1;
        }
        // If we've exceeded our batch allowance or termination was requested, flush to disk
        self.check_and_flush(&account_hash.0)?;

        // If the iterated account is the contract, create a further loop to verify or regenerate
        // the contract storage.
        if acc_root == EMPTY_ROOT_HASH {
            // If the root is empty, we still need to ensure that any previous snapshot storage
            // values are cleared
            wipe_key_range(&*dl.diskdb, "storage", &prefix, None, None, key_len, Some(&m::WIPED_STORAGE), false)?;
            m::ACCOUNT_WRITE_NANOS.inc(start.elapsed().as_nanos() as i64);
        } else {
            m::ACCOUNT_WRITE_NANOS.inc(start.elapsed().as_nanos() as i64);

            let stats = self.stats.clone();
            let gen_marker = dl.gen_marker();
            let store_marker: Option<Vec<u8>> = match (&self.acc_marker, &gen_marker) {
                (Some(am), Some(gm)) if am[..] == account_hash.0[..] && gm.len() > 32 => Some(gm[32..].to_vec()),
                _ => None,
            };
            let mut store_origin = store_marker;
            loop {
                let mut on_storage = |k: &[u8], v: &[u8], w: bool, d: bool| -> Result<()> {
                    self.on_storage(&account_hash, k, v, w, d)
                };
                let (exhausted, last) = dl.generate_range(
                    &acc_root,
                    &prefix,
                    "storage",
                    store_origin.as_deref(),
                    STORAGE_CHECK_RANGE.load(std::sync::atomic::Ordering::Relaxed),
                    &stats,
                    &mut on_storage,
                    None,
                )?;
                if exhausted {
                    break;
                }
                store_origin = match increase_key(last.unwrap_or_default()) {
                    Some(k) => Some(k),
                    None => break, // special case, the last is 0xffffffff...fff
                };
            }
        }
        // Some account processed, unmark the marker
        self.acc_marker = None;
        Ok(())
    }

    /// Go `onStorage`: called for every storage slot of the generated range of an account.
    fn on_storage(&mut self, account_hash: &Hash, key: &[u8], val: &[u8], write: bool, delete: bool) -> Result<()> {
        let start = Instant::now();
        let _done = Defer(|| m::STORAGE_WRITE_NANOS.inc(start.elapsed().as_nanos() as i64));
        if delete {
            rawdb::delete_storage_snapshot(&*self.batch, account_hash, &Hash::from_slice(key));
            m::WIPED_STORAGE.mark(1);
            return Ok(());
        }
        if write {
            rawdb::write_storage_snapshot(&*self.batch, account_hash, &Hash::from_slice(key), val);
            m::GENERATED_STORAGE.mark(1);
        } else {
            m::RECOVERED_STORAGE.mark(1);
        }
        {
            let mut st = self.stats.borrow_mut();
            st.storage += (1 + 2 * 32 + val.len()) as u64;
            st.slots += 1;
        }
        // If we've exceeded our batch allowance or termination was requested, flush to disk
        let mut loc = account_hash.0.to_vec();
        loc.extend_from_slice(key);
        self.check_and_flush(&loc)
    }
}

/// Go `generate`: generates the missing snapshot data from the state trie, either from the
/// beginning (marker empty) or resuming at the marker, and keeps the layer's generation marker
/// up to date. When it is done (or failed) the goroutine waits for the abort signal and answers
/// with its statistics.
fn generate(dl: Arc<DiskLayer>, stats: GeneratorStats, rx: Receiver<AbortReply>) {
    let gen_marker = dl.gen_marker();
    let mut acc_marker: Option<Vec<u8>> = None;
    let mut account_range = ACCOUNT_CHECK_RANGE.load(std::sync::atomic::Ordering::Relaxed);
    if let Some(gm) = &gen_marker {
        if !gm.is_empty() {
            // []byte{} is the start, use nil for that
            // Resume previous iteration from the persisted marker
            acc_marker = Some(gm[..32.min(gm.len())].to_vec());
            account_range = 1;
        }
    }
    let mut acc_origin = acc_marker.clone();
    let stats = Rc::new(RefCell::new(stats));
    let mut g = Generator {
        dl: dl.clone(),
        rx: Some(rx),
        batch: dl.diskdb.new_batch(),
        stats: stats.clone(),
        logged: Instant::now(),
        abort: None,
        acc_marker,
    };
    stats.borrow().log("Resuming state snapshot generation", &dl.root, gen_marker.as_deref());

    // Terminates the generator: answers the abort request with the statistics (waiting for it
    // first if it didn't arrive yet). The layer is released first, so that the wait ends when
    // the layer is dropped.
    let finish = |mut g: Generator, dl: Arc<DiskLayer>, st: Option<GeneratorStats>| {
        let abort = g.abort.take();
        let rx = g.rx.take().expect("abort channel");
        drop(g);
        drop(dl);
        answer_abort(abort, &rx, st);
    };

    loop {
        let res = {
            let mut on_account = |k: &[u8], v: &[u8], w: bool, d: bool| -> Result<()> { g.on_account(k, v, w, d) };
            let convert = |v: &[u8]| full_account_rlp(v);
            dl.generate_range(
                &dl.root,
                rawdb::SNAPSHOT_ACCOUNT_PREFIX,
                "account",
                acc_origin.as_deref(),
                account_range,
                &stats,
                &mut on_account,
                Some(&convert),
            )
        };
        match res {
            Err(_) => {
                // Aborted or failed: report the statistics
                let st = stats.borrow().clone();
                finish(g, dl, Some(st));
                return;
            }
            Ok((exhausted, last)) => {
                if exhausted {
                    break;
                }
                acc_origin = match increase_key(last.unwrap_or_default()) {
                    Some(k) => Some(k),
                    None => break, // special case, the last is 0xffffffff...fff
                };
                account_range = ACCOUNT_CHECK_RANGE.load(std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    // Snapshot fully generated, set the marker to nil. Note even there is nothing to commit,
    // persist the generator anyway to mark the snapshot is complete.
    journal_progress(&*g.batch, None, Some(&stats.borrow()));
    if let Err(e) = g.batch.write() {
        log::error!("Failed to flush batch err={e}");
        let st = stats.borrow().clone();
        finish(g, dl, Some(st));
        return;
    }
    g.batch.reset();

    {
        let st = stats.borrow();
        log::info!(
            "Generated state snapshot accounts={} slots={} storage={} elapsed={}",
            st.accounts,
            st.slots,
            quorum_common::format::StorageSize(st.storage as f64),
            pretty(st.start.elapsed())
        );
    }
    // Update the generation progress marker (done) and notify the waiting parties
    {
        let mut inner = dl.inner.write().unwrap();
        inner.gen_marker = None; // Generation complete
        if let Some(p) = &dl.gen_pending {
            p.close();
        }
    }
    // Someone will be looking for us, wait it out
    finish(g, dl, None);
}

/// `abort = <-dl.genAbort; abort <- stats`: waits for an abort request (unless one was received
/// already) and answers it. The layer is no longer needed for this, so the wait ends when the
/// layer (and with it the requesting end of the channel) is dropped.
fn answer_abort(abort: Option<AbortReply>, rx: &Receiver<AbortReply>, stats: Option<GeneratorStats>) {
    let abort = match abort {
        Some(a) => Some(a),
        None => rx.recv().ok(),
    };
    if let Some(a) = abort {
        let _ = a.send(stats);
    }
}
