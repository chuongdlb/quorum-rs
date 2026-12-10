//! Port of `consensus/ethash`: the ethash proof-of-work consensus engine.

mod algorithm;
mod api;
mod consensus;
mod difficulty;
mod meter;
mod mmap;
mod sealer;
mod sizes;

pub use algorithm::*; // includes `seed_hash` (Go `SeedHash`)
pub use api::{api_service, Api, ERR_ETHASH_STOPPED};
pub use consensus::{
    accumulate_rewards, calc_difficulty, calc_difficulty_big, ERR_DANGLING_UNCLE, ERR_DUPLICATE_UNCLE, ERR_INVALID_DIFFICULTY, ERR_INVALID_MIX_DIGEST,
    ERR_INVALID_POW, ERR_OLDER_BLOCK_TIME, ERR_TOO_MANY_UNCLES, ERR_UNCLE_IS_ANCESTOR,
};
pub use consensus::{BYZANTIUM_BLOCK_REWARD, CONSTANTINOPLE_BLOCK_REWARD, FRONTIER_BLOCK_REWARD};
pub use difficulty::*;
pub use sealer::{ERR_INVALID_SEAL_RESULT, ERR_NO_MINING_WORK};
pub use sizes::MAX_EPOCH;

use self::meter::Meter;
use self::mmap::Mmap;
use crate::{Error, Signal};
use quorum_p2p::log;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

/// `ErrInvalidDumpMagic`
pub fn err_invalid_dump_magic() -> Error {
    static E: OnceLock<Error> = OnceLock::new();
    E.get_or_init(|| Error::msg("invalid dump magic")).clone()
}

/// `algorithmRevision` is the data structure version used for file naming.
pub const ALGORITHM_REVISION: u32 = 23;

/// `dumpMagic` is a dataset dump header to sanity check a data dump.
const DUMP_MAGIC: [u32; 2] = [0xbaddcafe, 0xfee1dead];

/// The words of a cache or dataset: heap memory or a memory mapped file (past the magic).
enum Words {
    Heap(Vec<u32>),
    Mapped(Mmap),
}

impl Words {
    fn get(&self) -> &[u32] {
        match self {
            Words::Heap(v) => v,
            Words::Mapped(m) => &m.words()[DUMP_MAGIC.len()..],
        }
    }
}

/// `memoryMap` tries to memory map a file of uint32s for read only access.
fn memory_map(path: &Path, lock: bool) -> Result<Mmap, Error> {
    let file = File::open(path).map_err(Error::other)?;
    let mem = Mmap::map(file, false).map_err(Error::other)?;
    let buffer = mem.words();
    if buffer.len() < DUMP_MAGIC.len() {
        return Err(err_invalid_dump_magic());
    }
    for (i, magic) in DUMP_MAGIC.iter().enumerate() {
        if buffer[i] != *magic {
            return Err(err_invalid_dump_magic());
        }
    }
    if lock {
        mem.lock().map_err(Error::other)?;
    }
    Ok(mem)
}

/// `memoryMapAndGenerate` tries to memory map a temporary file of uint32s for write access,
/// fill it with the data from a generator and then move it into the final path requested.
fn memory_map_and_generate(path: &Path, size: u64, lock: bool, generator: impl FnOnce(&mut [u32])) -> Result<Mmap, Error> {
    // Ensure the data folder exists
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(Error::other)?;
    }
    // Create a huge temporary empty file to fill with data
    let mut rnd = [0u8; 8];
    let _ = getrandom::getrandom(&mut rnd);
    let temp = PathBuf::from(format!("{}.{}", path.display(), u64::from_le_bytes(rnd) >> 1));

    let dump = File::options().read(true).write(true).create(true).truncate(true).open(&temp).map_err(Error::other)?;
    dump.set_len(DUMP_MAGIC.len() as u64 * 4 + size).map_err(Error::other)?;
    // Memory map the file for writing and fill it with the generator
    let mut mem = Mmap::map(dump, true).map_err(Error::other)?;
    let buffer = mem.words_mut();
    buffer[..DUMP_MAGIC.len()].copy_from_slice(&DUMP_MAGIC);
    generator(&mut buffer[DUMP_MAGIC.len()..]);
    drop(mem);
    std::fs::rename(&temp, path).map_err(Error::other)?;
    memory_map(path, lock)
}

/// An LRU of caches or datasets by their last use, keeping at most N of them, plus one
/// 'future item' for (highest seen epoch) + 1.
struct Lru<T> {
    what: &'static str,
    new: fn(u64) -> Arc<T>,
    max_items: usize,
    inner: Mutex<LruInner<T>>,
}

struct LruInner<T> {
    items: Vec<(u64, Arc<T>)>, // least recently used first
    future: u64,
    future_item: Option<Arc<T>>,
}

impl<T> Lru<T> {
    /// `newlru`
    fn new(what: &'static str, max_items: i64, new: fn(u64) -> Arc<T>) -> Lru<T> {
        let max_items = if max_items <= 0 { 1 } else { max_items as usize };
        Lru { what, new, max_items, inner: Mutex::new(LruInner { items: Vec::new(), future: 0, future_item: None }) }
    }

    /// `get` retrieves or creates an item for the given epoch. The first return value is
    /// always valid. The second is set if the lru thinks that an item will be useful in the
    /// near future.
    fn get(&self, epoch: u64) -> (Arc<T>, Option<Arc<T>>) {
        let mut g = self.inner.lock().unwrap();

        // Get or create the item for the requested epoch.
        let item = match g.items.iter().position(|(e, _)| *e == epoch) {
            Some(i) => {
                let it = g.items.remove(i);
                let a = it.1.clone();
                g.items.push(it);
                a
            }
            None => {
                let item = if g.future > 0 && g.future == epoch {
                    g.future_item.clone().expect("future item set with future")
                } else {
                    log::trace(&format!("Requiring new ethash {}", self.what), &[("epoch", epoch.to_string())]);
                    (self.new)(epoch)
                };
                g.items.push((epoch, item.clone()));
                if g.items.len() > self.max_items {
                    let (old, _) = g.items.remove(0);
                    log::trace(&format!("Evicted ethash {}", self.what), &[("epoch", old.to_string())]);
                }
                item
            }
        };
        // Update the 'future item' if epoch is larger than previously seen.
        let mut future = None;
        if epoch < (MAX_EPOCH as u64) - 1 && g.future < epoch + 1 {
            log::trace(&format!("Requiring new future ethash {}", self.what), &[("epoch", (epoch + 1).to_string())]);
            let f = (self.new)(epoch + 1);
            g.future = epoch + 1;
            g.future_item = Some(f.clone());
            future = Some(f);
        }
        (item, future)
    }
}

/// `cache` wraps an ethash cache with some metadata to allow easier concurrent use.
pub(crate) struct Cache {
    epoch: u64,
    words: OnceLock<Words>,
}

impl Cache {
    fn new(epoch: u64) -> Arc<Cache> {
        Arc::new(Cache { epoch, words: OnceLock::new() })
    }

    /// The cache content; only valid after `generate`.
    pub(crate) fn words(&self) -> &[u32] {
        self.words.get().map(|w| w.get()).unwrap_or(&[])
    }

    /// `generate` ensures that the cache content is generated before use.
    fn generate(&self, dir: &str, limit: i64, lock: bool, test: bool) {
        self.words.get_or_init(|| {
            let mut size = cache_size(self.epoch * EPOCH_LENGTH + 1);
            let seed = seed_hash(self.epoch * EPOCH_LENGTH + 1);
            if test {
                size = 1024;
            }
            // If we don't store anything on disk, generate and return.
            if dir.is_empty() {
                let mut c = vec![0u32; (size / 4) as usize];
                generate_cache(&mut c, self.epoch, &seed);
                return Words::Heap(c);
            }
            // Disk storage is needed, this will get fancy
            let endian = if !is_little_endian() { ".be" } else { "" };
            let path = Path::new(dir).join(format!("cache-R{}-{}{}", ALGORITHM_REVISION, hex8(&seed), endian));

            // Try to load the file from disk and memory map it
            match memory_map(&path, lock) {
                Ok(m) => {
                    log::debug("Loaded old ethash cache from disk", &[("epoch", self.epoch.to_string())]);
                    return Words::Mapped(m);
                }
                Err(e) => log::debug("Failed to load old ethash cache", &[("epoch", self.epoch.to_string()), ("err", e.to_string())]),
            }
            // No previous cache available, create a new cache file to fill
            let res = match memory_map_and_generate(&path, size, lock, |buffer| generate_cache(buffer, self.epoch, &seed)) {
                Ok(m) => Words::Mapped(m),
                Err(e) => {
                    log::error("Failed to generate mapped ethash cache", &[("epoch", self.epoch.to_string()), ("err", e.to_string())]);
                    let mut c = vec![0u32; (size / 4) as usize];
                    generate_cache(&mut c, self.epoch, &seed);
                    Words::Heap(c)
                }
            };
            // Iterate over all previous instances and delete old ones
            let mut ep = self.epoch as i64 - limit;
            while ep >= 0 {
                let seed = seed_hash(ep as u64 * EPOCH_LENGTH + 1);
                let path = Path::new(dir).join(format!("cache-R{}-{}{}", ALGORITHM_REVISION, hex8(&seed), endian));
                let _ = std::fs::remove_file(path);
                ep -= 1;
            }
            res
        });
    }
}

/// The first eight bytes of a seed as `%x` (Go `seed[:8]`).
fn hex8(seed: &[u8]) -> String {
    seed[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// `dataset` wraps an ethash dataset with some metadata to allow easier concurrent use.
pub(crate) struct Dataset {
    epoch: u64,
    words: OnceLock<Words>,
    done: AtomicBool, // determines generation status
}

impl Dataset {
    fn new(epoch: u64) -> Arc<Dataset> {
        Arc::new(Dataset { epoch, words: OnceLock::new(), done: AtomicBool::new(false) })
    }

    pub(crate) fn words(&self) -> &[u32] {
        self.words.get().map(|w| w.get()).unwrap_or(&[])
    }

    /// `generate` ensures that the dataset content is generated before use.
    fn generate(&self, dir: &str, limit: i64, lock: bool, test: bool) {
        self.words.get_or_init(|| {
            let res = self.generate_inner(dir, limit, lock, test);
            // Mark the dataset generated after we're done. This is needed for remote
            self.done.store(true, Ordering::SeqCst);
            res
        });
    }

    fn generate_inner(&self, dir: &str, limit: i64, lock: bool, test: bool) -> Words {
        let mut csize = cache_size(self.epoch * EPOCH_LENGTH + 1);
        let mut dsize = dataset_size(self.epoch * EPOCH_LENGTH + 1);
        let seed = seed_hash(self.epoch * EPOCH_LENGTH + 1);
        if test {
            csize = 1024;
            dsize = 32 * 1024;
        }
        // If we don't store anything on disk, generate and return
        if dir.is_empty() {
            let mut cache = vec![0u32; (csize / 4) as usize];
            generate_cache(&mut cache, self.epoch, &seed);

            let mut ds = vec![0u32; (dsize / 4) as usize];
            generate_dataset(&mut ds, self.epoch, &cache);
            return Words::Heap(ds);
        }
        // Disk storage is needed, this will get fancy
        let endian = if !is_little_endian() { ".be" } else { "" };
        let path = Path::new(dir).join(format!("full-R{}-{}{}", ALGORITHM_REVISION, hex8(&seed), endian));

        // Try to load the file from disk and memory map it
        match memory_map(&path, lock) {
            Ok(m) => {
                log::debug("Loaded old ethash dataset from disk", &[("epoch", self.epoch.to_string())]);
                return Words::Mapped(m);
            }
            Err(e) => log::debug("Failed to load old ethash dataset", &[("epoch", self.epoch.to_string()), ("err", e.to_string())]),
        }
        // No previous dataset available, create a new dataset file to fill
        let mut cache = vec![0u32; (csize / 4) as usize];
        generate_cache(&mut cache, self.epoch, &seed);

        let res = match memory_map_and_generate(&path, dsize, lock, |buffer| generate_dataset(buffer, self.epoch, &cache)) {
            Ok(m) => Words::Mapped(m),
            Err(e) => {
                log::error("Failed to generate mapped ethash dataset", &[("epoch", self.epoch.to_string()), ("err", e.to_string())]);
                // Go allocates `dsize/2` words here (twice the dataset size); kept as is.
                let mut ds = vec![0u32; (dsize / 2) as usize];
                generate_dataset(&mut ds, self.epoch, &cache);
                Words::Heap(ds)
            }
        };
        // Iterate over all previous instances and delete old ones
        let mut ep = self.epoch as i64 - limit;
        while ep >= 0 {
            let seed = seed_hash(ep as u64 * EPOCH_LENGTH + 1);
            let path = Path::new(dir).join(format!("full-R{}-{}{}", ALGORITHM_REVISION, hex8(&seed), endian));
            let _ = std::fs::remove_file(path);
            ep -= 1;
        }
        res
    }

    /// `generated` returns whether this particular dataset finished generating already or
    /// not (it may not have been started at all). This is useful for remote miners to default
    /// to verification caches instead of blocking on DAG generations.
    pub(crate) fn generated(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }
}

/// `MakeCache` generates a new ethash cache and optionally stores it to disk.
pub fn make_cache(block: u64, dir: &str) {
    let c = Cache { epoch: block / EPOCH_LENGTH, words: OnceLock::new() };
    c.generate(dir, i32::MAX as i64, false, false);
}

/// `MakeDataset` generates a new ethash dataset and optionally stores it to disk.
pub fn make_dataset(block: u64, dir: &str) {
    let d = Dataset { epoch: block / EPOCH_LENGTH, words: OnceLock::new(), done: AtomicBool::new(false) };
    d.generate(dir, i32::MAX as i64, false, false);
}

/// Mode defines the type and amount of PoW verification an ethash engine makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Normal,
    Shared,
    Test,
    Fake,
    FullFake,
}

/// Config are the configuration parameters of the ethash.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub cache_dir: String,
    pub caches_in_mem: i64,
    pub caches_on_disk: i64,
    pub caches_lock_mmap: bool,
    pub dataset_dir: String,
    pub datasets_in_mem: i64,
    pub datasets_on_disk: i64,
    pub datasets_lock_mmap: bool,
    pub pow_mode: Mode,

    /// When set, notifications sent by the remote sealer will be block header JSON objects
    /// instead of work package arrays.
    pub notify_full: bool,
}

/// Ethash is a consensus engine based on proof-of-work implementing the ethash algorithm.
pub struct Ethash {
    pub(crate) config: Config,

    caches: Lru<Cache>,     // In memory caches to avoid regenerating too often
    datasets: Lru<Dataset>, // In memory datasets to avoid regenerating too often

    // Mining related fields
    pub(crate) rng: Mutex<Option<sealer::NonceRng>>, // Properly seeded random source for nonces
    pub(crate) lock: Mutex<i64>,                      // Ensures thread safety for the mining thread count; guards `threads`
    pub(crate) update: Mutex<Vec<(u64, Sender<sealer::SealEvent>)>>, // Notification channels to update mining parameters
    pub(crate) hashrate: Arc<Meter>,                  // Meter tracking the average hashrate
    pub(crate) remote: Option<sealer::RemoteSealer>,

    // The fields below are hooks for testing
    pub(crate) shared: Option<Arc<Ethash>>, // Shared PoW verifier to avoid cache regeneration
    pub(crate) fake_fail: u64,              // Block number which fails PoW check even in fake mode
    pub(crate) fake_delay: Duration,        // Time delay to sleep for before returning from verify

    pub(crate) me: Weak<Ethash>,
    close_once: std::sync::Once,
}

static SHARED_ETHASH: OnceLock<Arc<Ethash>> = OnceLock::new();

/// `sharedEthash` is a full instance that can be shared between multiple users.
fn shared_ethash() -> Arc<Ethash> {
    SHARED_ETHASH
        .get_or_init(|| Ethash::new(Config { pow_mode: Mode::Normal, caches_in_mem: 3, datasets_in_mem: 1, ..Default::default() }, Vec::new(), false))
        .clone()
}

impl Ethash {
    fn build(config: Config, shared: Option<Arc<Ethash>>, fake_fail: u64, fake_delay: Duration, remote_args: Option<(Vec<String>, bool)>) -> Arc<Ethash> {
        Arc::new_cyclic(|me| {
            let remote = remote_args.map(|(urls, noverify)| sealer::start_remote_sealer(me.clone(), urls, noverify, config.notify_full));
            Ethash {
                caches: Lru::new("cache", config.caches_in_mem, Cache::new),
                datasets: Lru::new("dataset", config.datasets_in_mem, Dataset::new),
                rng: Mutex::new(None),
                lock: Mutex::new(0),
                update: Mutex::new(Vec::new()),
                hashrate: Arc::new(Meter::new()),
                remote,
                shared,
                fake_fail,
                fake_delay,
                me: me.clone(),
                close_once: std::sync::Once::new(),
                config,
            }
        })
    }

    /// `New` creates a full sized ethash PoW scheme and starts a background thread for remote
    /// mining, also optionally notifying a batch of remote services of new work packages.
    pub fn new(mut config: Config, notify: Vec<String>, noverify: bool) -> Arc<Ethash> {
        if config.caches_in_mem <= 0 {
            log::warn("One ethash cache must always be in memory", &[("requested", config.caches_in_mem.to_string())]);
            config.caches_in_mem = 1;
        }
        if !config.cache_dir.is_empty() && config.caches_on_disk > 0 {
            log::info("Disk storage enabled for ethash caches", &[("dir", config.cache_dir.clone()), ("count", config.caches_on_disk.to_string())]);
        }
        if !config.dataset_dir.is_empty() && config.datasets_on_disk > 0 {
            log::info("Disk storage enabled for ethash DAGs", &[("dir", config.dataset_dir.clone()), ("count", config.datasets_on_disk.to_string())]);
        }
        let shared = if config.pow_mode == Mode::Shared { Some(shared_ethash()) } else { None };
        Ethash::build(config, shared, 0, Duration::ZERO, Some((notify, noverify)))
    }

    /// `NewTester` creates a small sized ethash PoW scheme useful only for testing purposes.
    pub fn new_tester(notify: Vec<String>, noverify: bool) -> Arc<Ethash> {
        Ethash::new(Config { pow_mode: Mode::Test, ..Default::default() }, notify, noverify)
    }

    /// `NewFaker` creates a ethash consensus engine with a fake PoW scheme that accepts all
    /// blocks' seal as valid, though they still have to conform to the Ethereum consensus
    /// rules.
    pub fn new_faker() -> Arc<Ethash> {
        Ethash::build(Config { pow_mode: Mode::Fake, ..Default::default() }, None, 0, Duration::ZERO, None)
    }

    /// `NewFakeFailer` creates a ethash consensus engine with a fake PoW scheme that accepts
    /// all blocks as valid apart from the single one specified, though they still have to
    /// conform to the Ethereum consensus rules.
    pub fn new_fake_failer(fail: u64) -> Arc<Ethash> {
        Ethash::build(Config { pow_mode: Mode::Fake, ..Default::default() }, None, fail, Duration::ZERO, None)
    }

    /// `NewFakeDelayer` creates a ethash consensus engine with a fake PoW scheme that accepts
    /// all blocks as valid, but delays verifications by some time, though they still have to
    /// conform to the Ethereum consensus rules.
    pub fn new_fake_delayer(delay: Duration) -> Arc<Ethash> {
        Ethash::build(Config { pow_mode: Mode::Fake, ..Default::default() }, None, 0, delay, None)
    }

    /// `NewFullFaker` creates an ethash consensus engine with a full fake scheme that accepts
    /// all blocks as valid, without checking any consensus rules whatsoever.
    pub fn new_full_faker() -> Arc<Ethash> {
        Ethash::build(Config { pow_mode: Mode::FullFake, ..Default::default() }, None, 0, Duration::ZERO, None)
    }

    /// `NewShared` creates a full sized ethash PoW shared between all requesters running in
    /// the same process.
    pub fn new_shared() -> Arc<Ethash> {
        Ethash::build(Config::default(), Some(shared_ethash()), 0, Duration::ZERO, None)
    }

    /// `Close` notifies all backend threads to exit.
    pub fn close_engine(&self) {
        self.close_once.call_once(|| {
            // Short circuit if the exit channel is not allocated.
            if let Some(r) = &self.remote {
                r.close();
            }
        });
    }

    /// `cache` tries to retrieve a verification cache for the specified block number by first
    /// checking against a list of in-memory caches, then against caches stored on disk, and
    /// finally generating one if none can be found.
    pub(crate) fn cache(&self, block: u64) -> Arc<Cache> {
        let epoch = block / EPOCH_LENGTH;
        let (current, future) = self.caches.get(epoch);

        let (dir, limit, lock, test) = (self.config.cache_dir.clone(), self.config.caches_on_disk, self.config.caches_lock_mmap, self.config.pow_mode == Mode::Test);
        // Wait for generation finish.
        current.generate(&dir, limit, lock, test);

        // If we need a new future cache, now's a good time to regenerate it.
        if let Some(future) = future {
            std::thread::spawn(move || future.generate(&dir, limit, lock, test));
        }
        current
    }

    /// `dataset` tries to retrieve a mining dataset for the specified block number by first
    /// checking against a list of in-memory datasets, then against DAGs stored on disk, and
    /// finally generating one if none can be found.
    ///
    /// If async is specified, not only the future but the current DAG is also generated on a
    /// background thread.
    pub(crate) fn dataset(&self, block: u64, async_: bool) -> Arc<Dataset> {
        // Retrieve the requested ethash dataset
        let epoch = block / EPOCH_LENGTH;
        let (current, future) = self.datasets.get(epoch);
        let (dir, limit, lock, test) = (self.config.dataset_dir.clone(), self.config.datasets_on_disk, self.config.datasets_lock_mmap, self.config.pow_mode == Mode::Test);

        // If async is specified, generate everything in a background thread
        if async_ && !current.generated() {
            let cur = current.clone();
            std::thread::spawn(move || {
                cur.generate(&dir, limit, lock, test);
                if let Some(future) = future {
                    future.generate(&dir, limit, lock, test);
                }
            });
        } else {
            // Either blocking generation was requested, or already done
            current.generate(&dir, limit, lock, test);
            if let Some(future) = future {
                std::thread::spawn(move || future.generate(&dir, limit, lock, test));
            }
        }
        current
    }

    /// `Threads` returns the number of mining threads currently enabled. This doesn't
    /// necessarily mean that mining is running!
    pub fn threads(&self) -> i64 {
        *self.lock.lock().unwrap()
    }

    /// `SetThreads` updates the number of mining threads currently enabled. Calling this
    /// method does not start mining, only sets the thread count. If zero is specified, the
    /// miner will use all cores of the machine. Setting a thread count below zero is allowed
    /// and will cause the miner to idle, without any work being done.
    pub fn set_threads(&self, threads: i64) {
        // If we're running a shared PoW, set the thread count on that instead
        if let Some(s) = &self.shared {
            s.set_threads(threads);
            return;
        }
        let mut g = self.lock.lock().unwrap();
        // Update the threads and ping any running seal to pull in any changes
        *g = threads;
        let mut subs = self.update.lock().unwrap();
        // `select { case ethash.update <- struct{}{}: default: }`: one waiting seal is pinged
        while !subs.is_empty() {
            let (_, s) = subs.remove(0);
            if s.send(sealer::SealEvent::Update).is_ok() {
                break;
            }
        }
    }

    /// `Hashrate` implements PoW, returning the measured rate of the search invocations per
    /// second over the last minute. Note the returned hashrate includes local hashrate, but
    /// also includes the total hashrate of all remote miner.
    pub fn hashrate(&self) -> f64 {
        // Short circuit if we are run the ethash in normal/test mode.
        if self.config.pow_mode != Mode::Normal && self.config.pow_mode != Mode::Test {
            return self.hashrate.rate1();
        }
        let remote = match &self.remote {
            Some(r) => r,
            None => return self.hashrate.rate1(),
        };
        match remote.fetch_rate() {
            // Gather total submitted hash rate of remote sealers.
            Some(total) => self.hashrate.rate1() + total as f64,
            // Return local hashrate only if ethash is stopped.
            None => self.hashrate.rate1(),
        }
    }

    /// `verifySeal(nil, header, false)` for the interop tests (the Go method is unexported).
    #[doc(hidden)]
    pub fn verify_seal_for_test(&self, header: &quorum_types::Header) -> Result<(), Error> {
        self.verify_seal(None, header, false)
    }

    /// The `stop` signal of the remote sealer (closed once it exited).
    pub fn remote_exited(&self) -> Option<Signal> {
        self.remote.as_ref().map(|r| r.exit_ch())
    }
}

impl Drop for Ethash {
    fn drop(&mut self) {
        if let Some(r) = &self.remote {
            r.request_exit();
        }
    }
}

#[cfg(test)]
mod algorithm_tests;
#[cfg(test)]
mod tests;
