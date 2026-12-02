//! Port of `core/state/snapshot/conversion.go`: converting the flat snapshot back into tries.

use std::collections::HashMap;
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use quorum_common::{Hash, EMPTY_CODE_HASH};
use quorum_ethdb::rawdb;
use quorum_ethdb::Database;
use quorum_trie::{StackDb, StackTrie};

use crate::account::{full_account, full_account_rlp};
use crate::error::{Error, Result};
use crate::iterator::{AccountIterator, StorageIterator};
use crate::snapshot::Tree;
use crate::wipe::pretty;

/// Go `trieKV`: a trie key-value pair used for the snapshot to trie generation.
struct TrieKv {
    key: Hash,
    value: Vec<u8>,
}

/// Go `leafCallbackFn`: a callback invoked at the leaves of the account trie to generate
/// something, e.g. the storage trie root of the account (and write the contract code).
///
/// The arguments are the database to write into (if any), the account hash, the code hash and
/// the shared generation statistics.
pub type LeafCallbackFn<'a> =
    &'a (dyn Fn(Option<&StackDb>, &Hash, &Hash, &GenerateStats) -> Result<Hash> + Sync);

/// The iterator of [`generate_trie_root`]: an account or a storage iterator.
pub(crate) enum LeafIter<'a> {
    Account(&'a mut dyn AccountIterator),
    Storage(&'a mut dyn StorageIterator),
}

impl LeafIter<'_> {
    fn next(&mut self) -> bool {
        match self {
            LeafIter::Account(i) => i.next(),
            LeafIter::Storage(i) => i.next(),
        }
    }
    fn hash(&self) -> Hash {
        match self {
            LeafIter::Account(i) => i.hash(),
            LeafIter::Storage(i) => i.hash(),
        }
    }
}

/// Go `GenerateAccountTrieRoot`: takes an account iterator and reproduces the root hash of
/// the account trie.
pub fn generate_account_trie_root(it: &mut dyn AccountIterator) -> Result<Hash> {
    generate_trie_root(None, LeafIter::Account(it), Hash::ZERO, None, Some(Arc::new(GenerateStats::new())), true)
}

/// Go `GenerateStorageTrieRoot`: takes a storage iterator and reproduces the root hash of the
/// storage trie.
pub fn generate_storage_trie_root(account: &Hash, it: &mut dyn StorageIterator) -> Result<Hash> {
    generate_trie_root(None, LeafIter::Storage(it), *account, None, Some(Arc::new(GenerateStats::new())), true)
}

/// Go `GenerateTrie`: takes the whole snapshot tree as the input, traverses all the accounts
/// as well as the corresponding storages and regenerate the whole state (account trie +
/// all storage tries).
pub fn generate_trie(snaptree: &Tree, root: &Hash, src: &dyn Database, dst: StackDb) -> Result<()> {
    // Traverse all state by snapshot, re-generate the whole state trie
    let mut acct_it = snaptree.account_iterator(root, &Hash::ZERO)?; // The required snapshot might not exist.
    let dst2 = dst.clone();
    let callback = |_db: Option<&StackDb>, account_hash: &Hash, code_hash: &Hash, stat: &GenerateStats| -> Result<Hash> {
        // Migrate the code first, commit the contract code into the tmp db.
        if *code_hash != EMPTY_CODE_HASH {
            let code = rawdb::read_code(src, code_hash);
            if code.is_empty() {
                return Err(Error::other("failed to read contract code"));
            }
            rawdb::write_code(&*dst2, code_hash, &code);
        }
        // Then migrate all storage trie nodes into the tmp db.
        let mut storage_it = snaptree.storage_iterator(root, account_hash, &Hash::ZERO)?;
        let hash = generate_trie_root(
            Some(dst2.clone()),
            LeafIter::Storage(&mut *storage_it),
            *account_hash,
            None,
            Some(Arc::new(stat.share())),
            false,
        );
        storage_it.release();
        hash
    };
    let got = generate_trie_root(
        Some(dst),
        LeafIter::Account(&mut *acct_it),
        Hash::ZERO,
        Some(&callback),
        Some(Arc::new(GenerateStats::new())),
        true,
    );
    acct_it.release();
    let got = got?;
    if got != *root {
        return Err(Error::Other(format!("state root hash mismatch: got {}, want {}", hex(&got.0), hex(&root.0))));
    }
    Ok(())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

struct StatsInner {
    head: Hash,
    start: Instant,
    /// Number of accounts done (including those being crawled)
    accounts: u64,
    /// Number of storage slots done (including those being crawled)
    slots: u64,
    /// Start time for account slot crawling
    slots_start: HashMap<Hash, Instant>,
    /// Slot head for accounts being crawled
    slots_head: HashMap<Hash, Hash>,
}

/// Go `generateStats`: a collection of statistics gathered by the trie generator for logging
/// purposes.
pub struct GenerateStats {
    inner: Arc<Mutex<StatsInner>>,
}

impl GenerateStats {
    /// Go `newGenerateStats`: creates a new generator stats.
    pub fn new() -> GenerateStats {
        GenerateStats {
            inner: Arc::new(Mutex::new(StatsInner {
                head: Hash::ZERO,
                start: Instant::now(),
                accounts: 0,
                slots: 0,
                slots_start: HashMap::new(),
                slots_head: HashMap::new(),
            })),
        }
    }

    /// A handle to the same statistics (Go passes the `*generateStats` pointer around).
    pub(crate) fn share(&self) -> GenerateStats {
        GenerateStats { inner: self.inner.clone() }
    }

    /// Go `progressAccounts`: updates the generator stats for the account range.
    fn progress_accounts(&self, account: &Hash, done: u64) {
        let mut s = self.inner.lock().unwrap();
        s.accounts += done;
        s.head = *account;
    }

    /// Go `finishAccounts`: updates the generator stats for the finished account range.
    fn finish_accounts(&self, done: u64) {
        self.inner.lock().unwrap().accounts += done;
    }

    /// Go `progressContract`: updates the generator stats for a specific in-progress contract.
    fn progress_contract(&self, account: &Hash, slot: &Hash, done: u64) {
        let mut s = self.inner.lock().unwrap();
        s.slots += done;
        s.slots_head.insert(*account, *slot);
        s.slots_start.entry(*account).or_insert_with(Instant::now);
    }

    /// Go `finishContract`: updates the generator stats for a specific just-finished contract.
    fn finish_contract(&self, account: &Hash, done: u64) {
        let mut s = self.inner.lock().unwrap();
        s.slots += done;
        s.slots_head.remove(account);
        s.slots_start.remove(account);
    }

    /// Go `report`: prints the current progress report.
    fn report(&self) {
        let s = self.inner.lock().unwrap();
        let mut ctx = format!("accounts={} slots={} elapsed={}", s.accounts, s.slots, pretty(s.start.elapsed()));
        if s.accounts > 0 {
            let head = u64::from_be_bytes(s.head.0[..8].try_into().unwrap());
            let done = head / s.accounts;
            if done > 0 {
                let left = (u64::MAX - head) / s.accounts;
                let speed = done / (s.start.elapsed().as_millis() as u64 + 1) + 1; // +1s to avoid division by zero
                let mut eta = Duration::from_millis(left / speed);

                // If there are large contract crawls in progress, estimate their finish time
                for (acc, head) in s.slots_head.iter() {
                    let start = s.slots_start[acc];
                    let done = u64::from_be_bytes(head.0[..8].try_into().unwrap());
                    if done > 0 {
                        let left = u64::MAX - done;
                        let speed = done / (start.elapsed().as_millis() as u64 + 1) + 1; // +1s to avoid division by zero
                        let slot_eta = Duration::from_millis(left / speed);
                        if eta < slot_eta {
                            eta = slot_eta;
                        }
                    }
                }
                ctx.push_str(&format!(" eta={}", pretty(eta)));
            }
        }
        log::info!("Iterating state snapshot {ctx}");
    }

    /// Go `reportDone`: prints the last log when the whole generation is finished.
    fn report_done(&self) {
        let s = self.inner.lock().unwrap();
        let mut ctx = format!("accounts={}", s.accounts);
        if s.slots != 0 {
            ctx.push_str(&format!(" slots={}", s.slots));
        }
        ctx.push_str(&format!(" elapsed={}", pretty(s.start.elapsed())));
        log::info!("Iterated snapshot {ctx}");
    }
}

impl Default for GenerateStats {
    fn default() -> Self {
        GenerateStats::new()
    }
}

/// Go `generateTrieRoot`: generates the trie hash based on the snapshot iterator. It can be
/// used for generating account trie, storage trie or even the whole state which connects
/// the accounts and the corresponding storages.
pub(crate) fn generate_trie_root(
    db: Option<StackDb>,
    mut it: LeafIter<'_>,
    account: Hash,
    leaf_callback: Option<LeafCallbackFn<'_>>,
    stats: Option<Arc<GenerateStats>>,
    report: bool,
) -> Result<Hash> {
    thread::scope(|scope| {
        // Spin up a go-routine for trie hash re-generation (Go `stackTrieGenerate`)
        let (in_tx, in_rx) = sync_channel::<TrieKv>(0);
        let (out_tx, out_rx) = sync_channel::<Hash>(1);
        let db2 = db.clone();
        scope.spawn(move || {
            let mut t = StackTrie::new(db2.clone());
            for leaf in in_rx {
                t.try_update(&leaf.key.0, &leaf.value);
            }
            let root = if db2.is_none() { t.hash() } else { t.commit().unwrap_or(Hash::ZERO) };
            let _ = out_tx.send(root);
        });
        // Spin up a reporting thread (Go `runReport`)
        let (stop_log_tx, stop_log_rx) = sync_channel::<bool>(1); // 1-size buffer, works when logging is not enabled
        let reporter = if report && stats.is_some() {
            let st = stats.clone().unwrap();
            Some(scope.spawn(move || {
                st.report();
                loop {
                    match stop_log_rx.recv_timeout(Duration::from_secs(8)) {
                        Ok(success) => {
                            if success {
                                st.report_done();
                            }
                            return;
                        }
                        Err(RecvTimeoutError::Timeout) => st.report(),
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }))
        } else {
            None
        };
        // Create a semaphore to assign tasks and collect results through. We'll pre-fill it
        // with nils to signal that all slots are available.
        let threads = thread::available_parallelism().map_or(1, |n| n.get());
        let (res_tx, res_rx) = sync_channel::<Option<Error>>(threads);
        for _ in 0..threads {
            res_tx.send(None).unwrap(); // fill the semaphore
        }
        let mut in_tx = Some(in_tx);

        // stop: terminates the generation, waits for all the workers and collects the result
        let stop = |in_tx: &mut Option<std::sync::mpsc::SyncSender<TrieKv>>, fail: Option<Error>| -> Result<Hash> {
            let mut fail = fail;
            in_tx.take(); // close(in)
            let result = out_rx.recv().unwrap_or(Hash::ZERO);
            for _ in 0..threads {
                if let Some(err) = res_rx.recv().unwrap() {
                    if fail.is_none() {
                        fail = Some(err);
                    }
                }
            }
            let _ = stop_log_tx.try_send(fail.is_none());
            match fail {
                None => Ok(result),
                Some(e) => Err(e),
            }
        };
        let mut logged = Instant::now();
        let mut processed = 0u64;
        // Start to feed leaves
        while it.next() {
            let leaf: TrieKv;
            if account == Hash::ZERO {
                // Fetch the next account and process it concurrently
                let full_data: Vec<u8>;
                match &mut it {
                    LeafIter::Account(ai) => {
                        let blob = ai.account().unwrap_or_default();
                        match leaf_callback {
                            None => match full_account_rlp(&blob) {
                                Ok(d) => full_data = d,
                                Err(e) => {
                                    let r = stop(&mut in_tx, Some(Error::from(e)));
                                    return r;
                                }
                            },
                            Some(cb) => {
                                // Wait until the semaphore allows us to continue, aborting if
                                // a sub-task failed
                                if let Some(err) = res_rx.recv().unwrap() {
                                    res_tx.send(None).unwrap(); // stop will drain the results, add a noop back for this error we just consumed
                                    let r = stop(&mut in_tx, Some(err));
                                    return r;
                                }
                                // Fetch the next account and process it concurrently
                                let acct = match full_account(&blob) {
                                    Ok(a) => a,
                                    Err(e) => {
                                        let r = stop(&mut in_tx, Some(Error::from(e)));
                                        return r;
                                    }
                                };
                                let hash = ai.hash();
                                let db3 = db.clone();
                                let stats3 = stats.clone();
                                let res_tx3 = res_tx.clone();
                                let acct3 = acct.clone();
                                scope.spawn(move || {
                                    let stat = stats3.unwrap_or_else(|| Arc::new(GenerateStats::new()));
                                    let code_hash = Hash::from_slice(&acct3.code_hash);
                                    let subroot = match cb(db3.as_ref(), &hash, &code_hash, &stat) {
                                        Ok(r) => r,
                                        Err(e) => {
                                            let _ = res_tx3.send(Some(e));
                                            return;
                                        }
                                    };
                                    if acct3.root[..] != subroot.0[..] {
                                        let _ = res_tx3.send(Some(Error::Other(format!(
                                            "invalid subroot(path {}), want {}, have {}",
                                            hex(&hash.0),
                                            hex(&acct3.root),
                                            hex(&subroot.0)
                                        ))));
                                        return;
                                    }
                                    let _ = res_tx3.send(None);
                                });
                                full_data = quorum_rlp::encode(&acct);
                            }
                        }
                    }
                    LeafIter::Storage(_) => panic!("interface conversion: not an AccountIterator"),
                }
                leaf = TrieKv { key: it.hash(), value: full_data };
            } else {
                let value = match &mut it {
                    LeafIter::Storage(si) => si.slot().unwrap_or_default(),
                    LeafIter::Account(_) => panic!("interface conversion: not a StorageIterator"),
                };
                leaf = TrieKv { key: it.hash(), value };
            }
            if let Some(tx) = &in_tx {
                let _ = tx.send(leaf);
            }
            processed += 1;
            if logged.elapsed() > Duration::from_secs(3) {
                if let Some(stats) = &stats {
                    if account == Hash::ZERO {
                        stats.progress_accounts(&it.hash(), processed);
                    } else {
                        stats.progress_contract(&account, &it.hash(), processed);
                    }
                    logged = Instant::now();
                    processed = 0;
                }
            }
        }
        // Commit the last part statistic.
        if processed > 0 {
            if let Some(stats) = &stats {
                if account == Hash::ZERO {
                    stats.finish_accounts(processed);
                } else {
                    stats.finish_contract(&account, processed);
                }
            }
        }
        let r = stop(&mut in_tx, None);
        let _ = reporter.map(|h| h.join());
        r
    })
}

