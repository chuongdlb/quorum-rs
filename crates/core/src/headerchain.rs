//! Port of `core/headerchain.go`.

use crate::blocks::is_bad_hash;
use crate::error::Error;
use crate::lru::Lru;
use quorum_common::{Hash, U256};
use quorum_consensus::{ChainHeaderReader, Engine, Signal};
use quorum_ethdb::{rawdb, Database, KeyValueWriter};
use quorum_params::ChainConfig;
use quorum_types::{copy_header, Header};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

pub const HEADER_CACHE_LIMIT: usize = 512;
pub const TD_CACHE_LIMIT: usize = 1024;
pub const NUMBER_CACHE_LIMIT: usize = 2048;

/// WriteStatus status of write
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteStatus {
    NonStatTy = 0,
    CanonStatTy = 1,
    SideStatTy = 2,
}

/// `UpdateHeadBlocksCallback` is a callback function that is called by SetHead before head
/// header is updated. The method will return the actual block it updated the head to (missing
/// state) and a flag if setHead should continue rewinding till that forcefully (exceeded
/// ancient limits)
pub type UpdateHeadBlocksCallback<'a> = &'a mut dyn FnMut(&dyn KeyValueWriter, &Header) -> (u64, bool);

/// `DeleteBlockContentCallback` is a callback function that is called by SetHead before each
/// header is deleted.
pub type DeleteBlockContentCallback<'a> = &'a mut dyn FnMut(&dyn KeyValueWriter, &Hash, u64);

pub(crate) fn num(h: &Header) -> u64 {
    h.number.as_limbs()[0]
}

/// A tiny fast random generator seeded from the OS (`mrand.New(mrand.NewSource(seed))`).
pub(crate) struct FastRand(Mutex<u64>);

impl FastRand {
    pub(crate) fn new() -> FastRand {
        let mut b = [0u8; 8];
        let _ = getrandom::getrandom(&mut b);
        FastRand(Mutex::new(u64::from_le_bytes(b) | 1))
    }

    pub(crate) fn next_u64(&self) -> u64 {
        let mut s = self.0.lock().unwrap();
        // xorshift64*
        let mut x = *s;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *s = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    pub(crate) fn intn(&self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub(crate) fn float64(&self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

struct Current {
    header: Arc<Header>,
    /// Hash of the current head of the header chain (prevent recomputing all the time)
    hash: Hash,
}

/// HeaderChain implements the basic block header chain logic that is shared by core.BlockChain
/// and light.LightChain. It is not usable in itself, only as a part of either structure.
///
/// HeaderChain is responsible for maintaining the header chain including the header query and
/// updating.
///
/// The components maintained by headerchain includes: (1) total difficult (2) header (3)
/// block hash -> number mapping (4) canonical number -> hash mapping and (5) head header flag.
///
/// It is not thread safe either, the encapsulating chain structures should do the necessary
/// mutex locking/unlocking.
pub struct HeaderChain {
    config: Arc<ChainConfig>,

    chain_db: Arc<dyn Database>,
    genesis_header: RwLock<Arc<Header>>,

    /// Current head of the header chain (may be above the block chain!)
    current: RwLock<Current>,

    /// Cache for the most recent block headers
    header_cache: Lru<Hash, Arc<Header>>,
    /// Cache for the most recent block total difficulties
    td_cache: Lru<Hash, U256>,
    /// Cache for the most recent block numbers
    number_cache: Lru<Hash, u64>,

    proc_interrupt: Arc<dyn Fn() -> bool + Send + Sync>,

    rand: FastRand,
    engine: Arc<dyn Engine>,
}

struct HeaderWriteResult {
    status: WriteStatus,
    ignored: usize,
    imported: usize,
    last_hash: Hash,
    last_header: Option<Arc<Header>>,
}

impl HeaderChain {
    /// NewHeaderChain creates a new HeaderChain structure. ProcInterrupt points to the
    /// parent's interrupt semaphore.
    pub fn new(chain_db: Arc<dyn Database>, config: Arc<ChainConfig>, engine: Arc<dyn Engine>, proc_interrupt: Arc<dyn Fn() -> bool + Send + Sync>) -> Result<Arc<HeaderChain>, Error> {
        let hc = HeaderChain {
            config,
            chain_db,
            genesis_header: RwLock::new(Arc::new(Header::default())),
            current: RwLock::new(Current { header: Arc::new(Header::default()), hash: Hash::ZERO }),
            header_cache: Lru::new(HEADER_CACHE_LIMIT),
            td_cache: Lru::new(TD_CACHE_LIMIT),
            number_cache: Lru::new(NUMBER_CACHE_LIMIT),
            proc_interrupt,
            rand: FastRand::new(),
            engine,
        };
        let genesis = hc.get_header_by_number(0).ok_or(Error::NoGenesis)?;
        *hc.genesis_header.write().unwrap() = genesis.clone();

        let mut cur = genesis;
        let head = rawdb::read_head_block_hash(&*hc.chain_db);
        if head != Hash::ZERO {
            if let Some(chead) = hc.get_header_by_hash(&head) {
                cur = chead;
            }
        }
        let hash = cur.hash();
        *hc.current.write().unwrap() = Current { header: cur, hash };
        Ok(Arc::new(hc))
    }

    /// GetBlockNumber retrieves the block number belonging to the given hash from the cache
    /// or database
    pub fn get_block_number(&self, hash: &Hash) -> Option<u64> {
        if let Some(n) = self.number_cache.get(hash) {
            return Some(n);
        }
        let number = rawdb::read_header_number(&*self.chain_db, hash);
        if let Some(n) = number {
            self.number_cache.add(*hash, n);
        }
        number
    }

    /// WriteHeaders writes a chain of headers into the local chain, given that the parents
    /// are already known. If the total difficulty of the newly inserted chain becomes greater
    /// than the current known TD, the canonical chain is reorged.
    ///
    /// Note: This method is not concurrent-safe with inserting blocks simultaneously into the
    /// chain, as side effects caused by reorganisations cannot be emulated without the real
    /// blocks. Hence, writing headers directly should only be done in two scenarios:
    /// pure-header mode of operation (light clients), or properly separated header/block
    /// phases (non-archive clients).
    fn write_headers(&self, headers: &[Arc<Header>]) -> (HeaderWriteResult, Option<Error>) {
        let empty = |status| HeaderWriteResult { status, ignored: 0, imported: 0, last_hash: Hash::ZERO, last_header: None };
        if headers.is_empty() {
            return (empty(WriteStatus::NonStatTy), None);
        }
        let ptd = match self.get_td(&headers[0].parent_hash, num(&headers[0]).wrapping_sub(1)) {
            Some(t) => t,
            None => return (empty(WriteStatus::NonStatTy), Some(Error::Consensus(quorum_consensus::ERR_UNKNOWN_ANCESTOR))),
        };
        let mut last_number = num(&headers[0]).wrapping_sub(1); // Last successfully imported number
        let mut last_hash = headers[0].parent_hash; // Last imported header hash
        let mut new_td = ptd; // Total difficulty of inserted chain

        let mut last_header: Option<Arc<Header>> = None;
        let mut inserted: Vec<(u64, Hash)> = Vec::new(); // Ephemeral lookup of number/hash for the chain
        let mut first_inserted: i64 = -1; // Index of the first non-ignored header

        let batch = self.chain_db.new_batch();
        for (i, header) in headers.iter().enumerate() {
            // The headers have already been validated at this point, so we already know that
            // it's a contiguous chain, where headers[i].Hash() == headers[i+1].ParentHash
            let hash = if i < headers.len() - 1 { headers[i + 1].parent_hash } else { header.hash() };
            let number = num(header);
            new_td = new_td.wrapping_add(header.difficulty);

            // If the header is already known, skip it, otherwise store
            if !self.has_header(&hash, number) {
                // Irrelevant of the canonical status, write the TD and header to the database.
                rawdb::write_td(&*batch, &hash, number, &new_td);
                self.td_cache.add(hash, new_td);

                rawdb::write_header(&*batch, header);
                inserted.push((number, hash));
                self.header_cache.add(hash, header.clone());
                self.number_cache.add(hash, number);
                if first_inserted < 0 {
                    first_inserted = i as i64;
                }
            }
            last_header = Some(header.clone());
            last_hash = hash;
            last_number = number;
        }

        // Skip the slow disk write of all headers if interrupted.
        if (self.proc_interrupt)() {
            log::debug!("Premature abort during headers import");
            return (empty(WriteStatus::NonStatTy), Some(Error::Other("aborted".to_string())));
        }
        // Commit to disk!
        if let Err(e) = batch.write() {
            crit("Failed to write headers", &e.to_string());
        }
        batch.reset();

        let (head, local_td) = {
            let cur = self.current.read().unwrap();
            let head = num(&cur.header);
            (head, self.get_td(&cur.hash, head).expect("local total difficulty"))
        };
        let mut status = WriteStatus::SideStatTy;
        // If the total difficulty is higher than our known, add it to the canonical chain
        // Second clause in the if statement reduces the vulnerability to selfish mining.
        // Please refer to http://www.cs.cornell.edu/~ie53/publications/btcProcFC.pdf
        let mut reorg = new_td > local_td;
        if !reorg && new_td == local_td {
            if last_number < head {
                reorg = true;
            } else if last_number == head {
                reorg = self.rand.float64() < 0.5;
            }
        }
        // If the parent of the (first) block is already the canon header, we don't have to go
        // backwards to delete canon blocks, but simply pile them onto the existing chain
        let chain_already_canon = headers[0].parent_hash == self.current.read().unwrap().hash;
        if reorg {
            // If the header can be added into canonical chain, adjust the header chain
            // markers(canonical indexes and head header flag).
            //
            // Note all markers should be written atomically.
            let marker_batch = &batch; // we can reuse the batch to keep allocs down
            if !chain_already_canon {
                // Delete any canonical number assignments above the new head
                let mut i = last_number + 1;
                loop {
                    let hash = rawdb::read_canonical_hash(&*self.chain_db, i);
                    if hash == Hash::ZERO {
                        break;
                    }
                    rawdb::delete_canonical_hash(&**marker_batch, i);
                    i += 1;
                }
                // Overwrite any stale canonical number assignments, going backwards from the
                // first header in this import
                let mut head_hash = headers[0].parent_hash; // inserted[0].parent?
                let mut head_number = num(&headers[0]).wrapping_sub(1); // inserted[0].num-1 ?
                let mut head_header = self.get_header(&head_hash, head_number);
                while rawdb::read_canonical_hash(&*self.chain_db, head_number) != head_hash {
                    rawdb::write_canonical_hash(&**marker_batch, &head_hash, head_number);
                    let hh = head_header.expect("canonical ancestor header");
                    head_hash = hh.parent_hash;
                    head_number = num(&hh).wrapping_sub(1);
                    head_header = self.get_header(&head_hash, head_number);
                }
                // If some of the older headers were already known, but obtained canon-status
                // during this import batch, then we need to write that now. Further down, we
                // continue writing the staus for the ones that were not already known
                for h in headers.iter().take(first_inserted.max(0) as usize) {
                    let hash = h.hash();
                    let n = num(h);
                    rawdb::write_canonical_hash(&**marker_batch, &hash, n);
                    rawdb::write_head_header_hash(&**marker_batch, &hash);
                }
            }
            // Extend the canonical chain with the new headers
            for (number, hash) in &inserted {
                rawdb::write_canonical_hash(&**marker_batch, hash, *number);
                rawdb::write_head_header_hash(&**marker_batch, hash);
            }
            if let Err(e) = marker_batch.write() {
                crit("Failed to write header markers into disk", &e.to_string());
            }
            marker_batch.reset();
            // Last step update all in-memory head header markers
            let lh = last_header.as_ref().expect("last header");
            *self.current.write().unwrap() = Current { header: Arc::new(copy_header(lh)), hash: last_hash };

            // Chain status is canonical since this insert was a reorg. Note that all inserts
            // which have higher TD than existing are 'reorg'.
            status = WriteStatus::CanonStatTy;
        }

        if inserted.is_empty() {
            status = WriteStatus::NonStatTy;
        }
        (HeaderWriteResult { status, ignored: headers.len() - inserted.len(), imported: inserted.len(), last_hash, last_header }, None)
    }

    /// ValidateHeaderChain verifies a batch of headers. On failure it returns the index of the
    /// failing header and the error.
    pub fn validate_header_chain(self: &Arc<Self>, chain: &[Arc<Header>], check_freq: usize) -> Result<(), (usize, Error)> {
        // Do a sanity check that the provided chain is actually ordered and linked
        for i in 1..chain.len() {
            if num(&chain[i]) != num(&chain[i - 1]).wrapping_add(1) {
                let hash = chain[i].hash();
                let parent_hash = chain[i - 1].hash();
                // Chain broke ancestry, log a message (programming error) and skip insertion
                log::error!(
                    "Non contiguous header insert number={} hash={:?} parent={:?} prevnumber={} prevhash={:?}",
                    chain[i].number,
                    hash,
                    chain[i].parent_hash,
                    chain[i - 1].number,
                    parent_hash
                );
                return Err((
                    0,
                    Error::Other(format!(
                        "non contiguous insert: item {} is #{} [{}..], item {} is #{} [{}..] (parent [{}..])",
                        i - 1,
                        chain[i - 1].number,
                        hex::encode(&parent_hash.0[..4]),
                        i,
                        chain[i].number,
                        hex::encode(&hash.0[..4]),
                        hex::encode(&chain[i].parent_hash.0[..4])
                    )),
                ));
            }
            // If the header is a banned one, straight out abort
            if is_bad_hash(&chain[i].parent_hash) {
                return Err((i - 1, Error::BlacklistedHash));
            }
            // If it's the last header in the cunk, we need to check it too
            if i == chain.len() - 1 && is_bad_hash(&chain[i].hash()) {
                return Err((i, Error::BlacklistedHash));
            }
        }

        // Generate the list of seal verification requests, and start the parallel verifier
        let mut seals = vec![false; chain.len()];
        if check_freq != 0 {
            // In case of checkFreq == 0 all seals are left false.
            for i in 0..=(seals.len() / check_freq) {
                let mut index = i * check_freq + self.rand.intn(check_freq);
                if index >= seals.len() {
                    index = seals.len() - 1;
                }
                seals[index] = true;
            }
            // Last should always be verified to avoid junk.
            let last = seals.len() - 1;
            seals[last] = true;
        }

        let reader: Arc<dyn ChainHeaderReader> = self.clone();
        let (abort, results) = self.engine.verify_headers(reader, chain.to_vec(), seals);
        struct CloseOnDrop(Signal);
        impl Drop for CloseOnDrop {
            fn drop(&mut self) {
                self.0.close();
            }
        }
        let _guard = CloseOnDrop(abort);

        // Iterate over the headers and ensure they all check out
        for i in 0..chain.len() {
            // If the chain is terminating, stop processing blocks
            if (self.proc_interrupt)() {
                log::debug!("Premature abort during headers verification");
                return Err((0, Error::Other("aborted".to_string())));
            }
            // Otherwise wait for headers checks and ensure they pass
            match results.recv() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err((i, Error::Consensus(e))),
                Err(_) => return Err((i, Error::Other("header verification aborted".to_string()))),
            }
        }
        Ok(())
    }

    /// InsertHeaderChain inserts the given headers.
    ///
    /// The validity of the headers is NOT CHECKED by this method, i.e. they need to be
    /// validated by ValidateHeaderChain before calling InsertHeaderChain.
    ///
    /// This insert is all-or-nothing. If this returns an error, no headers were written,
    /// otherwise they were all processed successfully.
    ///
    /// The returned 'write status' says if the inserted headers are part of the canonical
    /// chain or a side chain.
    pub fn insert_header_chain(&self, chain: &[Arc<Header>], start: Instant) -> Result<WriteStatus, Error> {
        if (self.proc_interrupt)() {
            return Err(Error::Other("aborted".to_string()));
        }
        let (res, err) = self.write_headers(chain);

        // Report some public statistics so the user has a clue what's going on
        let mut context = format!("count={} elapsed={:?}", res.imported, start.elapsed());
        if let Some(e) = &err {
            context.push_str(&format!(" err={e}"));
        }
        if let Some(last) = &res.last_header {
            context.push_str(&format!(" number={} hash={:?}", last.number, res.last_hash));
        }
        if res.ignored > 0 {
            context.push_str(&format!(" ignored={}", res.ignored));
        }
        log::info!("Imported new block headers {}", context);
        match err {
            Some(e) => Err(e),
            None => Ok(res.status),
        }
    }

    /// GetBlockHashesFromHash retrieves a number of block hashes starting at a given hash,
    /// fetching towards the genesis block.
    pub fn get_block_hashes_from_hash(&self, hash: &Hash, max: u64) -> Vec<Hash> {
        // Get the origin header from which to fetch
        let mut header = match self.get_header_by_hash(hash) {
            Some(h) => h,
            None => return Vec::new(),
        };
        // Iterate the headers until enough is collected or the genesis reached
        let mut chain = Vec::new();
        for _ in 0..max {
            let next = header.parent_hash;
            header = match self.get_header(&next, num(&header).wrapping_sub(1)) {
                Some(h) => h,
                None => break,
            };
            chain.push(next);
            if header.number.is_zero() {
                break;
            }
        }
        chain
    }

    /// GetAncestor retrieves the Nth ancestor of a given block. It assumes that either the
    /// given block or a close ancestor of it is canonical. maxNonCanonical points to a
    /// downwards counter limiting the number of blocks to be individually checked before we
    /// reach the canonical chain.
    ///
    /// Note: ancestor == 0 returns the same block, 1 returns its parent and so on.
    pub fn get_ancestor(&self, hash: &Hash, number: u64, ancestor: u64, max_non_canonical: &mut u64) -> (Hash, u64) {
        let (mut hash, mut number, mut ancestor) = (*hash, number, ancestor);
        if ancestor > number {
            return (Hash::ZERO, 0);
        }
        if ancestor == 1 {
            // in this case it is cheaper to just read the header
            if let Some(header) = self.get_header(&hash, number) {
                return (header.parent_hash, number - 1);
            }
            return (Hash::ZERO, 0);
        }
        while ancestor != 0 {
            if rawdb::read_canonical_hash(&*self.chain_db, number) == hash {
                let ancestor_hash = rawdb::read_canonical_hash(&*self.chain_db, number - ancestor);
                if rawdb::read_canonical_hash(&*self.chain_db, number) == hash {
                    number -= ancestor;
                    return (ancestor_hash, number);
                }
            }
            if *max_non_canonical == 0 {
                return (Hash::ZERO, 0);
            }
            *max_non_canonical -= 1;
            ancestor -= 1;
            let header = match self.get_header(&hash, number) {
                Some(h) => h,
                None => return (Hash::ZERO, 0),
            };
            hash = header.parent_hash;
            number -= 1;
        }
        (hash, number)
    }

    /// GetTd retrieves a block's total difficulty in the canonical chain from the database by
    /// hash and number, caching it if found.
    pub fn get_td(&self, hash: &Hash, number: u64) -> Option<U256> {
        // Short circuit if the td's already in the cache, retrieve otherwise
        if let Some(td) = self.td_cache.get(hash) {
            return Some(td);
        }
        let td = rawdb::read_td(&*self.chain_db, hash, number)?;
        // Cache the found body for next time and return
        self.td_cache.add(*hash, td);
        Some(td)
    }

    /// GetTdByHash retrieves a block's total difficulty in the canonical chain from the
    /// database by hash, caching it if found.
    pub fn get_td_by_hash(&self, hash: &Hash) -> Option<U256> {
        let number = self.get_block_number(hash)?;
        self.get_td(hash, number)
    }

    /// GetHeader retrieves a block header from the database by hash and number, caching it
    /// if found.
    pub fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        // Short circuit if the header's already in the cache, retrieve otherwise
        if let Some(h) = self.header_cache.get(hash) {
            return Some(h);
        }
        let header = Arc::new(rawdb::read_header(&*self.chain_db, hash, number)?);
        // Cache the found header for next time and return
        self.header_cache.add(*hash, header.clone());
        Some(header)
    }

    /// GetHeaderByHash retrieves a block header from the database by hash, caching it if
    /// found.
    pub fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        let number = self.get_block_number(hash)?;
        self.get_header(hash, number)
    }

    /// HasHeader checks if a block header is present in the database or not. In theory, if
    /// header is present in the database, all relative components like td and hash->number
    /// should be present too.
    pub fn has_header(&self, hash: &Hash, number: u64) -> bool {
        if self.number_cache.contains(hash) || self.header_cache.contains(hash) {
            return true;
        }
        rawdb::has_header(&*self.chain_db, hash, number)
    }

    /// GetHeaderByNumber retrieves a block header from the database by number, caching it
    /// (associated with its hash) if found.
    pub fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        let hash = rawdb::read_canonical_hash(&*self.chain_db, number);
        if hash == Hash::ZERO {
            return None;
        }
        self.get_header(&hash, number)
    }

    pub fn get_canonical_hash(&self, number: u64) -> Hash {
        rawdb::read_canonical_hash(&*self.chain_db, number)
    }

    /// CurrentHeader retrieves the current head header of the canonical chain. The header is
    /// retrieved from the HeaderChain's internal cache.
    pub fn current_header(&self) -> Arc<Header> {
        self.current.read().unwrap().header.clone()
    }

    /// Clears the header, td and number caches (`hc.headerCache.Purge()` & co).
    pub fn purge_caches(&self) {
        self.header_cache.purge();
        self.td_cache.purge();
        self.number_cache.purge();
    }

    /// The hash of the current head header (`hc.currentHeaderHash`).
    pub fn current_header_hash(&self) -> Hash {
        self.current.read().unwrap().hash
    }

    /// SetCurrentHeader sets the in-memory head header marker of the canonical chan as the
    /// given header.
    pub fn set_current_header(&self, head: Arc<Header>) {
        let hash = head.hash();
        *self.current.write().unwrap() = Current { header: head, hash };
    }

    /// SetHead rewinds the local chain to a new head. Everything above the new head will be
    /// deleted and the new one set.
    pub fn set_head(&self, head: u64, mut update_fn: Option<UpdateHeadBlocksCallback<'_>>, mut del_fn: Option<DeleteBlockContentCallback<'_>>) {
        let mut head = head;
        let batch = self.chain_db.new_batch();
        let mut origin = true;
        loop {
            let hdr = self.current_header();
            if num(&hdr) <= head {
                break;
            }
            let n = num(&hdr);

            // Rewind block chain to new head.
            let parent = match self.get_header(&hdr.parent_hash, n - 1) {
                Some(p) => p,
                None => self.genesis_header.read().unwrap().clone(),
            };
            let parent_hash = hdr.parent_hash;

            // Notably, since geth has the possibility for setting the head to a low height
            // which is even lower than ancient head. In order to ensure that the head is
            // always no higher than the data in the database (ancient store or active store),
            // we need to update head first then remove the relative data from the database.
            //
            // Update head first(head fast block, head full block) before deleting the data.
            let marker_batch = self.chain_db.new_batch();
            if let Some(f) = update_fn.as_mut() {
                let (new_head, force) = f(&*marker_batch, &parent);
                if force && new_head < head {
                    log::warn!("Force rewinding till ancient limit head={}", new_head);
                    head = new_head;
                }
            }
            // Update head header then.
            rawdb::write_head_header_hash(&*marker_batch, &parent_hash);
            if let Err(e) = marker_batch.write() {
                crit("Failed to update chain markers", &e.to_string());
            }
            *self.current.write().unwrap() = Current { header: parent.clone(), hash: parent_hash };

            // If this is the first iteration, wipe any leftover data upwards too so we don't
            // end up with dangling daps in the database
            let mut nums: Vec<u64> = Vec::new();
            if origin {
                let mut k = n + 1;
                while !rawdb::read_all_hashes(&*self.chain_db, k).is_empty() {
                    nums.insert(0, k); // suboptimal, but we don't really expect this path
                    k += 1;
                }
                origin = false;
            }
            nums.push(n);

            // Remove the related data from the database on all sidechains
            for k in nums {
                // Gather all the side fork hashes
                let mut hashes = rawdb::read_all_hashes(&*self.chain_db, k);
                if hashes.is_empty() {
                    // No hashes in the database whatsoever, probably frozen already
                    hashes.push(hdr.hash());
                }
                for hash in hashes {
                    if let Some(f) = del_fn.as_mut() {
                        f(&*batch, &hash, k);
                    }
                    rawdb::delete_header(&*batch, &hash, k);
                    rawdb::delete_td(&*batch, &hash, k);
                }
                rawdb::delete_canonical_hash(&*batch, k);
            }
        }
        // Flush all accumulated deletions.
        if let Err(e) = batch.write() {
            crit("Failed to rewind block", &e.to_string());
        }
        // Clear out any stale content from the caches
        self.header_cache.purge();
        self.td_cache.purge();
        self.number_cache.purge();
    }

    /// SetGenesis sets a new genesis block header for the chain
    pub fn set_genesis(&self, head: Arc<Header>) {
        *self.genesis_header.write().unwrap() = head;
    }

    /// The genesis header of the chain.
    pub fn genesis_header(&self) -> Arc<Header> {
        self.genesis_header.read().unwrap().clone()
    }

    /// Config retrieves the header chain's chain configuration.
    pub fn config_arc(&self) -> &Arc<ChainConfig> {
        &self.config
    }

    /// Engine retrieves the header chain's consensus engine.
    pub fn engine(&self) -> &Arc<dyn Engine> {
        &self.engine
    }
}

impl ChainHeaderReader for HeaderChain {
    fn config(&self) -> &ChainConfig {
        &self.config
    }

    fn current_header(&self) -> Arc<Header> {
        HeaderChain::current_header(self)
    }

    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>> {
        HeaderChain::get_header(self, hash, number)
    }

    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>> {
        HeaderChain::get_header_by_number(self, number)
    }

    fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>> {
        HeaderChain::get_header_by_hash(self, hash)
    }
}

/// `log.Crit`: log and exit the process (Go calls `os.Exit(1)`).
pub(crate) fn crit(msg: &str, err: &str) -> ! {
    log::error!("{} err={}", msg, err);
    eprintln!("CRIT  {} err={}", msg, err);
    std::process::exit(1);
}
