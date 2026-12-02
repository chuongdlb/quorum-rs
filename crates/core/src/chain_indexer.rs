//! Port of `core/chain_indexer.go`.
//!
//! Differences from Go (concurrency only): the `update` channel (capacity 1, non-blocking
//! send) and the throttling `time.AfterFunc` are an [`Notifier`] flag + deadline woken through a
//! condvar; the `quit chan chan error` handshake is the notifier's quit flag plus joining the
//! loop threads (no goroutine ever reports an error through it); the event loop ends when its
//! subscription is unsubscribed (feed closed) or the indexer is closed.

use crate::blockchain::BlockChain;
use crate::events::ChainHeadEvent;
use crate::feed::Subscription;
use quorum_common::Hash;
use quorum_consensus::Signal;
use quorum_ethdb::{rawdb, Database};
use quorum_types::Header;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The context handed to the backend; closed when the indexer is closed (Go `context.Context`).
pub type Context = Signal;

/// ChainIndexerBackend defines the methods needed to process chain segments in the background
/// and write the segment results into the database. These can be used to create filter blooms
/// or CHTs.
pub trait ChainIndexerBackend: Send {
    /// Reset initiates the processing of a new chain segment, potentially terminating any
    /// partially completed operations (in case of a reorg).
    fn reset(&mut self, ctx: &Context, section: u64, prev_head: Hash) -> Result<(), String>;

    /// Process crunches through the next header in the chain segment. The caller will ensure a
    /// sequential order of headers.
    fn process(&mut self, ctx: &Context, header: &Header) -> Result<(), String>;

    /// Commit finalizes the section metadata and stores it into the database.
    fn commit(&mut self) -> Result<(), String>;

    /// Prune deletes the chain index older than the given threshold.
    fn prune(&mut self, threshold: u64) -> Result<(), String>;
}

/// ChainIndexerChain interface is used for connecting the indexer to a blockchain.
pub trait ChainIndexerChain {
    /// CurrentHeader retrieves the latest locally known header.
    fn current_header(&self) -> Arc<Header>;

    /// SubscribeChainHeadEvent subscribes to new head header notifications.
    fn subscribe_chain_head_event(&self) -> Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)>;
}

impl ChainIndexerChain for BlockChain {
    fn current_header(&self) -> Arc<Header> {
        BlockChain::current_header(self)
    }

    fn subscribe_chain_head_event(&self) -> Option<(Receiver<ChainHeadEvent>, Subscription<ChainHeadEvent>)> {
        BlockChain::subscribe_chain_head_event(self)
    }
}

#[derive(Default)]
struct NotifierState {
    /// A `c.update <- struct{}{}` is pending
    update: bool,
    /// When the throttled reschedule fires
    deadline: Option<Instant>,
    quit: bool,
}

#[derive(Default)]
struct Notifier {
    st: Mutex<NotifierState>,
    cv: Condvar,
}

impl Notifier {
    /// `select { case c.update <- struct{}{}: default: }`
    fn update(&self) {
        let mut g = self.st.lock().unwrap();
        g.update = true;
        self.cv.notify_all();
    }

    fn quit(&self) {
        let mut g = self.st.lock().unwrap();
        g.quit = true;
        self.cv.notify_all();
    }

    /// Blocks until an update is requested; false once the indexer terminates.
    fn wait(&self) -> bool {
        let mut g = self.st.lock().unwrap();
        loop {
            if g.quit {
                return false;
            }
            if g.update {
                g.update = false;
                return true;
            }
            match g.deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        g.deadline = None;
                        g.update = true;
                    } else {
                        g = self.cv.wait_timeout(g, d - now).unwrap().0;
                    }
                }
                None => g = self.cv.wait(g).unwrap(),
            }
        }
    }
}

struct Inner {
    /// Child indexers to cascade chain updates to
    children: Vec<Arc<ChainIndexer>>,

    /// Number of sections successfully indexed into the database
    stored_sections: u64,
    /// Number of sections known to be complete (block wise)
    known_sections: u64,
    /// Block number of the last completed section cascaded to subindexers
    cascaded_head: u64,

    /// Number of sections covered by the checkpoint
    checkpoint_sections: u64,
    /// Section head belonging to the checkpoint
    checkpoint_head: Hash,
}

/// ChainIndexer does a post-processing job for equally sized sections of the canonical chain
/// (like BlooomBits and CHT structures). A ChainIndexer is connected to the blockchain through
/// the event system by starting a ChainHeadEventLoop in a goroutine.
///
/// Further child ChainIndexers can be added which use the output of the parent section indexer.
/// These child indexers receive new head notifications only after an entire section has been
/// finished or in case of rollbacks that might affect already finished sections.
pub struct ChainIndexer {
    /// Chain database to index the data from
    chain_db: Arc<dyn Database>,
    /// Prefixed table-view of the db to write index metadata into
    index_db: Arc<dyn Database>,
    /// Background processor generating the index data content
    backend: Mutex<Box<dyn ChainIndexerBackend>>,

    notifier: Arc<Notifier>,
    ctx: Context,
    update_loop: Mutex<Option<JoinHandle<()>>>,
    event_loop: Mutex<Option<(JoinHandle<()>, Subscription<ChainHeadEvent>)>>,

    /// Number of blocks in a single chain segment to process
    section_size: u64,
    /// Number of confirmations before processing a completed segment
    confirms_req: u64,

    /// Disk throttling to prevent a heavy upgrade from hogging resources
    throttling: Duration,

    kind: String,
    lock: Mutex<Inner>,
}

impl ChainIndexer {
    /// NewChainIndexer creates a new chain indexer to do background processing on chain
    /// segments of a given size after certain number of confirmations passed. The throttling
    /// parameter might be used to prevent database thrashing.
    pub fn new(
        chain_db: Arc<dyn Database>,
        index_db: Arc<dyn Database>,
        backend: Box<dyn ChainIndexerBackend>,
        section: u64,
        confirm: u64,
        throttling: Duration,
        kind: &str,
    ) -> Arc<ChainIndexer> {
        let c = Arc::new(ChainIndexer {
            chain_db,
            index_db,
            backend: Mutex::new(backend),
            notifier: Arc::new(Notifier::default()),
            ctx: Signal::new(),
            update_loop: Mutex::new(None),
            event_loop: Mutex::new(None),
            section_size: section,
            confirms_req: confirm,
            throttling,
            kind: kind.to_string(),
            lock: Mutex::new(Inner {
                children: Vec::new(),
                stored_sections: 0,
                known_sections: 0,
                cascaded_head: 0,
                checkpoint_sections: 0,
                checkpoint_head: Hash::ZERO,
            }),
        });
        // Initialize database dependent fields and start the updater
        c.load_valid_sections();

        let (weak, notifier) = (Arc::downgrade(&c), c.notifier.clone());
        let h = std::thread::spawn(move || ChainIndexer::update_loop(weak, notifier));
        *c.update_loop.lock().unwrap() = Some(h);
        c
    }

    /// AddCheckpoint adds a checkpoint. Sections are never processed and the chain is not
    /// expected to be available before this point. The indexer assumes that the backend has
    /// sufficient information available to process subsequent sections.
    ///
    /// Note: knownSections == 0 and storedSections == checkpointSections until syncing reaches
    /// the checkpoint
    pub fn add_checkpoint(&self, section: u64, shead: Hash) {
        let mut g = self.lock.lock().unwrap();

        // Short circuit if the given checkpoint is below than local's.
        if g.checkpoint_sections >= section + 1 || section < g.stored_sections {
            return;
        }
        g.checkpoint_sections = section + 1;
        g.checkpoint_head = shead;

        self.set_section_head(section, &shead);
        self.set_valid_sections(&mut g, section + 1);
    }

    /// Start creates a goroutine to feed chain head events into the indexer for cascading
    /// background processing. Children do not need to be started, they are notified about new
    /// events by their parents.
    pub fn start(self: &Arc<Self>, chain: &dyn ChainIndexerChain) {
        let (events, sub) = match chain.subscribe_chain_head_event() {
            Some(s) => s,
            None => return,
        };
        let current = chain.current_header();
        let weak = Arc::downgrade(self);
        let h = std::thread::spawn(move || ChainIndexer::event_loop(weak, current, events));
        *self.event_loop.lock().unwrap() = Some((h, sub));
    }

    /// Close tears down all goroutines belonging to the indexer and returns any error that
    /// might have occurred internally.
    pub fn close(&self) -> Result<(), String> {
        let errs: Vec<String> = Vec::new();
        let mut errs = errs;

        self.ctx.close();

        // Tear down the primary update loop
        self.notifier.quit();
        if let Some(h) = self.update_loop.lock().unwrap().take() {
            let _ = h.join();
        }
        // If needed, tear down the secondary event loop
        if let Some((h, sub)) = self.event_loop.lock().unwrap().take() {
            sub.unsubscribe();
            let _ = h.join();
        }
        // Close all children
        let children = self.lock.lock().unwrap().children.clone();
        for child in children {
            if let Err(e) = child.close() {
                errs.push(e);
            }
        }
        // Return any failures
        match errs.len() {
            0 => Ok(()),
            1 => Err(errs.remove(0)),
            _ => Err(format!("{:?}", errs)),
        }
    }

    /// eventLoop is a secondary - optional - event loop of the indexer which is only started
    /// for the outermost indexer to push chain head events into a processing queue.
    fn event_loop(weak: Weak<ChainIndexer>, current_header: Arc<Header>, events: Receiver<ChainHeadEvent>) {
        // Fire the initial new head event to start any outstanding processing
        match weak.upgrade() {
            Some(c) => c.new_head(current_header.number.as_limbs()[0], false),
            None => return,
        }

        let mut prev_header = current_header.clone();
        let mut prev_hash = current_header.hash();
        // A closed feed (unsubscribed or chain stopped) ends the loop
        while let Ok(ev) = events.recv() {
            let c = match weak.upgrade() {
                Some(c) => c,
                None => return,
            };
            let header = ev.block.header();
            if header.parent_hash != prev_hash {
                // Reorg to the common ancestor if needed (might not exist in light sync mode, skip reorg then)
                // TODO(karalabe, zsfelfoldi): This seems a bit brittle, can we detect this case explicitly?

                if rawdb::read_canonical_hash(&*c.chain_db, prev_header.number.as_limbs()[0]) != prev_hash {
                    if let Some(h) = rawdb::find_common_ancestor(&*c.chain_db, &prev_header, &header) {
                        c.new_head(h.number.as_limbs()[0], true);
                    }
                }
            }
            c.new_head(header.number.as_limbs()[0], false);

            prev_hash = header.hash();
            prev_header = Arc::new(header);
        }
    }

    /// newHead notifies the indexer about new chain heads and/or reorgs.
    pub(crate) fn new_head(&self, head: u64, reorg: bool) {
        let mut head = head;
        let mut g = self.lock.lock().unwrap();

        // If a reorg happened, invalidate all sections until that point
        if reorg {
            // Revert the known section number to the reorg point
            let mut known = (head + 1) / self.section_size;
            let mut stored = known;
            if known < g.checkpoint_sections {
                known = 0;
            }
            if stored < g.checkpoint_sections {
                stored = g.checkpoint_sections;
            }
            if known < g.known_sections {
                g.known_sections = known;
            }
            // Revert the stored sections from the database to the reorg point
            if stored < g.stored_sections {
                self.set_valid_sections(&mut g, stored);
            }
            // Update the new head number to the finalized section end and notify children
            head = known * self.section_size;

            if head < g.cascaded_head {
                g.cascaded_head = head;
                let cascaded = g.cascaded_head;
                for child in &g.children {
                    child.new_head(cascaded, true);
                }
            }
            return;
        }
        // No reorg, calculate the number of newly known sections and update if high enough
        if head >= self.confirms_req {
            let mut sections = (head + 1 - self.confirms_req) / self.section_size;
            if sections < g.checkpoint_sections {
                sections = 0;
            }
            if sections > g.known_sections {
                if g.known_sections < g.checkpoint_sections {
                    // syncing reached the checkpoint, verify section head
                    let number = (g.checkpoint_sections * self.section_size).wrapping_sub(1);
                    let synced_head = rawdb::read_canonical_hash(&*self.chain_db, number);
                    if synced_head != g.checkpoint_head {
                        log::error!(
                            "Synced chain does not match checkpoint type={} number={} expected={:?} synced={:?}",
                            self.kind,
                            number,
                            g.checkpoint_head,
                            synced_head
                        );
                        return;
                    }
                }
                g.known_sections = sections;

                self.notifier.update();
            }
        }
    }

    /// updateLoop is the main event loop of the indexer which pushes chain segments down into
    /// the processing backend.
    fn update_loop(weak: Weak<ChainIndexer>, notifier: Arc<Notifier>) {
        let mut updating = false;
        let mut updated: Option<Instant> = None;

        while notifier.wait() {
            let c = match weak.upgrade() {
                Some(c) => c,
                None => return,
            };
            // Section headers completed (or rolled back), update the index
            let mut g = c.lock.lock().unwrap();
            if g.known_sections > g.stored_sections {
                // Periodically print an upgrade log message to the user
                if updated.map_or(true, |t| t.elapsed() > Duration::from_secs(8)) {
                    if g.known_sections > g.stored_sections + 1 {
                        updating = true;
                        log::info!("Upgrading chain index type={} percentage={}", c.kind, g.stored_sections * 100 / g.known_sections);
                    }
                    updated = Some(Instant::now());
                }
                // Cache the current section count and head to allow unlocking the mutex
                c.verify_last_head(&mut g);
                let section = g.stored_sections;
                let mut old_head = Hash::ZERO;
                if section > 0 {
                    old_head = c.section_head(section - 1);
                }
                // Process the newly defined section in the background
                drop(g);
                let res = c.process_section(section, old_head);
                if let Err(e) = &res {
                    if c.ctx.is_closed() {
                        return;
                    }
                    log::error!("Section processing failed type={} error={}", c.kind, e);
                }
                g = c.lock.lock().unwrap();

                // If processing succeeded and no reorgs occurred, mark the section completed
                if res.is_ok() && (section == 0 || old_head == c.section_head(section - 1)) {
                    let new_head = res.unwrap();
                    c.set_section_head(section, &new_head);
                    c.set_valid_sections(&mut g, section + 1);
                    if g.stored_sections == g.known_sections && updating {
                        updating = false;
                        log::info!("Finished upgrading chain index type={}", c.kind);
                    }
                    g.cascaded_head = (g.stored_sections * c.section_size).wrapping_sub(1);
                    let cascaded = g.cascaded_head;
                    for child in &g.children {
                        log::trace!("Cascading chain index update type={} head={}", c.kind, cascaded);
                        child.new_head(cascaded, false);
                    }
                } else {
                    // If processing failed, don't retry until further notification
                    log::debug!("Chain index processing failed type={} section={} err={:?}", c.kind, section, res.err());
                    c.verify_last_head(&mut g);
                    g.known_sections = g.stored_sections;
                }
            }
            // If there are still further sections to process, reschedule
            if g.known_sections > g.stored_sections {
                let mut n = c.notifier.st.lock().unwrap();
                n.deadline = Some(Instant::now() + c.throttling);
                c.notifier.cv.notify_all();
            }
            drop(g);
        }
    }

    /// processSection processes an entire section by calling backend functions while ensuring
    /// the continuity of the passed headers. Since the chain mutex is not held while
    /// processing, the continuity can be broken by a long reorg, in which case the function
    /// returns with an error.
    fn process_section(&self, section: u64, mut last_head: Hash) -> Result<Hash, String> {
        log::trace!("Processing new chain section type={} section={}", self.kind, section);

        let mut backend = self.backend.lock().unwrap();
        // Reset and partial processing
        if let Err(e) = backend.reset(&self.ctx, section, last_head) {
            let mut g = self.lock.lock().unwrap();
            self.set_valid_sections(&mut g, 0);
            return Err(e);
        }

        for number in section * self.section_size..(section + 1) * self.section_size {
            let hash = rawdb::read_canonical_hash(&*self.chain_db, number);
            if hash == Hash::ZERO {
                return Err(format!("canonical block #{} unknown", number));
            }
            let header = match rawdb::read_header(&*self.chain_db, &hash, number) {
                None => return Err(format!("block #{} [{}..] not found", number, hex::encode(&hash.0[..4]))),
                Some(h) => h,
            };
            if header.parent_hash != last_head {
                return Err("chain reorged during section processing".to_string());
            }
            backend.process(&self.ctx, &header)?;
            last_head = header.hash();
        }
        backend.commit()?;
        Ok(last_head)
    }

    /// verifyLastHead compares last stored section head with the corresponding block hash in the
    /// actual canonical chain and rolls back reorged sections if necessary to ensure that
    /// stored sections are all valid
    fn verify_last_head(&self, g: &mut Inner) {
        while g.stored_sections > 0 && g.stored_sections > g.checkpoint_sections {
            if self.section_head(g.stored_sections - 1) == rawdb::read_canonical_hash(&*self.chain_db, g.stored_sections * self.section_size - 1) {
                return;
            }
            let s = g.stored_sections - 1;
            self.set_valid_sections(g, s);
        }
    }

    /// Sections returns the number of processed sections maintained by the indexer and also the
    /// information about the last header indexed for potential canonical verifications.
    pub fn sections(&self) -> (u64, u64, Hash) {
        let mut g = self.lock.lock().unwrap();

        self.verify_last_head(&mut g);
        (g.stored_sections, g.stored_sections.wrapping_mul(self.section_size).wrapping_sub(1), self.section_head(g.stored_sections.wrapping_sub(1)))
    }

    /// AddChildIndexer adds a child ChainIndexer that can use the output of this one
    pub fn add_child_indexer(self: &Arc<Self>, indexer: &Arc<ChainIndexer>) {
        if Arc::ptr_eq(self, indexer) {
            panic!("can't add indexer as a child of itself");
        }
        let mut g = self.lock.lock().unwrap();

        g.children.push(indexer.clone());

        // Cascade any pending updates to new children too
        let mut sections = g.stored_sections;
        if g.known_sections < sections {
            // if a section is "stored" but not "known" then it is a checkpoint without
            // available chain data so we should not cascade it yet
            sections = g.known_sections;
        }
        if sections > 0 {
            indexer.new_head(sections * self.section_size - 1, false);
        }
    }

    /// Prune deletes all chain data older than given threshold.
    pub fn prune(&self, threshold: u64) -> Result<(), String> {
        self.backend.lock().unwrap().prune(threshold)
    }

    /// loadValidSections reads the number of valid sections from the index database and caches
    /// is into the local state.
    fn load_valid_sections(&self) {
        let data = self.index_db.get(b"count").unwrap_or_default();
        if data.len() == 8 {
            self.lock.lock().unwrap().stored_sections = u64::from_be_bytes(data[..8].try_into().unwrap());
        }
    }

    /// setValidSections writes the number of valid sections to the index database
    fn set_valid_sections(&self, g: &mut Inner, sections: u64) {
        // Set the current number of valid sections in the database
        let _ = self.index_db.put(b"count", &sections.to_be_bytes());

        // Remove any reorged sections, caching the valids in the mean time
        while g.stored_sections > sections {
            g.stored_sections -= 1;
            self.remove_section_head(g.stored_sections);
        }
        g.stored_sections = sections; // needed if new > old
    }

    /// SectionHead retrieves the last block hash of a processed section from the index
    /// database.
    pub fn section_head(&self, section: u64) -> Hash {
        let mut key = b"shead".to_vec();
        key.extend_from_slice(&section.to_be_bytes());

        match self.index_db.get(&key) {
            Ok(hash) if hash.len() == 32 => Hash::from_slice(&hash),
            _ => Hash::ZERO,
        }
    }

    /// setSectionHead writes the last block hash of a processed section to the index database.
    fn set_section_head(&self, section: u64, hash: &Hash) {
        let mut key = b"shead".to_vec();
        key.extend_from_slice(&section.to_be_bytes());

        let _ = self.index_db.put(&key, &hash.0);
    }

    /// removeSectionHead removes the reference to a processed section from the index database.
    fn remove_section_head(&self, section: u64) {
        let mut key = b"shead".to_vec();
        key.extend_from_slice(&section.to_be_bytes());

        let _ = self.index_db.delete(&key);
    }
}

impl Drop for ChainIndexer {
    fn drop(&mut self) {
        self.ctx.close();
        self.notifier.quit();
    }
}

#[cfg(test)]
#[path = "chain_indexer_tests.rs"]
mod tests;
