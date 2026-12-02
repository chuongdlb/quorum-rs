//! Port of `core/rawdb/database.go`: database wrappers (with and without freezer), the
//! constructors and `InspectDatabase`.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use quorum_common::Hash;

use super::accessors_chain::{bytes_to_hash, read_head_header_hash, read_header_number};
use super::freezer::{err_not_supported, Freezer, ERR_READ_ONLY};
use super::schema::*;
use crate::error::{Error, Result};
use crate::leveldb::LevelDb;
use crate::memorydb::MemoryDb;
use crate::{
    AncientReader, AncientWriter, Batch, Batcher, Closer, Compacter, Database, DbIterator, Iteratee,
    KeyValueReader, KeyValueStore, KeyValueWriter, Stater,
};

macro_rules! delegate_kv {
    ($ty:ty, $field:ident) => {
        impl KeyValueReader for $ty {
            fn has(&self, key: &[u8]) -> Result<bool> {
                self.$field.has(key)
            }
            fn get(&self, key: &[u8]) -> Result<Vec<u8>> {
                self.$field.get(key)
            }
        }
        impl KeyValueWriter for $ty {
            fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
                self.$field.put(key, value)
            }
            fn delete(&self, key: &[u8]) -> Result<()> {
                self.$field.delete(key)
            }
        }
        impl Batcher for $ty {
            fn new_batch(&self) -> Box<dyn Batch> {
                self.$field.new_batch()
            }
        }
        impl Iteratee for $ty {
            fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator> {
                self.$field.new_iterator(prefix, start)
            }
        }
        impl Stater for $ty {
            fn stat(&self, property: &str) -> Result<String> {
                self.$field.stat(property)
            }
        }
        impl Compacter for $ty {
            fn compact(&self, start: &[u8], limit: &[u8]) -> Result<()> {
                self.$field.compact(start, limit)
            }
        }
    };
}

/// Go `freezerdb`: a database wrapper that enabled freezer data retrievals.
pub struct FreezerDb {
    kv: Arc<dyn KeyValueStore>,
    ancient: Arc<Freezer>,
}

delegate_kv!(FreezerDb, kv);

impl AncientReader for FreezerDb {
    fn has_ancient(&self, kind: &str, number: u64) -> Result<bool> {
        self.ancient.has_ancient(kind, number)
    }
    fn ancient(&self, kind: &str, number: u64) -> Result<Vec<u8>> {
        self.ancient.ancient(kind, number)
    }
    fn ancients(&self) -> Result<u64> {
        self.ancient.ancients()
    }
    fn ancient_size(&self, kind: &str) -> Result<u64> {
        self.ancient.ancient_size(kind)
    }
}

impl AncientWriter for FreezerDb {
    fn append_ancient(&self, number: u64, hash: &[u8], header: &[u8], body: &[u8], receipt: &[u8], td: &[u8]) -> Result<()> {
        self.ancient.append_ancient(number, hash, header, body, receipt, td)
    }
    fn truncate_ancients(&self, n: u64) -> Result<()> {
        self.ancient.truncate_ancients(n)
    }
    fn sync(&self) -> Result<()> {
        AncientWriter::sync(&*self.ancient)
    }
}

impl Closer for FreezerDb {
    /// Closes both the slow ancient tables and the fast key-value store.
    fn close(&self) -> Result<()> {
        let mut errs = Vec::new();
        if let Err(e) = self.ancient.close() {
            errs.push(e.to_string());
        }
        if let Err(e) = self.kv.close() {
            errs.push(e.to_string());
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(Error::Other(format!("[{}]", errs.join(" "))))
        }
    }
}

impl FreezerDb {
    /// Go `freezerdb.Freeze`: a helper used for external testing to trigger and block until a
    /// freeze cycle completes, without waiting for the automatic background run.
    pub fn freeze(&self, threshold: u64) -> Result<()> {
        if self.ancient.is_readonly() {
            return Err(Error::Static(ERR_READ_ONLY));
        }
        self.ancient.freeze_with_threshold(threshold)
    }

    /// The underlying freezer.
    pub fn freezer(&self) -> &Arc<Freezer> {
        &self.ancient
    }
}

/// Go `nofreezedb`: a database wrapper that disables freezer data retrievals.
pub struct NoFreezeDb {
    kv: Arc<dyn KeyValueStore>,
}

delegate_kv!(NoFreezeDb, kv);

impl Closer for NoFreezeDb {
    fn close(&self) -> Result<()> {
        self.kv.close()
    }
}

impl AncientReader for NoFreezeDb {
    fn has_ancient(&self, _kind: &str, _number: u64) -> Result<bool> {
        Err(err_not_supported())
    }
    fn ancient(&self, _kind: &str, _number: u64) -> Result<Vec<u8>> {
        Err(err_not_supported())
    }
    fn ancients(&self) -> Result<u64> {
        Err(err_not_supported())
    }
    fn ancient_size(&self, _kind: &str) -> Result<u64> {
        Err(err_not_supported())
    }
}

impl AncientWriter for NoFreezeDb {
    fn append_ancient(&self, _n: u64, _hash: &[u8], _header: &[u8], _body: &[u8], _receipt: &[u8], _td: &[u8]) -> Result<()> {
        Err(err_not_supported())
    }
    fn truncate_ancients(&self, _n: u64) -> Result<()> {
        Err(err_not_supported())
    }
    fn sync(&self) -> Result<()> {
        Err(err_not_supported())
    }
}

/// Go `NewDatabase`: creates a high level database on top of a given key-value data store
/// without a freezer moving immutable chain segments into cold storage.
pub fn new_database(db: Arc<dyn KeyValueStore>) -> Arc<dyn Database> {
    Arc::new(NoFreezeDb { kv: db })
}

/// Go `NewDatabaseWithFreezer`: creates a high level database on top of a given key-value
/// data store with a freezer moving immutable chain segments into cold storage.
pub fn new_database_with_freezer(
    db: Arc<dyn KeyValueStore>,
    freezer: impl AsRef<Path>,
    namespace: &str,
    readonly: bool,
) -> Result<Arc<FreezerDb>> {
    // Create the idle freezer instance
    let frdb = Arc::new(Freezer::new(freezer, namespace, readonly)?);
    // Since the freezer can be stored separately from the user's key-value database, there's
    // a fairly high probability that the user requests invalid combinations of the freezer
    // and database. Ensure that we don't shoot ourselves in the foot by serving up
    // conflicting data, leading to both datastores getting corrupted.
    //
    //   - If both the freezer and key-value store is empty (no genesis), we just initialized
    //     a new empty freezer, so everything's fine.
    //   - If the key-value store is empty, but the freezer is not, we need to make sure the
    //     user's genesis matches the freezer. That will be checked in the blockchain, since
    //     we don't have the genesis block here (nor should we at this point care, the
    //     key-value/freezer combo is valid).
    //   - If neither the key-value store nor the freezer is empty, cross validate the genesis
    //     hashes to make sure they are compatible. If they are, also ensure that there's no
    //     gap between the freezer and sunsequently leveldb.
    //   - If the key-value store is not empty, but the freezer is we might just be upgrading
    //     to the freezer release, or we might have had a small chain and not frozen anything
    //     yet. Ensure that no blocks are missing yet from the key-value store, since that
    //     would mean we already had an old freezer.
    let kvgenesis = db.get(&header_hash_key(0)).unwrap_or_default();
    if !kvgenesis.is_empty() {
        let frozen = frdb.ancients().unwrap_or(0);
        if frozen > 0 {
            // If the freezer already contains something, ensure that the genesis blocks match,
            // otherwise we might mix up freezers across chains and destroy both the freezer
            // and the key-value store.
            let frgenesis = match frdb.ancient(FREEZER_HASH_TABLE, 0) {
                Ok(g) => g,
                Err(e) => {
                    let _ = frdb.close();
                    return Err(Error::Other(format!("failed to retrieve genesis from ancient {e}")));
                }
            };
            if kvgenesis != frgenesis {
                let _ = frdb.close();
                return Err(Error::Other(format!(
                    "genesis mismatch: 0x{} (leveldb) != 0x{} (ancients)",
                    hex_encode(&kvgenesis),
                    hex_encode(&frgenesis)
                )));
            }
            // Key-value store and freezer belong to the same network. Ensure that they are
            // contiguous, otherwise we might end up with a non-functional freezer.
            if db.get(&header_hash_key(frozen)).unwrap_or_default().is_empty() {
                // Subsequent header after the freezer limit is missing from the database.
                // Reject startup is the database has a more recent head.
                let head = read_head_header_hash(&*db);
                // Go dereferences the returned pointer here (a nil head number panics)
                let head_number = read_header_number(&*db, &head).expect("head header number missing");
                if head_number > frozen - 1 {
                    let _ = frdb.close();
                    return Err(Error::Other(format!("gap (#{frozen}) in the chain between ancients and leveldb")));
                }
                // Database contains only older data than the freezer, this happens if the
                // state was wiped and reinited from an existing freezer.
            }
            // Otherwise, key-value store continues where the freezer left off, all is fine.
            // We might have duplicate blocks (crash after freezer write but before key-value
            // store deletion, but that's fine).
        } else {
            // If the freezer is empty, ensure nothing was moved yet from the key-value store,
            // otherwise we'll end up missing data. We check block #1 to decide if we froze
            // anything previously or not, but do take care of databases with only the genesis
            // block.
            if read_head_header_hash(&*db) != bytes_to_hash(&kvgenesis) {
                // Key-value store contains more data than the genesis block, make sure we
                // didn't freeze anything yet.
                if db.get(&header_hash_key(1)).unwrap_or_default().is_empty() {
                    let _ = frdb.close();
                    return Err(Error::other(
                        "ancient chain segments already extracted, please set --datadir.ancient to the correct path",
                    ));
                }
                // Block #1 is still in the database, we're allowed to init a new feezer
            }
            // Otherwise, the head header is still the genesis, we're allowed to init a new feezer.
        }
    }
    // Freezer is consistent with the key-value database, permit combining the two
    if !frdb.is_readonly() {
        let (f, kv) = (frdb.clone(), db.clone());
        std::thread::Builder::new()
            .name("freezer".into())
            .spawn(move || f.freeze(kv))
            .map_err(Error::Io)?;
    }
    Ok(Arc::new(FreezerDb { kv: db, ancient: frdb }))
}

fn hex_encode(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Go `NewMemoryDatabase`: creates an ephemeral in-memory key-value database without a
/// freezer moving immutable chain segments into cold storage.
pub fn new_memory_database() -> Arc<dyn Database> {
    new_database(Arc::new(MemoryDb::new()))
}

/// Go `NewMemoryDatabaseWithCap`.
pub fn new_memory_database_with_cap(size: usize) -> Arc<dyn Database> {
    new_database(Arc::new(MemoryDb::with_cap(size)))
}

/// Go `NewLevelDBDatabase`: creates a persistent key-value database without a freezer
/// moving immutable chain segments into cold storage.
pub fn new_level_db_database(
    file: impl AsRef<Path>,
    cache: usize,
    handles: usize,
    namespace: &str,
    readonly: bool,
) -> Result<Arc<dyn Database>> {
    let db = LevelDb::new(file, cache, handles, namespace, readonly)?;
    Ok(new_database(Arc::new(db)))
}

/// Go `NewLevelDBDatabaseWithFreezer`: creates a persistent key-value database with a
/// freezer moving immutable chain segments into cold storage.
pub fn new_level_db_database_with_freezer(
    file: impl AsRef<Path>,
    cache: usize,
    handles: usize,
    freezer: impl AsRef<Path>,
    namespace: &str,
    readonly: bool,
) -> Result<Arc<FreezerDb>> {
    let kvdb: Arc<dyn KeyValueStore> = Arc::new(LevelDb::new(file, cache, handles, namespace, readonly)?);
    match new_database_with_freezer(kvdb.clone(), freezer, namespace, readonly) {
        Ok(db) => Ok(db),
        Err(e) => {
            let _ = kvdb.close();
            Err(e)
        }
    }
}

/// Go `common.StorageSize` formatting.
pub fn storage_size_string(s: f64) -> String {
    if s > 1099511627776.0 {
        format!("{:.2} TiB", s / 1099511627776.0)
    } else if s > 1073741824.0 {
        format!("{:.2} GiB", s / 1073741824.0)
    } else if s > 1048576.0 {
        format!("{:.2} MiB", s / 1048576.0)
    } else if s > 1024.0 {
        format!("{:.2} KiB", s / 1024.0)
    } else {
        format!("{:.2} B", s)
    }
}

#[derive(Default)]
struct Stat {
    size: f64,
    count: u64,
}

impl Stat {
    fn add(&mut self, size: f64) {
        self.size += size;
        self.count += 1;
    }
    fn size_str(&self) -> String {
        storage_size_string(self.size)
    }
    fn count_str(&self) -> String {
        self.count.to_string()
    }
}

/// Go `InspectDatabase`: traverses the entire database and prints the size of all different
/// categories of data to stdout.
pub fn inspect_database(db: &dyn Database, key_prefix: &[u8], key_start: &[u8]) -> Result<()> {
    let mut out = std::io::stdout().lock();
    inspect_database_to(db, key_prefix, key_start, &mut out)
}

/// [`inspect_database`] writing the table to `out`.
pub fn inspect_database_to(db: &dyn Database, key_prefix: &[u8], key_start: &[u8], out: &mut dyn Write) -> Result<()> {
    let mut it = db.new_iterator(key_prefix, key_start);

    let mut count: i64 = 0;
    let start = std::time::Instant::now();
    let mut logged = std::time::Instant::now();

    // Key-value store statistics
    let (mut headers, mut bodies, mut receipts, mut tds) =
        (Stat::default(), Stat::default(), Stat::default(), Stat::default());
    let (mut num_hash_pairings, mut hash_num_pairings, mut tries, mut codes) =
        (Stat::default(), Stat::default(), Stat::default(), Stat::default());
    let (mut tx_lookups, mut account_snaps, mut storage_snaps, mut preimages) =
        (Stat::default(), Stat::default(), Stat::default(), Stat::default());
    let (mut bloom_bits, mut clique_snaps) = (Stat::default(), Stat::default());
    // Les statistic
    let (mut cht_trie_nodes, mut bloom_trie_nodes) = (Stat::default(), Stat::default());
    // Meta- and unaccounted data
    let (mut metadata, mut unaccounted, mut shutdown_info) = (Stat::default(), Stat::default(), Stat::default());
    // Totals
    let mut total = 0f64;

    const HASH_LENGTH: usize = 32;
    let meta_keys: [&[u8]; 15] = [
        DATABASE_VERSION_KEY,
        HEAD_HEADER_KEY,
        HEAD_BLOCK_KEY,
        HEAD_FAST_BLOCK_KEY,
        LAST_PIVOT_KEY,
        FAST_TRIE_PROGRESS_KEY,
        SNAPSHOT_DISABLED_KEY,
        SNAPSHOT_ROOT_KEY,
        SNAPSHOT_JOURNAL_KEY,
        SNAPSHOT_GENERATOR_KEY,
        SNAPSHOT_RECOVERY_KEY,
        TX_INDEX_TAIL_KEY,
        FAST_TX_LOOKUP_LIMIT_KEY,
        UNCLEAN_SHUTDOWN_KEY,
        BAD_BLOCK_KEY,
    ];

    // Inspect key-value database first.
    while it.next() {
        let key = it.key();
        let size = (key.len() + it.value().len()) as f64;
        total += size;
        let hp = |p: &[u8]| key.starts_with(p);
        if hp(HEADER_PREFIX) && key.len() == HEADER_PREFIX.len() + 8 + HASH_LENGTH {
            headers.add(size);
        } else if hp(BLOCK_BODY_PREFIX) && key.len() == BLOCK_BODY_PREFIX.len() + 8 + HASH_LENGTH {
            bodies.add(size);
        } else if hp(BLOCK_RECEIPTS_PREFIX) && key.len() == BLOCK_RECEIPTS_PREFIX.len() + 8 + HASH_LENGTH {
            receipts.add(size);
        } else if hp(HEADER_PREFIX) && key.ends_with(HEADER_TD_SUFFIX) {
            tds.add(size);
        } else if hp(HEADER_PREFIX) && key.ends_with(HEADER_HASH_SUFFIX) {
            num_hash_pairings.add(size);
        } else if hp(HEADER_NUMBER_PREFIX) && key.len() == HEADER_NUMBER_PREFIX.len() + HASH_LENGTH {
            hash_num_pairings.add(size);
        } else if key.len() == HASH_LENGTH {
            tries.add(size);
        } else if hp(CODE_PREFIX) && key.len() == CODE_PREFIX.len() + HASH_LENGTH {
            codes.add(size);
        } else if hp(TX_LOOKUP_PREFIX) && key.len() == TX_LOOKUP_PREFIX.len() + HASH_LENGTH {
            tx_lookups.add(size);
        } else if hp(SNAPSHOT_ACCOUNT_PREFIX) && key.len() == SNAPSHOT_ACCOUNT_PREFIX.len() + HASH_LENGTH {
            account_snaps.add(size);
        } else if hp(SNAPSHOT_STORAGE_PREFIX) && key.len() == SNAPSHOT_STORAGE_PREFIX.len() + 2 * HASH_LENGTH {
            storage_snaps.add(size);
        } else if hp(PREIMAGE_PREFIX) && key.len() == PREIMAGE_PREFIX.len() + HASH_LENGTH {
            preimages.add(size);
        } else if hp(BLOOM_BITS_PREFIX) && key.len() == BLOOM_BITS_PREFIX.len() + 10 + HASH_LENGTH {
            bloom_bits.add(size);
        } else if hp(BLOOM_BITS_INDEX_PREFIX) {
            bloom_bits.add(size);
        } else if hp(b"clique-") && key.len() == 7 + HASH_LENGTH {
            clique_snaps.add(size);
        } else if hp(b"cht-") || hp(b"chtIndexV2-") || hp(b"chtRootV2-") {
            // Canonical hash trie
            cht_trie_nodes.add(size);
        } else if hp(b"blt-") || hp(b"bltIndex-") || hp(b"bltRoot-") {
            // Bloomtrie sub
            bloom_trie_nodes.add(size);
        } else if key == UNCLEAN_SHUTDOWN_KEY {
            shutdown_info.add(size);
        } else if meta_keys.contains(&key) {
            metadata.add(size);
        } else {
            unaccounted.add(size);
        }
        count += 1;
        if count % 1000 == 0 && logged.elapsed() > std::time::Duration::from_secs(8) {
            eprintln!("INFO  Inspecting database count={count} elapsed={:?}", start.elapsed());
            logged = std::time::Instant::now();
        }
    }
    it.release();

    // Inspect append-only file store then.
    let mut ancient_sizes = [0f64; 5];
    for (i, category) in [
        FREEZER_HEADER_TABLE,
        FREEZER_BODIES_TABLE,
        FREEZER_RECEIPT_TABLE,
        FREEZER_HASH_TABLE,
        FREEZER_DIFFICULTY_TABLE,
    ]
    .iter()
    .enumerate()
    {
        if let Ok(size) = db.ancient_size(category) {
            ancient_sizes[i] += size as f64;
            total += size as f64;
        }
    }
    // Get number of ancient rows inside the freezer
    let ancients = db.ancients().map(|c| c.to_string()).unwrap_or_else(|_| "0".to_string());
    let [anc_headers, anc_bodies, anc_receipts, anc_hashes, anc_tds] = ancient_sizes.map(storage_size_string);

    // Display the database statistic.
    let row = |a: &str, b: &str, s: &Stat| vec![a.to_string(), b.to_string(), s.size_str(), s.count_str()];
    let stats: Vec<Vec<String>> = vec![
        row("Key-Value store", "Headers", &headers),
        row("Key-Value store", "Bodies", &bodies),
        row("Key-Value store", "Receipt lists", &receipts),
        row("Key-Value store", "Difficulties", &tds),
        row("Key-Value store", "Block number->hash", &num_hash_pairings),
        row("Key-Value store", "Block hash->number", &hash_num_pairings),
        row("Key-Value store", "Transaction index", &tx_lookups),
        row("Key-Value store", "Bloombit index", &bloom_bits),
        row("Key-Value store", "Contract codes", &codes),
        row("Key-Value store", "Trie nodes", &tries),
        row("Key-Value store", "Trie preimages", &preimages),
        row("Key-Value store", "Account snapshot", &account_snaps),
        row("Key-Value store", "Storage snapshot", &storage_snaps),
        row("Key-Value store", "Clique snapshots", &clique_snaps),
        row("Key-Value store", "Singleton metadata", &metadata),
        row("Key-Value store", "Shutdown metadata", &shutdown_info),
        vec!["Ancient store".into(), "Headers".into(), anc_headers, ancients.clone()],
        vec!["Ancient store".into(), "Bodies".into(), anc_bodies, ancients.clone()],
        vec!["Ancient store".into(), "Receipt lists".into(), anc_receipts, ancients.clone()],
        vec!["Ancient store".into(), "Difficulties".into(), anc_tds, ancients.clone()],
        vec!["Ancient store".into(), "Block number->hash".into(), anc_hashes, ancients.clone()],
        row("Light client", "CHT trie nodes", &cht_trie_nodes),
        row("Light client", "Bloom trie nodes", &bloom_trie_nodes),
    ];
    let header = ["Database", "Category", "Size", "Items"];
    let footer = ["".to_string(), "Total".to_string(), storage_size_string(total), " ".to_string()];
    out.write_all(super::tablewriter::render(&header, &footer, &stats).as_bytes())?;

    if unaccounted.size > 0.0 {
        eprintln!(
            "ERROR Database contains unaccounted data size={} count={}",
            storage_size_string(unaccounted.size),
            unaccounted.count
        );
    }
    let _ = Hash::default();
    Ok(())
}
